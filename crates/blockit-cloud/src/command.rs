//! Remote commands: what a pending row means and whether to apply it.
//! Pure (no I/O), so every rule is unit-tested.
//!
//! Rules (ARCHITECTURE "Accounts & remote model"):
//! - **Replay**: `seq` must be above `remote.last_command_seq`. A pending row
//!   at or below it was applied already (the ack got lost): ack it again.
//! - **Expiry**: judged against the **server's** clock (`server_now_ms`
//!   from the same answer), so a wrong PC clock can't revive a command.
//! - **Signature**: checked when the issuing partner's key is known (S14b
//!   registers partner keys); a bad signature is always rejected.
//! - Payloads are parsed strictly; anything odd is rejected, never guessed.

use blockit_core::config::{Strictness, UninstallToken};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

/// Longest pause a partner can send (the dashboard offers up to 4 h).
pub const MAX_REMOTE_PAUSE_MINUTES: u32 = 240;
/// Longest temporary allow from an approved unblock request.
pub const MAX_UNBLOCK_MINUTES: u32 = 240;

/// One row from `device_pending_commands()`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PendingCommand {
    pub id: Uuid,
    pub seq: u64,
    pub kind: String,
    #[serde(default)]
    pub payload: Value,
    pub issued_by: Option<Uuid>,
    pub expires_at_ms: i64,
    pub signature: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Pause { minutes: u32 },
    Resume,
    SetStrictness(Strictness),
    AddAllow { app: Option<String>, domain: Option<String> },
    UninstallToken(UninstallToken),
    /// New local password hash chosen on the partner's phone.
    ResetPassword(UninstallToken),
    ApproveUnblock { request_id: Uuid, minutes: u32 },
    DenyUnblock { request_id: Uuid },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    Apply(Action),
    /// Applied before; only the ack was missing.
    AckAgain,
    Reject(String),
}

/// Where a signature check stands for one command.
pub trait PartnerKeys {
    /// Base64 Ed25519 key of this partner, if they registered one.
    fn key_of(&self, partner: Uuid) -> Option<String>;
}

impl PartnerKeys for () {
    fn key_of(&self, _: Uuid) -> Option<String> {
        None
    }
}

pub fn decide(
    c: &PendingCommand,
    device_id: Uuid,
    last_seq: u64,
    server_now_ms: i64,
    keys: &dyn PartnerKeys,
) -> Decision {
    if c.seq <= last_seq {
        return Decision::AckAgain;
    }
    if c.expires_at_ms <= server_now_ms {
        return Decision::Reject("expired".into());
    }
    if let Some(key) = c.issued_by.and_then(|p| keys.key_of(p)) {
        let payload = serde_json::to_string(&c.payload).unwrap_or_default();
        let msg = crate::keys::command_message(
            &device_id.to_string(),
            c.seq,
            &c.kind,
            &payload,
            &c.expires_at_ms.to_string(),
        );
        let ok = c
            .signature
            .as_deref()
            .is_some_and(|s| crate::keys::verify_b64(&key, &msg, s));
        if !ok {
            return Decision::Reject("bad signature".into());
        }
    }
    match parse(&c.kind, &c.payload, server_now_ms) {
        Ok(a) => Decision::Apply(a),
        Err(e) => Decision::Reject(e),
    }
}

fn field<'a>(p: &'a Value, k: &str) -> Option<&'a Value> {
    p.as_object().and_then(|o| o.get(k))
}

fn minutes(p: &Value, max: u32) -> Result<u32, String> {
    let m = field(p, "minutes")
        .and_then(Value::as_u64)
        .ok_or("minutes missing")?;
    if m == 0 || m > max as u64 {
        return Err(format!("minutes must be 1..{max}"));
    }
    Ok(m as u32)
}

fn hashed(p: &Value, now_ms: i64) -> Result<UninstallToken, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct H {
        hash: String,
        expires_at_ms: i64,
    }
    let h: H = serde_json::from_value(p.clone()).map_err(|_| "payload must be {hash, expires_at_ms}")?;
    if !h.hash.starts_with("$argon2id$") || h.hash.len() > 256 {
        return Err("hash must be Argon2id".into());
    }
    if h.expires_at_ms <= now_ms {
        return Err("token already expired".into());
    }
    Ok(UninstallToken {
        hash: h.hash,
        expires_at_ms: h.expires_at_ms,
    })
}

fn clean_name(v: Option<&Value>, what: &str) -> Result<Option<String>, String> {
    let Some(v) = v else { return Ok(None) };
    let s = v.as_str().ok_or(format!("{what} must be text"))?;
    let s = s.trim().trim_end_matches('.').to_ascii_lowercase();
    let ok = !s.is_empty()
        && s.len() <= 253
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b));
    if !ok {
        return Err(format!("bad {what}"));
    }
    Ok(Some(s))
}

