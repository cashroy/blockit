//! [`Http`] + [`WsConnect`] over WinHTTP (synchronous mode). Uses the OS's
//! TLS stack, certificate store and proxy settings (automatic proxy, so a
//! PAC/WPAD proxy works for the SYSTEM service too). Costs no extra crates
//! and very little memory.

use crate::http::{Http, Method, NetError, Request, Response, WebSocket, WsConnect};
use core::ffi::c_void;
use std::sync::atomic::{AtomicPtr, Ordering};
use windows::Win32::Networking::WinHttp::*;
use windows::core::{HSTRING, PCWSTR};

/// Largest response body we read (PostgREST pages are far smaller).
const MAX_BODY: usize = 4 * 1024 * 1024;
const MAX_WS_MESSAGE: usize = 1024 * 1024;

struct Handle(*mut c_void);

// SAFETY: WinHTTP handles may be used from any thread.
unsafe impl Send for Handle {}
// SAFETY: as above; WinHTTP serialises use of a handle internally.
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: a handle WinHTTP gave us, closed once.
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn last_error(what: &str) -> NetError {
    NetError::Offline(format!("{what}: {}", windows::core::Error::from_thread()))
}

fn handle(p: *mut c_void, what: &str) -> Result<Handle, NetError> {
    if p.is_null() {
        Err(last_error(what))
    } else {
        Ok(Handle(p))
    }
}

/// `https://host[:port]/path?query` → (host, port, path+query).
fn split(url: &str) -> Result<(String, u16, String), NetError> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| NetError::Bad("only https:// URLs".into()))?;
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (
            h,
            p.parse()
                .map_err(|_| NetError::Bad("bad port in URL".into()))?,
        ),
        None => (hostport, INTERNET_DEFAULT_HTTPS_PORT),
    };
    Ok((host.to_string(), port, path.to_string()))
}

#[derive(Debug)]
pub struct WinHttp {
    session: Handle,
}

impl std::fmt::Debug for Handle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Handle({:p})", self.0)
    }
}

impl WinHttp {
    /// Timeouts are short: the service retries on its own schedule.
    pub fn new() -> Result<Self, NetError> {
        Self::with_timeout(20_000)
    }

