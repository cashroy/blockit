//! macOS [`SecretStore`] for the service's config and uninstall ticket.
//!
//! Windows seals with machine DPAPI inside an admin-only folder. On macOS
//! the protection is the folder itself: `data_dir()` is `root:wheel 0700`
//! (made so by [`secure_dir`] at every start), so a standard user can
//! neither read the password hash nor drop in a new config. "Sealing" here
//! is only a header that marks the file as ours, so a stray file is never
//! read as a config. An admin can change anything on a Mac, as on Windows:
//! the password gate is for the user being protected, not for the owner.

use blockit_core::platform::{PlatformError, PlatformResult, SecretStore};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;

const MAGIC: &[u8] = b"BLOCKIT-MAC1\n";

#[derive(Debug, Clone, Copy, Default)]
pub struct RootDir;

impl SecretStore for RootDir {
    fn seal(&self, plaintext: &[u8]) -> PlatformResult<Vec<u8>> {
        let mut v = Vec::with_capacity(MAGIC.len() + plaintext.len());
        v.extend_from_slice(MAGIC);
        v.extend_from_slice(plaintext);
        Ok(v)
    }

    fn unseal(&self, sealed: &[u8]) -> PlatformResult<Vec<u8>> {
        sealed
            .strip_prefix(MAGIC)
            .map(<[u8]>::to_vec)
            .ok_or_else(|| PlatformError::Other("not a block it data file".into()))
    }
}

/// Make `dir` (and its parent) exist, owned by root with mode 0700 when we
/// run as root. Run as a normal user (`--console`), only 0700.
pub fn secure_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    if blockit_core::sock::euid() == 0 {
        std::os::unix::fs::chown(dir, Some(0), Some(0))?;
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    let m = std::fs::metadata(dir)?;
    if blockit_core::sock::euid() == 0 && (m.uid() != 0 || m.mode() & 0o077 != 0) {
        return Err(std::io::Error::other("data folder isn't root-only"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_rejects_foreign() {
        let s = RootDir.seal(b"{}").unwrap();
        assert_eq!(RootDir.unseal(&s).unwrap(), b"{}");
        assert!(RootDir.unseal(b"{}").is_err());
    }

    #[test]
    fn dir_is_private() {
        let d = std::env::temp_dir().join(format!("blockit-store-{}", std::process::id()));
        secure_dir(&d).unwrap();
        let mode = std::fs::metadata(&d).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o700);
        let _ = std::fs::remove_dir_all(&d);
    }
}