fn parse(kind: &str, p: &Value, now_ms: i64) -> Result<Action, String> {
    if !p.is_object() {
        return Err("payload must be an object".into());
    }
    Ok(match kind {
        "pause" => Action::Pause {
            minutes: minutes(p, MAX_REMOTE_PAUSE_MINUTES)?,
        },
        "resume" => Action::Resume,
        "set_strictness" => {
            let s = field(p, "strictness").ok_or("strictness missing")?;
            Action::SetStrictness(
                serde_json::from_value(s.clone()).map_err(|_| "unknown strictness")?,
            )
        }
        "add_allow" => {
            let app = clean_name(field(p, "app"), "app")?;
            let domain = clean_name(field(p, "domain"), "domain")?;
            if let Some(a) = &app
                && !a.ends_with(".exe")
            {
                return Err("app must be an .exe name".into());
            }
            if app.is_none() && domain.is_none() {
                return Err("app or domain needed".into());
            }
            Action::AddAllow { app, domain }
        }
        "uninstall_token" => Action::UninstallToken(hashed(p, now_ms)?),
        "reset_password" => Action::ResetPassword(hashed(p, now_ms)?),
        "approve_unblock" | "deny_unblock" => {
            let id = field(p, "request_id")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<Uuid>().ok())
                .ok_or("request_id missing")?;
            if kind == "deny_unblock" {
                Action::DenyUnblock { request_id: id }
            } else {
                Action::ApproveUnblock {
                    request_id: id,
                    minutes: minutes(p, MAX_UNBLOCK_MINUTES)?,
                }
            }
        }
        _ => return Err("unknown command".into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: i64 = 1_800_000_000_000;

    fn cmd(seq: u64, kind: &str, payload: Value) -> PendingCommand {
        PendingCommand {
            id: Uuid::nil(),
            seq,
            kind: kind.into(),
            payload,
            issued_by: Some(Uuid::from_u128(9)),
            expires_at_ms: NOW + 60_000,
            signature: None,
        }
    }

    fn d(c: &PendingCommand, last: u64) -> Decision {
        decide(c, Uuid::from_u128(1), last, NOW, &())
    }

    #[test]
    fn replay_and_expiry() {
        assert_eq!(d(&cmd(5, "resume", json!({})), 5), Decision::AckAgain);
        assert_eq!(d(&cmd(4, "resume", json!({})), 5), Decision::AckAgain);
        assert_eq!(d(&cmd(6, "resume", json!({})), 5), Decision::Apply(Action::Resume));
        let mut old = cmd(6, "resume", json!({}));
        old.expires_at_ms = NOW;
        assert_eq!(d(&old, 5), Decision::Reject("expired".into()));
    }

    #[test]
    fn payloads_are_strict() {
        assert_eq!(
            d(&cmd(1, "pause", json!({"minutes": 30})), 0),
            Decision::Apply(Action::Pause { minutes: 30 })
        );
        for bad in [json!({}), json!({"minutes": 0}), json!({"minutes": 241}), json!({"minutes": "5"})] {
            assert!(matches!(d(&cmd(1, "pause", bad), 0), Decision::Reject(_)));
        }
        assert_eq!(
            d(&cmd(1, "set_strictness", json!({"strictness": "strict"})), 0),
            Decision::Apply(Action::SetStrictness(Strictness::Strict))
        );
        assert!(matches!(
            d(&cmd(1, "set_strictness", json!({"strictness": "off"})), 0),
            Decision::Reject(_)
        ));
        assert_eq!(
            d(&cmd(1, "add_allow", json!({"app": " Blender.EXE "})), 0),
            Decision::Apply(Action::AddAllow { app: Some("blender.exe".into()), domain: None })
        );
        for bad in [json!({}), json!({"app": "C:\\x.exe"}), json!({"app": "x"}), json!({"domain": "a b"})] {
            assert!(matches!(d(&cmd(1, "add_allow", bad), 0), Decision::Reject(_)));
        }
        assert!(matches!(d(&cmd(1, "explode", json!({})), 0), Decision::Reject(_)));
        assert!(matches!(d(&cmd(1, "resume", json!([1])), 0), Decision::Reject(_)));
    }

    #[test]
    fn tokens_only_as_unexpired_argon2_hashes() {
        let ok = json!({"hash": "$argon2id$v=19$m=19456,t=2,p=1$abc$def", "expires_at_ms": NOW + 1000});
        assert!(matches!(
            d(&cmd(1, "uninstall_token", ok.clone()), 0),
            Decision::Apply(Action::UninstallToken(_))
        ));
        assert!(matches!(
            d(&cmd(1, "reset_password", ok), 0),
            Decision::Apply(Action::ResetPassword(_))
        ));
        for bad in [
            json!({"hash": "plain-secret", "expires_at_ms": NOW + 1000}),
            json!({"hash": "$argon2id$x", "expires_at_ms": NOW - 1}),
            json!({"hash": "$argon2id$x", "expires_at_ms": NOW + 1000, "token": "s"}),
        ] {
            assert!(matches!(d(&cmd(1, "uninstall_token", bad), 0), Decision::Reject(_)));
        }
    }

    struct Keys(String);
    impl PartnerKeys for Keys {
        fn key_of(&self, _: Uuid) -> Option<String> {
            Some(self.0.clone())
        }
    }

    #[test]
    fn signature_checked_when_partner_key_known() {
        let k = crate::keys::DeviceKey::from_seed(&zeroize::Zeroizing::new([3u8; 32]));
        let dev = Uuid::from_u128(1);
        let mut c = cmd(2, "pause", json!({"minutes": 10}));
        let keys = Keys(k.public_b64());
        assert_eq!(decide(&c, dev, 0, NOW, &keys), Decision::Reject("bad signature".into()));
        let msg = crate::keys::command_message(
            &dev.to_string(),
            2,
            "pause",
            r#"{"minutes":10}"#,
            &c.expires_at_ms.to_string(),
        );
        c.signature = Some(k.sign_b64(&msg));
        assert_eq!(
            decide(&c, dev, 0, NOW, &keys),
            Decision::Apply(Action::Pause { minutes: 10 })
        );
        c.payload = json!({"minutes": 200});
        assert_eq!(decide(&c, dev, 0, NOW, &keys), Decision::Reject("bad signature".into()));
    }
}
