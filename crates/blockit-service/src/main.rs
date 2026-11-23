//! blockit-service: the Windows service (SYSTEM, session 0). Owns config and
//! the password hash, enforces DNS/browser policies, syncs with Supabase,
//! launches and watches agents, and gates uninstall. Becomes a real service
//! in S8; for now it only proves the workspace links.

fn main() {
    println!(
        "blockit-service {} (protocol {}, config v{})",
        blockit_core::VERSION,
        blockit_core::ipc::PROTOCOL_VERSION,
        blockit_core::config::CONFIG_VERSION,
    );
}
