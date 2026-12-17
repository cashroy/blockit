//! macOS transport (S24): [`Http`] and [`WsConnect`] over `NSURLSession`,
//! the OS's own TLS, proxy settings and certificate store (no extra
//! crates), like WinHTTP on Windows.
//!
//! The session is ephemeral (no cookies, no cache on disk). Completion
//! handlers run on the session's own queue and hand their result to the
//! waiting thread through a channel, so calls block like WinHTTP's and
//! need no run loop on the calling thread.

use crate::http::{Http, NetError, Request, Response, WebSocket, WsConnect};
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::NSObjectProtocol;
use objc2::{AnyThread, ClassType};
use objc2_foundation::{
    NSData, NSError, NSHTTPURLResponse, NSMutableURLRequest, NSString, NSURL, NSURLResponse,
    NSURLSession, NSURLSessionConfiguration, NSURLSessionWebSocketCloseCode,
    NSURLSessionWebSocketMessage, NSURLSessionWebSocketTask,
};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// One `NSURLSession`. It is documented thread-safe.
pub struct MacHttp {
    session: Retained<NSURLSession>,
    timeout: Duration,
}

// SAFETY: NSURLSession is thread-safe (Apple: "the session object itself is
// fully thread-safe"); we only call its task factory methods.
unsafe impl Send for MacHttp {}
// SAFETY: as above.
unsafe impl Sync for MacHttp {}

impl std::fmt::Debug for MacHttp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MacHttp").finish_non_exhaustive()
    }
}

fn err_text(e: *mut NSError) -> String {
    if e.is_null() {
        return "unknown error".into();
    }
    // SAFETY: a non-null NSError handed to a completion handler.
    let e = unsafe { &*e };
    format!("{} ({})", e.localizedDescription(), e.code())
}

fn url(s: &str) -> Result<Retained<NSURL>, NetError> {
    NSURL::URLWithString(&NSString::from_str(s)).ok_or_else(|| NetError::Bad("bad URL".into()))
}

/// Status code and final URL of a response (`None`: not HTTP).
fn http_parts(r: *mut NSURLResponse) -> Option<(u16, String)> {
    if r.is_null() {
        return None;
    }
    // SAFETY: a non-null response handed to a completion handler.
    let r = unsafe { &*r };
    if !r.isKindOfClass(NSHTTPURLResponse::class()) {
        return None;
    }
    // SAFETY: checked just above that it is an NSHTTPURLResponse.
    let h = unsafe { &*(r as *const NSURLResponse as *const NSHTTPURLResponse) };
    let status = u16::try_from(h.statusCode()).unwrap_or(0);
    let final_url = r
        .URL()
        .and_then(|u| u.absoluteString())
        .map(|s| s.to_string())
        .unwrap_or_default();
    Some((status, final_url))
}

impl MacHttp {
    /// Timeouts are short: the service retries on its own schedule.
    pub fn new() -> Result<Self, NetError> {
        Self::with_timeout(20_000)
    }

    /// No answer for `ms` (connect, or between two packets) fails the
    /// request.
    pub fn with_timeout(ms: i32) -> Result<Self, NetError> {
        let cfg = NSURLSessionConfiguration::ephemeralSessionConfiguration();
        let secs = f64::from(ms.max(1000)) / 1000.0;
        cfg.setTimeoutIntervalForRequest(secs);
        cfg.setHTTPShouldSetCookies(false);
        cfg.setURLCache(None);
        let session = NSURLSession::sessionWithConfiguration(&cfg);
        Ok(Self {
            session,
            timeout: Duration::from_millis(ms.max(1000) as u64),
        })
    }

    fn request(&self, r: &Request) -> Result<Retained<NSMutableURLRequest>, NetError> {
        if !r.url.starts_with("https://") {
            return Err(NetError::Bad("only https".into()));
        }
        let req = NSMutableURLRequest::requestWithURL(&*url(&r.url)?);
        req.setHTTPMethod(&NSString::from_str(r.method.as_str()));
        req.setValue_forHTTPHeaderField(
            Some(&NSString::from_str(&format!(
                "blockit/{}",
                blockit_core::VERSION
            ))),
            &NSString::from_str("User-Agent"),
        );
        for (k, v) in &r.headers {
            req.setValue_forHTTPHeaderField(Some(&NSString::from_str(v)), &NSString::from_str(k));
        }
        if let Some(b) = &r.body {
            req.setHTTPBody(Some(&NSData::with_bytes(b)));
        }
        Ok(req)
    }

