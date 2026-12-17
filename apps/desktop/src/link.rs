//! The app's connection to `blockit-service`: the named pipe on Windows,
//! the Unix socket `/var/run/blockit.sock` on macOS (S24), same messages.
//!
//! One request at a time: send a [`UiToService`], read one [`ServiceToUi`].
//! Connects lazily and reconnects once if the service went away (a new
//! connection starts locked, so the UI then asks for the password again).
//!
//! The password goes to the service, so the server must be the real one:
//! on Windows a pipe server in session 0 (the SYSTEM service), on macOS a
//! socket server running as root (the launch daemon); in `--console` dev
//! mode our own `blockit-service` next to this exe. Anything else could be
//! a fake server phishing for the password.

use blockit_core::ipc::{PROTOCOL_VERSION, ServiceToUi, UiErrorCode, UiToService};
use std::sync::Mutex;

#[cfg(windows)]
use win::{Conn, connect_raw, exchange};

#[cfg(target_os = "macos")]
use mac::{Conn, connect_raw, exchange};

#[derive(Debug, Default)]
pub struct Link {
    conn: Mutex<Option<Conn>>,
}

fn hello() -> UiToService {
    UiToService::Hello {
        protocol: PROTOCOL_VERSION,
        ui_version: blockit_core::VERSION.into(),
    }
}

/// Connect, check the server and trade hellos.
fn connect() -> Result<Conn, String> {
    let mut c = connect_raw()?;
    match exchange(&mut c, &hello()) {
        Ok(ServiceToUi::Welcome { protocol, .. }) if protocol == PROTOCOL_VERSION => Ok(c),
        Ok(ServiceToUi::Welcome { .. }) => Err("protocol".into()),
        Ok(ServiceToUi::Error { message, .. }) => Err(message),
        _ => Err("no welcome".into()),
    }
}

#[cfg(windows)]
mod win {
    use blockit_core::ipc::{PIPE_NAME, ServiceToUi, UiToService};
    use blockit_core::pipe::{Next, Pipe, Reader, process_image, same_path};
    use std::sync::Arc;

    const SEND_TIMEOUT_MS: u32 = 3000;
    /// Long enough for an Argon2id hash on a slow machine.
    const REPLY_TIMEOUT_MS: u32 = 20_000;

    #[derive(Debug)]
    pub struct Conn {
        pipe: Arc<Pipe>,
        reader: Reader,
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

    pub fn connect_raw() -> Result<Conn, String> {
        let pipe = Pipe::connect(PIPE_NAME, 2000).map_err(|_| "unreachable".to_string())?;
        if !trusted(&pipe) {
            return Err("untrusted".into());
        }
        let pipe = Arc::new(pipe);
        let reader = Reader::new(pipe.clone()).map_err(|e| e.to_string())?;
        Ok(Conn { pipe, reader })
    }

    pub fn exchange(c: &mut Conn, req: &UiToService) -> Result<ServiceToUi, String> {
        c.pipe
            .send(req, SEND_TIMEOUT_MS)
            .map_err(|e| e.to_string())?;
        match c.reader.next::<ServiceToUi>(&[], REPLY_TIMEOUT_MS) {
            Ok(Next::Msg(m)) => Ok(m),
            Ok(_) => Err("the service didn't answer".into()),
            Err(e) => Err(e.to_string()),
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use blockit_core::ipc::{ServiceToUi, UiToService, read_frame, write_frame};
    use blockit_core::sock;
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;
    use std::time::Duration;

    const SEND_TIMEOUT: Duration = Duration::from_secs(3);
    /// Long enough for an Argon2id hash on a slow machine.
    const REPLY_TIMEOUT: Duration = Duration::from_secs(20);

    pub type Conn = UnixStream;

    /// The installed socket first, then the dev one (`--console`).
    fn sock_paths() -> Vec<PathBuf> {
        let mut v = Vec::new();
        if let Some(p) = std::env::var_os("BLOCKIT_SOCK") {
            v.push(PathBuf::from(p));
        }
        v.push(PathBuf::from(sock::SOCK_PATH));
        v.push(sock::dev_sock_path());
        v
    }

    /// Root (the launch daemon), or in dev mode our own `blockit-service`
    /// next to this exe, run by this user.
    fn trusted(s: &UnixStream) -> bool {
        let Ok(p) = sock::peer(s) else {
            return false;
        };
        if p.uid == 0 {
            return true;
        }
        let sibling = std::env::current_exe()
            .ok()
            .map(|e| e.with_file_name("blockit-service"));
        p.uid == sock::uid()
            && matches!(
                (sock::process_path(p.pid), sibling),
                (Some(a), Some(b)) if sock::same_file(&a, &b)
            )
    }

    pub fn connect_raw() -> Result<Conn, String> {
        let s = sock_paths()
            .into_iter()
            .find_map(|p| sock::connect(&p, SEND_TIMEOUT).ok())
            .ok_or("unreachable")?;
        if !trusted(&s) {
            return Err("untrusted".into());
        }
        s.set_read_timeout(Some(REPLY_TIMEOUT))
            .map_err(|e| e.to_string())?;
        Ok(s)
    }

    pub fn exchange(c: &mut Conn, req: &UiToService) -> Result<ServiceToUi, String> {
        write_frame(&mut *c, req).map_err(|e| e.to_string())?;
        read_frame(&mut *c).map_err(|e| e.to_string())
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
