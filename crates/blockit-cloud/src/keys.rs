//! The device's Ed25519 key (S13). The 32-byte seed is made from the OS
//! CSPRNG by the caller and kept only inside the DPAPI-sealed `cloud.dat`;
//! the backend gets the public half (`devices.public_key`, base64).
//!
//! Commands may carry a `signature` over [`command_message`]; partner keys
//! (WebAuthn/Ed25519 from the dashboard) come with S14b, so for now a
//! signature is checked only when the device knows a key for the partner
//! who issued the command.

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use zeroize::Zeroizing;

pub struct DeviceKey(SigningKey);

impl std::fmt::Debug for DeviceKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DeviceKey({})", self.public_b64())
    }
}

impl DeviceKey {
    pub fn from_seed(seed: &Zeroizing<[u8; 32]>) -> Self {
        Self(SigningKey::from_bytes(seed))
    }

    pub fn public_b64(&self) -> String {
        b64_encode(self.0.verifying_key().as_bytes())
    }

    /// Short id for logs and config (`remote.device_key_id`): the first 12
    /// base64 chars of the public key.
    pub fn key_id(&self) -> String {
        self.public_b64()[..12].to_string()
    }

    pub fn sign_b64(&self, msg: &[u8]) -> String {
        b64_encode(&self.0.sign(msg).to_bytes())
    }
}

/// Check a base64 Ed25519 signature with a base64 public key.
pub fn verify_b64(public_b64: &str, msg: &[u8], sig_b64: &str) -> bool {
    let (Some(pk), Some(sig)) = (b64_decode(public_b64), b64_decode(sig_b64)) else {
        return false;
    };
    let (Ok(pk), Ok(sig)) = (<[u8; 32]>::try_from(pk), <[u8; 64]>::try_from(sig)) else {
        return false;
    };
    let Ok(vk) = VerifyingKey::from_bytes(&pk) else {
        return false;
    };
    vk.verify(msg, &Signature::from_bytes(&sig)).is_ok()
}

/// The bytes a command signature covers: one line per field, so no field
/// can bleed into the next.
pub fn command_message(
    device_id: &str,
    seq: u64,
    kind: &str,
    payload_json: &str,
    expires_at: &str,
) -> Vec<u8> {
    format!("blockit-command-v1\n{device_id}\n{seq}\n{kind}\n{payload_json}\n{expires_at}")
        .into_bytes()
}

const ALPHA: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn b64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        out.push(ALPHA[(n >> 18) as usize & 63] as char);
        out.push(ALPHA[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            ALPHA[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            ALPHA[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

pub fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.trim_end_matches('=');
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0;
    for ch in s.bytes() {
        let v = ALPHA.iter().position(|&a| a == ch)? as u32;
        acc = acc << 6 | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trip() {
        for n in 0..70u8 {
            let d: Vec<u8> = (0..n).map(|i| i.wrapping_mul(37)).collect();
            assert_eq!(b64_decode(&b64_encode(&d)).unwrap(), d);
        }
        assert_eq!(b64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(b64_encode(b"fo"), "Zm8=");
        assert!(b64_decode("a*b").is_none());
    }

    #[test]
    fn key_matches_backend_format_and_signs() {
        let k = DeviceKey::from_seed(&Zeroizing::new([7u8; 32]));
        let pk = k.public_b64();
        // devices.public_key check: ^[A-Za-z0-9+/]{43}=$
        assert_eq!(pk.len(), 44);
        assert!(pk.ends_with('=') && !pk[..43].contains('='));
        let msg = command_message("d", 3, "pause", "{}", "2026-01-01T00:00:00Z");
        let sig = k.sign_b64(&msg);
        assert!(verify_b64(&pk, &msg, &sig));
        let other = command_message("d", 4, "pause", "{}", "2026-01-01T00:00:00Z");
        assert!(!verify_b64(&pk, &other, &sig));
        assert!(!verify_b64("bad", &msg, &sig));
    }
}