    /// Every step (resolve, connect, send, receive) limited to `ms`.
    pub fn with_timeout(ms: i32) -> Result<Self, NetError> {
        let ua = HSTRING::from(format!("blockit/{}", blockit_core::VERSION));
        // SAFETY: plain call; the strings outlive it.
        let s = unsafe {
            WinHttpOpen(
                &ua,
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        };
        let session = handle(s, "WinHttpOpen")?;
        // SAFETY: valid session handle.
        unsafe {
            WinHttpSetTimeouts(session.0, ms.min(10_000), ms.min(10_000), ms, ms)
                .map_err(|e| NetError::Offline(e.to_string()))?;
        }
        Ok(Self { session })
    }

    fn open(&self, method: &str, url: &str) -> Result<(Handle, Handle), NetError> {
        let (host, port, path) = split(url)?;
        let host = HSTRING::from(host);
        let path = HSTRING::from(path);
        let verb = HSTRING::from(method);
        // SAFETY: valid session; strings live across the calls.
        let conn = handle(
            unsafe { WinHttpConnect(self.session.0, &host, port, 0) },
            "connect",
        )?;
        // SAFETY: as above.
        let req = handle(
            unsafe {
                WinHttpOpenRequest(
                    conn.0,
                    &verb,
                    &path,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    std::ptr::null(),
                    WINHTTP_FLAG_SECURE,
                )
            },
            "open request",
        )?;
        Ok((conn, req))
    }

    fn exchange(
        req: &Handle,
        headers: &[(String, String)],
        body: Option<&[u8]>,
    ) -> Result<u16, NetError> {
        if !headers.is_empty() {
            let mut all = String::new();
            for (k, v) in headers {
                all.push_str(k);
                all.push_str(": ");
                all.push_str(v);
                all.push_str("\r\n");
            }
            let wide: Vec<u16> = all.encode_utf16().collect();
            // SAFETY: valid request handle; `wide` lives across the call.
            unsafe {
                WinHttpAddRequestHeaders(req.0, &wide, WINHTTP_ADDREQ_FLAG_ADD)
                    .map_err(|e| NetError::Bad(format!("headers: {e}")))?;
            }
        }
        let (ptr, len) = match body {
            Some(b) => (b.as_ptr().cast::<c_void>(), b.len() as u32),
            None => (std::ptr::null(), 0),
        };
        // SAFETY: the body buffer outlives the synchronous call.
        unsafe {
            WinHttpSendRequest(req.0, None, Some(ptr), len, len, 0)
                .map_err(|e| NetError::Offline(format!("send: {e}")))?;
            WinHttpReceiveResponse(req.0, std::ptr::null_mut())
                .map_err(|e| NetError::Offline(format!("receive: {e}")))?;
        }
        let mut status: u32 = 0;
        let mut size = 4u32;
        // SAFETY: a u32 buffer of the size we pass.
        unsafe {
            WinHttpQueryHeaders(
                req.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some((&mut status as *mut u32).cast()),
                &mut size,
                std::ptr::null_mut(),
            )
            .map_err(|e| NetError::Bad(format!("status: {e}")))?;
        }
        Ok(status as u16)
    }
}

impl WinHttp {
    /// S21: a GET streamed to `sink` in chunks (for installers, too big for
    /// [`Http::send`]'s in-memory body), at most `max` bytes. Redirects are
    /// followed (never HTTPS → HTTP). Returns the status and the final URL
    /// after redirects; on a non-200 status nothing is read.
    pub fn download(
        &self,
        url: &str,
        max: u64,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), String>,
    ) -> Result<(u16, String), NetError> {
        let (_conn, req) = self.open(Method::Get.as_str(), url)?;
        let status = Self::exchange(&req, &[], None)?;
        let final_url = Self::final_url(&req).unwrap_or_default();
        if status != 200 {
            return Ok((status, final_url));
        }
        let mut buf = vec![0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            let mut read = 0u32;
            // SAFETY: `buf` is writable for its length.
            unsafe {
                WinHttpReadData(req.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut read)
                    .map_err(|e| NetError::Offline(format!("read: {e}")))?;
            }
            if read == 0 {
                break;
            }
            total += read as u64;
            if total > max {
                return Err(NetError::Bad("download larger than expected".into()));
            }
            sink(&buf[..read as usize]).map_err(NetError::Bad)?;
        }
        Ok((status, final_url))
    }

    fn final_url(req: &Handle) -> Option<String> {
        let mut len = 0u32;
        // SAFETY: a size query (no buffer) on a valid request handle.
        let _ = unsafe { WinHttpQueryOption(req.0, WINHTTP_OPTION_URL, None, &mut len) };
        if len == 0 || len > 64 * 1024 {
            return None;
        }
        let mut wide = vec![0u16; (len as usize).div_ceil(2)];
        // SAFETY: `wide` holds `len` bytes.
        unsafe {
            WinHttpQueryOption(
                req.0,
                WINHTTP_OPTION_URL,
                Some(wide.as_mut_ptr().cast()),
                &mut len,
            )
            .ok()?;
        }
        let n = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
        Some(String::from_utf16_lossy(&wide[..n]))
    }
}

impl Http for WinHttp {
    fn send(&self, r: &Request) -> Result<Response, NetError> {
        let (_conn, req) = self.open(r.method.as_str(), &r.url)?;
        let status = Self::exchange(&req, &r.headers, r.body.as_deref())?;
        let mut body = Vec::new();
        loop {
            let mut avail = 0u32;
            // SAFETY: valid request handle.
            unsafe {
                WinHttpQueryDataAvailable(req.0, &mut avail)
                    .map_err(|e| NetError::Offline(format!("read: {e}")))?;
            }
            if avail == 0 {
                break;
            }
            let start = body.len();
            if start + avail as usize > MAX_BODY {
                return Err(NetError::Bad("response too large".into()));
            }
            body.resize(start + avail as usize, 0);
            let mut read = 0u32;
            // SAFETY: the buffer has `avail` bytes free at `start`.
            unsafe {
                WinHttpReadData(req.0, body[start..].as_mut_ptr().cast(), avail, &mut read)
                    .map_err(|e| NetError::Offline(format!("read: {e}")))?;
            }
            body.truncate(start + read as usize);
            if read == 0 {
                break;
            }
        }
        Ok(Response { status, body })
    }
}

