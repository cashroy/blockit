//! Transport traits (HTTPS requests + one WebSocket), so the client logic is
//! OS-independent and testable. Windows: [`crate::winhttp`] (WinHTTP: the
//! OS's TLS, proxy settings and certificate store; no extra crates).

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Patch,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Patch => "PATCH",
        }
    }
}

#[derive(Clone)]
pub struct Request {
    pub method: Method,
    /// Full `https://` URL.
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

impl fmt::Debug for Request {
    // Headers carry the access token: never print them.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request")
            .field("method", &self.method)
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetError {
    /// No connection, DNS failure, TLS failure, timeout.
    Offline(String),
    /// The server answered with an error status.
    Status(u16, String),
    /// The answer wasn't what we expected.
    Bad(String),
}

impl fmt::Display for NetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Offline(e) => write!(f, "offline ({e})"),
            Self::Status(s, m) => write!(f, "HTTP {s}: {m}"),
            Self::Bad(m) => write!(f, "bad answer: {m}"),
        }
    }
}

impl std::error::Error for NetError {}

pub trait Http: Send + Sync {
    fn send(&self, req: &Request) -> Result<Response, NetError>;
}

/// One open WebSocket. `recv` blocks; `close` (from any thread) makes a
/// blocked `recv` return an error.
pub trait WebSocket: Send + Sync {
    fn send_text(&self, text: &str) -> Result<(), NetError>;
    fn recv_text(&self) -> Result<String, NetError>;
    fn close(&self);
}

pub trait WsConnect: Send + Sync {
    fn connect(&self, url: &str) -> Result<Box<dyn WebSocket>, NetError>;
}

/// Percent-encode a query value (RFC 3986 unreserved kept).
pub fn qs(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    for b in v.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
