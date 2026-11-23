//! blockit-agent: runs in each user session with no window. Watches the
//! foreground context, reads screen text, captures and classifies the screen,
//! and draws the overlay. Real work starts in S2; for now it only proves the
//! workspace links.

fn main() {
    let cfg = blockit_core::config::Config::default();
    println!(
        "blockit-agent {} (protocol {}, strictness {:?})",
        blockit_core::VERSION,
        blockit_core::ipc::PROTOCOL_VERSION,
        blockit_detect::Strictness::default().max(cfg.strictness),
    );
}