impl WsConnect for WinHttp {
    fn connect(&self, url: &str) -> Result<Box<dyn WebSocket>, NetError> {
        let url = url.replacen("wss://", "https://", 1);
        let (conn, req) = self.open(Method::Get.as_str(), &url)?;
        // SAFETY: valid request handle; this option takes no buffer.
        unsafe {
            WinHttpSetOption(Some(req.0), WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET, None)
                .map_err(|e| NetError::Bad(format!("websocket option: {e}")))?;
        }
        let status = Self::exchange(&req, &[], None)?;
        if status != 101 {
            return Err(NetError::Status(status, "websocket upgrade refused".into()));
        }
        // SAFETY: the request got a 101 answer.
        let ws = handle(
            unsafe { WinHttpWebSocketCompleteUpgrade(req.0, None) },
            "websocket upgrade",
        )?;
        drop(req);
        let raw = ws.0;
        std::mem::forget(ws); // owned by the AtomicPtr below
        Ok(Box::new(WinWs {
            ws: AtomicPtr::new(raw),
            _conn: conn,
        }))
    }
}

struct WinWs {
    ws: AtomicPtr<c_void>,
    _conn: Handle,
}

impl WebSocket for WinWs {
    fn send_text(&self, text: &str) -> Result<(), NetError> {
        let h = self.ws.load(Ordering::Acquire);
        if h.is_null() {
            return Err(NetError::Offline("websocket closed".into()));
        }
        // SAFETY: a live websocket handle (or one closed under us, which
        // WinHTTP reports as an error).
        let rc = unsafe {
            WinHttpWebSocketSend(
                h,
                WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE,
                Some(text.as_bytes()),
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(NetError::Offline(format!("websocket send: error {rc}")))
        }
    }

    fn recv_text(&self) -> Result<String, NetError> {
        let mut msg = Vec::new();
        let mut buf = vec![0u8; 4096];
        loop {
            let h = self.ws.load(Ordering::Acquire);
            if h.is_null() {
                return Err(NetError::Offline("websocket closed".into()));
            }
            let mut read = 0u32;
            let mut kind = WINHTTP_WEB_SOCKET_BUFFER_TYPE(0);
            // SAFETY: `buf` is writable for its length.
            let rc = unsafe {
                WinHttpWebSocketReceive(
                    h,
                    buf.as_mut_ptr().cast(),
                    buf.len() as u32,
                    &mut read,
                    &mut kind,
                )
            };
            if rc != 0 {
                return Err(NetError::Offline(format!("websocket receive: error {rc}")));
            }
            if kind == WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE {
                return Err(NetError::Offline("websocket closed by server".into()));
            }
            if kind == WINHTTP_WEB_SOCKET_UTF8_FRAGMENT_BUFFER_TYPE
                || kind == WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE
            {
                msg.extend_from_slice(&buf[..read as usize]);
                if msg.len() > MAX_WS_MESSAGE {
                    return Err(NetError::Bad("websocket message too large".into()));
                }
                if kind == WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE {
                    return String::from_utf8(msg)
                        .map_err(|_| NetError::Bad("websocket text not UTF-8".into()));
                }
            }
            // Binary frames: not used by Realtime's JSON protocol; skipped.
        }
    }

    fn close(&self) {
        let h = self.ws.swap(std::ptr::null_mut(), Ordering::AcqRel);
        if !h.is_null() {
            // SAFETY: closed once (swapped out); a blocked receive returns.
            unsafe {
                let _ = WinHttpCloseHandle(h);
            }
        }
    }
}

impl Drop for WinWs {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_urls() {
        assert_eq!(
            split("https://abc.supabase.co/rest/v1/x?y=1").unwrap(),
            ("abc.supabase.co".into(), 443, "/rest/v1/x?y=1".into())
        );
        assert_eq!(
            split("https://h:8443").unwrap(),
            ("h".into(), 8443, "/".into())
        );
        assert!(split("http://h/").is_err());
    }
}