    /// S24: a GET saved to a file (for the update's .pkg), at most `max`
    /// bytes, `progress(bytes so far)` while it runs. The file is handed to
    /// `sink` in chunks once complete, then deleted. Redirects are
    /// followed (never HTTPS → HTTP). Returns the status and the final URL.
    pub fn download(
        &self,
        url_s: &str,
        max: u64,
        progress: &dyn Fn(u64),
        sink: &mut dyn FnMut(&[u8]) -> Result<(), String>,
    ) -> Result<(u16, String), NetError> {
        use std::io::Read;
        let req = self.request(&Request {
            method: crate::http::Method::Get,
            url: url_s.into(),
            headers: Vec::new(),
            body: None,
        })?;
        type Got = Result<(u16, String, std::path::PathBuf), NetError>;
        let (tx, rx) = channel::<Got>();
        let tx = Mutex::new(Some(tx));
        let tmp = std::env::temp_dir().join(format!(
            "blockit-download-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let keep = tmp.clone();
        let done = RcBlock::new(
            move |loc: *mut NSURL, resp: *mut NSURLResponse, e: *mut NSError| {
                let r: Got = if loc.is_null() {
                    Err(NetError::Offline(err_text(e)))
                } else {
                    // The system deletes `loc` when this handler returns: move
                    // it to our own name first.
                    // SAFETY: a non-null file URL handed to the handler.
                    let path = unsafe { &*loc }.path().map(|p| p.to_string());
                    match (path, http_parts(resp)) {
                        (Some(p), Some((status, fin))) => std::fs::rename(&p, &keep)
                            .or_else(|_| std::fs::copy(&p, &keep).map(|_| ()))
                            .map(|()| (status, fin, keep.clone()))
                            .map_err(|e| NetError::Bad(format!("save: {e}"))),
                        _ => Err(NetError::Bad("not an HTTP answer".into())),
                    }
                };
                if let Some(tx) = tx.lock().unwrap_or_else(|p| p.into_inner()).take() {
                    let _ = tx.send(r);
                }
            },
        );
        // SAFETY: the block is 'static and only sends on a channel.
        let task = unsafe {
            self.session
                .downloadTaskWithRequest_completionHandler(&req, &done)
        };
        task.resume();
        let got = loop {
            match rx.recv_timeout(Duration::from_millis(250)) {
                Ok(r) => break r,
                Err(RecvTimeoutError::Timeout) => {
                    let n = u64::try_from(task.countOfBytesReceived()).unwrap_or(0);
                    if n > max {
                        task.cancel();
                        let _ = rx.recv_timeout(Duration::from_secs(5));
                        let _ = std::fs::remove_file(&tmp);
                        return Err(NetError::Bad("download larger than expected".into()));
                    }
                    progress(n);
                }
                Err(RecvTimeoutError::Disconnected) => {
                    break Err(NetError::Offline("download ended".into()));
                }
            }
        };
        let (status, final_url, path) = got?;
        let mut feed = || -> Result<(), NetError> {
            if !final_url.starts_with("https://") {
                return Err(NetError::Bad("redirected off https".into()));
            }
            if status != 200 {
                return Ok(());
            }
            let mut f = std::fs::File::open(&path).map_err(|e| NetError::Bad(e.to_string()))?;
            let mut buf = vec![0u8; 256 * 1024];
            let mut total = 0u64;
            loop {
                let n = f.read(&mut buf).map_err(|e| NetError::Bad(e.to_string()))?;
                if n == 0 {
                    return Ok(());
                }
                total += n as u64;
                if total > max {
                    return Err(NetError::Bad("download larger than expected".into()));
                }
                sink(&buf[..n]).map_err(NetError::Bad)?;
            }
        };
        let r = feed();
        let _ = std::fs::remove_file(&path);
        r.map(|()| (status, final_url))
    }
}

impl Http for MacHttp {
    fn send(&self, r: &Request) -> Result<Response, NetError> {
        let req = self.request(r)?;
        type Got = Result<Response, NetError>;
        let (tx, rx) = channel::<Got>();
        let tx = Mutex::new(Some(tx));
        let done = RcBlock::new(
            move |data: *mut NSData, resp: *mut NSURLResponse, e: *mut NSError| {
                let r = match http_parts(resp) {
                    _ if !e.is_null() => Err(NetError::Offline(err_text(e))),
                    Some((status, fin)) if fin.starts_with("https://") => Ok(Response {
                        status,
                        body: if data.is_null() {
                            Vec::new()
                        } else {
                            // SAFETY: non-null NSData handed to the handler.
                            unsafe { &*data }.to_vec()
                        },
                    }),
                    Some(_) => Err(NetError::Bad("redirected off https".into())),
                    None => Err(NetError::Bad("not an HTTP answer".into())),
                };
                if let Some(tx) = tx.lock().unwrap_or_else(|p| p.into_inner()).take() {
                    let _ = tx.send(r);
                }
            },
        );
        // SAFETY: the block is 'static and only sends on a channel.
        let task = unsafe {
            self.session
                .dataTaskWithRequest_completionHandler(&req, &done)
        };
        task.resume();
        // The session's own timeout normally ends it first.
        match rx.recv_timeout(self.timeout * 3 + Duration::from_secs(5)) {
            Ok(r) => r,
            Err(_) => {
                task.cancel();
                Err(NetError::Offline("timed out".into()))
            }
        }
    }
}

/// One open WebSocket (`NSURLSessionWebSocketTask`).
struct MacWs {
    task: Retained<NSURLSessionWebSocketTask>,
    tx: Sender<Result<String, NetError>>,
    rx: Mutex<Receiver<Result<String, NetError>>>,
}

// SAFETY: NSURLSessionTask is thread-safe; send/receive/cancel may be
// called from any thread.
unsafe impl Send for MacWs {}
// SAFETY: as above.
unsafe impl Sync for MacWs {}

fn wait_error(rx: &Receiver<Option<String>>, within: Duration) -> Result<(), NetError> {
    match rx.recv_timeout(within) {
        Ok(None) => Ok(()),
        Ok(Some(e)) => Err(NetError::Offline(e)),
        Err(_) => Err(NetError::Offline("timed out".into())),
    }
}

impl WebSocket for MacWs {
    fn send_text(&self, text: &str) -> Result<(), NetError> {
        let msg = NSURLSessionWebSocketMessage::initWithString(
            NSURLSessionWebSocketMessage::alloc(),
            &NSString::from_str(text),
        );
        let (tx, rx) = channel::<Option<String>>();
        let tx = Mutex::new(Some(tx));
        let done = RcBlock::new(move |e: *mut NSError| {
            let r = (!e.is_null()).then(|| err_text(e));
            if let Some(tx) = tx.lock().unwrap_or_else(|p| p.into_inner()).take() {
                let _ = tx.send(r);
            }
        });
        // SAFETY: the block is 'static and only sends on a channel.
        unsafe { self.task.sendMessage_completionHandler(&msg, &done) };
        wait_error(&rx, Duration::from_secs(20))
    }

    fn recv_text(&self) -> Result<String, NetError> {
        let tx = Mutex::new(Some(self.tx.clone()));
        let done = RcBlock::new(
            move |m: *mut NSURLSessionWebSocketMessage, e: *mut NSError| {
                let r = if m.is_null() {
                    Err(NetError::Offline(err_text(e)))
                } else {
                    // SAFETY: a non-null message handed to the handler.
                    let m = unsafe { &*m };
                    Ok(match m.string() {
                        Some(s) => s.to_string(),
                        None => m
                            .data()
                            .map(|d| String::from_utf8_lossy(&d.to_vec()).into_owned())
                            .unwrap_or_default(),
                    })
                };
                if let Some(tx) = tx.lock().unwrap_or_else(|p| p.into_inner()).take() {
                    let _ = tx.send(r);
                }
            },
        );
        // SAFETY: the block is 'static and only sends on a channel.
        unsafe { self.task.receiveMessageWithCompletionHandler(&done) };
        self.rx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .recv()
            .unwrap_or_else(|_| Err(NetError::Offline("closed".into())))
    }

    fn close(&self) {
        self.task
            .cancelWithCloseCode_reason(NSURLSessionWebSocketCloseCode::NormalClosure, None);
        // Wakes a blocked `recv_text` even if the system never calls back.
        let _ = self.tx.send(Err(NetError::Offline("closed".into())));
    }
}

impl Drop for MacWs {
    fn drop(&mut self) {
        self.task
            .cancelWithCloseCode_reason(NSURLSessionWebSocketCloseCode::GoingAway, None);
    }
}

impl WsConnect for MacHttp {
    fn connect(&self, u: &str) -> Result<Box<dyn WebSocket>, NetError> {
        if !u.starts_with("wss://") {
            return Err(NetError::Bad("only wss".into()));
        }
        let task = self.session.webSocketTaskWithURL(&*url(u)?);
        task.resume();
        // A ping answered = the handshake finished (WinHTTP's connect
        // blocks until then too).
        let (tx, rx) = channel::<Option<String>>();
        let tx = Mutex::new(Some(tx));
        let pong = RcBlock::new(move |e: *mut NSError| {
            let r = (!e.is_null()).then(|| err_text(e));
            if let Some(tx) = tx.lock().unwrap_or_else(|p| p.into_inner()).take() {
                let _ = tx.send(r);
            }
        });
        // SAFETY: the block is 'static and only sends on a channel.
        unsafe { task.sendPingWithPongReceiveHandler(&pong) };
        if let Err(e) = wait_error(&rx, self.timeout) {
            task.cancel();
            return Err(e);
        }
        let (tx, rx) = channel();
        Ok(Box::new(MacWs {
            task,
            tx,
            rx: Mutex::new(rx),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Method;

    /// Real network (CI Mac): one HTTPS GET to GitHub's API.
    #[test]
    #[ignore = "network"]
    fn github_get() {
        let h = MacHttp::new().unwrap();
        let r = h
            .send(&Request {
                method: Method::Get,
                url: crate::update::LATEST_URL.into(),
                headers: vec![("Accept".into(), "application/vnd.github+json".into())],
                body: None,
            })
            .unwrap();
        assert!(r.status == 200 || r.status == 403, "status {}", r.status);
        assert!(!r.body.is_empty());
    }

    #[test]
    fn refuses_plain_http() {
        let h = MacHttp::new().unwrap();
        let r = h.send(&Request {
            method: Method::Get,
            url: "http://example.com/".into(),
            headers: Vec::new(),
            body: None,
        });
        assert!(matches!(r, Err(NetError::Bad(_))));
    }
}
