//! The app's connection to `blockit-service` over the named pipe.
//!
//! One request at a time: send a [`UiToService`], read one [`ServiceToUi`].
//! Connects lazily and reconnects once if the service went away (a new
//! connection starts locked, so the UI then asks for the password again).
//!
//! The password goes to the service, so the server must be the real one:
//! a pipe server in session 0 (the SYSTEM service), or in `--console` dev
//! mode our own `blockit-service.exe` next to this exe. Anything else could
//! be a fake server phishing for the password.

use blockit_core::ipc::{PIPE_NAME, PROTOCOL_VERSION, ServiceToUi, UiErrorCode, UiToService};
use blockit_core::pipe::{Next, Pipe, Reader, process_image, same_path};
use std::sync::{Arc, Mutex};

const SEND_TIMEOUT_MS: u32 = 3000;
/// Long enough for an Argon2id hash on a slow machine.
const REPLY_TIMEOUT_MS: u32 = 20_000;

#[derive(Debug)]
struct Conn {
    pipe: Arc<Pipe>,
    reader: Reader,
}

#[derive(Debug, Default)]
pub struct Link {
    conn: Mutex<Option<Conn>>,
}

fn trusted(p: &Pipe) -> bool {
    if p.server_session().ok() == Some(0) {
        return true;
    }
    let Ok(pid) = p.server_pid() else {
        return false;
    };
    let sibling = std::env::current_exe()
        .ok()
        .map(|e| e.with_file_name("blockit-service.exe"));
    match (process_image(pid), sibling) {
        (Some(a), Some(b)) => same_path(&a, &b),
        _ => false,
    }
}

fn connect() -> Result<Conn, String> {
    let pipe = Pipe::connect(PIPE_NAME, 2000).map_err(|_| "unreachable".to_string())?;
    if !trusted(&pipe) {
        return Err("untrusted".into());
    }
    let pipe = Arc::new(pipe);
    let mut reader = Reader::new(pipe.clone()).map_err(|e| e.to_string())?;
    pipe.send(
        &UiToService::Hello {
            protocol: PROTOCOL_VERSION,
            ui_version: blockit_core::VERSION.into(),
        },
        SEND_TIMEOUT_MS,
    )
    .map_err(|e| e.to_string())?;
    match reader.next::<ServiceToUi>(&[], 5000) {
        Ok(Next::Msg(ServiceToUi::Welcome { protocol, .. })) if protocol == PROTOCOL_VERSION => {
            Ok(Conn { pipe, reader })
        }
        Ok(Next::Msg(ServiceToUi::Welcome { .. })) => Err("protocol".into()),
        Ok(Next::Msg(ServiceToUi::Error { message, .. })) => Err(message),
        _ => Err("no welcome".into()),
    }
}

fn exchange(c: &mut Conn, req: &UiToService) -> Result<ServiceToUi, String> {
    c.pipe
        .send(req, SEND_TIMEOUT_MS)
        .map_err(|e| e.to_string())?;
    match c.reader.next::<ServiceToUi>(&[], REPLY_TIMEOUT_MS) {
        Ok(Next::Msg(m)) => Ok(m),
        Ok(_) => Err("the service didn't answer".into()),
        Err(e) => Err(e.to_string()),
    }
}

fn failure(why: &str) -> ServiceToUi {
    let message = match why {
        "unreachable" => "The block it. service isn't running.".to_string(),
        "untrusted" => {
            "Something other than the block it. service answered. Not sending the password."
                .to_string()
        }
        "protocol" => {
            "The app and the service are different versions. Reinstall block it.".to_string()
        }
        other => format!("Lost the connection to the service ({other})."),
    };
    ServiceToUi::Error {
        code: if why == "protocol" {
            UiErrorCode::ProtocolMismatch
        } else {
            UiErrorCode::Internal
        },
        message,
    }
}

impl Link {
    /// Send `req` and return the service's answer (errors become
    /// [`ServiceToUi::Error`]).
    pub fn call(&self, req: &UiToService) -> ServiceToUi {
        let mut slot = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let had = slot.is_some();
        for attempt in 0..2 {
            if slot.is_none() {
                match connect() {
                    Ok(c) => *slot = Some(c),
                    Err(e) => return failure(&e),
                }
            }
            let Some(c) = slot.as_mut() else {
                continue;
            };
            match exchange(c, req) {
                Ok(m) => return m,
                Err(e) => {
                    *slot = None;
                    // A stale connection (service restarted): one retry on
                    // a fresh one. Never resend on a connection we just made.
                    if !(attempt == 0 && had) {
                        return failure(&e);
                    }
                }
            }
        }
        failure("retry")
    }
}
