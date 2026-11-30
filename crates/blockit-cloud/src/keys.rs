//! The device's Ed25519 key (S13). The 32-byte seed is made from the OS
//! CSPRNG by the caller and kept only inside the DPAPI-sealed `cloud.dat`;
//! the backend gets the public half (`devices.public_key`, base64).
//!
//! S14b: every command carries an Ed25519 `signature` over
//! [`command_message`], made on the partner's phone with a key that never
//! leaves it; the device gets its partners' public keys with its pending
//! commands and rejects anything unsigned (see `command::decide`).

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
/// can bleed into the next. The phone (apps/partner-web/src/sign.js) builds
/// the same text. `nonce` is chosen by the phone (the seq is only known
/// after the insert); the payload is [`canonical_json`].
pub fn command_message(
    device_id: &str,
    nonce: &str,
    kind: &str,
    payload: &serde_json::Value,
    expires_at_ms: i64,
) -> Vec<u8> {
    format!(
        "blockit-command-v2\n{device_id}\n{nonce}\n{kind}\n{}\n{expires_at_ms}",
        canonical_json(payload)
    )
    .into_bytes()
}

/// Compact JSON with object keys sorted (by bytes; payload keys are ASCII,
/// so the same order as JavaScript's default sort). Written out by hand
/// because serde_json's key order depends on a feature another crate in
/// the workspace may switch on.
pub fn canonical_json(v: &serde_json::Value) -> String {
    use serde_json::Value;
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .into_iter()
                .map(|k| format!("{}:{}", Value::String(k.clone()), canonical_json(&m[k])))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(a) => format!(
            "[{}]",
            a.iter().map(canonical_json).collect::<Vec<_>>().join(",")
        ),
        other => other.to_string(),
    }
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
        let p = serde_json::json!({});
        let msg = command_message("d", "n1", "pause", &p, 1);
        let sig = k.sign_b64(&msg);
        assert!(verify_b64(&pk, &msg, &sig));
        let other = command_message("d", "n2", "pause", &p, 1);
        assert!(!verify_b64(&pk, &other, &sig));
        assert!(!verify_b64("bad", &msg, &sig));
    }

    #[test]
    fn canonical_json_sorts_keys_at_every_level() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"request_id":"x","minutes":5,"z":{"b":[1,{"d":"\n\"","c":null}],"a":true}}"#,
        )
        .unwrap();
        assert_eq!(
            canonical_json(&v),
            r#"{"minutes":5,"request_id":"x","z":{"a":true,"b":[1,{"c":null,"d":"\n\""}]}}"#
        );
        // The exact text the website signs (apps/partner-web/test fixture).
        let msg = command_message(
            "11111111-1111-1111-1111-111111111111",
            "22222222-2222-2222-2222-222222222222",
            "pause",
            &serde_json::json!({"minutes": 30}),
            1_800_000_000_000,
        );
        assert_eq!(
            String::from_utf8(msg).unwrap(),
            "blockit-command-v2\n11111111-1111-1111-1111-111111111111\n22222222-2222-2222-2222-222222222222\npause\n{\"minutes\":30}\n1800000000000"
        );
    }

    /// A signature made by the website's code (WebCrypto Ed25519 in
    /// apps/partner-web/test/sign.test.mjs, fixed seed 0x2a * 32) verifies here.
    #[test]
    fn verifies_a_signature_made_by_the_website() {
        let k = DeviceKey::from_seed(&Zeroizing::new([0x2a; 32]));
        let msg = command_message(
            "11111111-1111-1111-1111-111111111111",
            "22222222-2222-2222-2222-222222222222",
            "pause",
            &serde_json::json!({"minutes": 30}),
            1_800_000_000_000,
        );
        // Ed25519 is deterministic: same key + message = same signature.
        assert_eq!(k.sign_b64(&msg), WEB_SIG);
        assert!(verify_b64(&k.public_b64(), &msg, WEB_SIG));
    }

    const WEB_SIG: &str =
        "wjg3OdzRzBkRuL/oVNhkQ9ncsk0t5r9Nc9QxpDjkiLl9yb+nouhOpwVgoouGsv6eb4TcUik+K2G5Ij9KZvnmBg==";
}
