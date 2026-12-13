//! DPAPI sealing (Windows): the [`SecretStore`] the service keeps its config
//! in (S9).
//!
//! Uses the **current account's** DPAPI key, not the machine key: the
//! service runs as LocalSystem, so only SYSTEM can unseal `config.dat`
//! (a machine-scope blob could be unsealed by any process that can read the
//! file). In `--console` dev mode it's the developer's own account. A fixed
//! entropy value ties blobs to block it, so a blob sealed by another app for
//! the same account doesn't unseal here.

use crate::platform::{PlatformError, PlatformResult, SecretStore};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_LOCAL_MACHINE, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    CryptUnprotectData,
};
use windows::core::w;

const ENTROPY: &[u8] = b"blockit.config.v1";

/// DPAPI for the account this process runs as.
#[derive(Debug, Default, Clone, Copy)]
pub struct Dpapi;

fn blob(b: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: b.len() as u32,
        pbData: b.as_ptr() as *mut u8,
    }
}

/// Copy DPAPI's output out and free it.
///
/// # Safety
/// `out` must have been filled by a successful DPAPI call.
unsafe fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    if out.pbData.is_null() {
        return Vec::new();
    }
    // SAFETY: DPAPI wrote `cbData` bytes at `pbData` (caller's contract).
    let v = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
    // SAFETY: DPAPI allocates its output with LocalAlloc.
    unsafe {
        LocalFree(Some(HLOCAL(out.pbData.cast())));
    }
    v
}

impl SecretStore for Dpapi {
    fn seal(&self, plaintext: &[u8]) -> PlatformResult<Vec<u8>> {
        let input = blob(plaintext);
        let entropy = blob(ENTROPY);
        let mut out = CRYPT_INTEGER_BLOB::default();
        // SAFETY: input/entropy borrow live slices; DPAPI only reads them.
        unsafe {
            CryptProtectData(
                &input,
                w!("block it config"),
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
            .map_err(|e| PlatformError::Other(format!("DPAPI seal: {e}")))?;
            Ok(take(out))
        }
    }

    fn unseal(&self, sealed: &[u8]) -> PlatformResult<Vec<u8>> {
        let input = blob(sealed);
        let entropy = blob(ENTROPY);
        let mut out = CRYPT_INTEGER_BLOB::default();
        // SAFETY: as in `seal`.
        unsafe {
            CryptUnprotectData(
                &input,
                None,
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
            .map_err(|e| PlatformError::Other(format!("DPAPI unseal: {e}")))?;
            Ok(take(out))
        }
    }
}

const DEV_ENTROPY: &[u8] = b"blockit.dev.v1";

/// S16d dev frames: DPAPI **machine** scope, so an admin terminal running
/// `tools/eval` can read what the service (SYSTEM) saved. The files sit in
/// the admin-only `%ProgramData%\blockit\dev`; the seal keeps them unreadable
/// off this PC (another machine, a copied disk image without this Windows).
#[derive(Debug, Default, Clone, Copy)]
pub struct DpapiMachine;

impl SecretStore for DpapiMachine {
    fn seal(&self, plaintext: &[u8]) -> PlatformResult<Vec<u8>> {
        let input = blob(plaintext);
        let entropy = blob(DEV_ENTROPY);
        let mut out = CRYPT_INTEGER_BLOB::default();
        // SAFETY: input/entropy borrow live slices; DPAPI only reads them.
        unsafe {
            CryptProtectData(
                &input,
                w!("block it dev frame"),
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN | CRYPTPROTECT_LOCAL_MACHINE,
                &mut out,
            )
            .map_err(|e| PlatformError::Other(format!("DPAPI seal: {e}")))?;
            Ok(take(out))
        }
    }

    fn unseal(&self, sealed: &[u8]) -> PlatformResult<Vec<u8>> {
        let input = blob(sealed);
        let entropy = blob(DEV_ENTROPY);
        let mut out = CRYPT_INTEGER_BLOB::default();
        // SAFETY: as in `seal`.
        unsafe {
            CryptUnprotectData(
                &input,
                None,
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
            .map_err(|e| PlatformError::Other(format!("DPAPI unseal: {e}")))?;
            Ok(take(out))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machine_scope_round_trip() {
        let d = DpapiMachine;
        let sealed = d.seal(b"frame").unwrap();
        assert_eq!(d.unseal(&sealed).unwrap(), b"frame");
        // Different entropy: the config store can't open a dev blob.
        assert!(Dpapi.unseal(&sealed).is_err());
    }

    #[test]
    fn seal_round_trip_and_tamper() {
        let d = Dpapi;
        let sealed = d.seal(b"{\"version\":1}").unwrap();
        assert!(!sealed.windows(7).any(|w| w == b"version"));
        assert_eq!(d.unseal(&sealed).unwrap(), b"{\"version\":1}");
        let mut bad = sealed.clone();
        let n = bad.len() - 5;
        bad[n] ^= 0x55;
        assert!(d.unseal(&bad).is_err());
        assert!(d.unseal(b"plain text").is_err());
    }
}
