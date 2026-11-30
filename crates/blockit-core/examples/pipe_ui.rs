//! Dev tool: talk to the service like the settings app does, one JSON
//! request per argument, and print each answer (S13 live tests).
//!
//!   cargo run -p blockit-core --example pipe_ui -- '{"type":"get_remote"}'
//!
//! Requests run in order on one connection, so an `unlock` first makes the
//! later ones unlocked. Passwords in the arguments are not echoed.

#[cfg(windows)]
fn main() {
    use blockit_core::ipc::{PIPE_NAME, PROTOCOL_VERSION, ServiceToUi, UiToService};
    use blockit_core::pipe::{Next, Pipe, Reader};
    use std::sync::Arc;

    let pipe = Arc::new(Pipe::connect(PIPE_NAME, 2000).expect("service not running"));
    let mut reader = Reader::new(pipe.clone()).expect("reader");
    let hello = UiToService::Hello {
        protocol: PROTOCOL_VERSION,
        ui_version: "pipe_ui".into(),
    };
    pipe.send(&hello, 3000).expect("send");
    let next = |reader: &mut Reader| match reader.next::<ServiceToUi>(&[], 40_000) {
        Ok(Next::Msg(m)) => serde_json::to_string(&m).unwrap_or_default(),
        other => format!("no answer ({:?})", other.err()),
    };
    println!("< {}", next(&mut reader));
    for arg in std::env::args().skip(1) {
        let req: UiToService = serde_json::from_str(&arg).expect("bad request JSON");
        let shown = if arg.contains("password") {
            "(request with a password)".into()
        } else {
            arg.clone()
        };
        println!("> {shown}");
        pipe.send(&req, 3000).expect("send");
        println!("< {}", next(&mut reader));
    }
}

#[cfg(not(windows))]
fn main() {}
