//! Remote commands: what a pending row means and whether to apply it.
//! Pure (no I/O), so every rule is unit-tested.
//!
//! Rules (ARCHITECTURE "Accounts & remote model"):
//! - **Replay**: `seq` must be above `remote.last_command_seq`. A pending row
//!   at or below it was applied already (the ack got lost): ack it again.
//! - **Expiry**: judged against the **server's** clock (`server_now_ms`
//!   from the same answer), so a wrong PC clock can't revive a command.
//! - **Signature** (S14b): required. The command must carry the phone's
//!   nonce and an Ed25519 signature over [`crate::keys::command_message`]
//!   that one of the issuing partner's registered keys verifies. Keys come
//!   with the pending commands, so a removed key stops working at once.
//! - **Nonce**: a signed command already handled under another seq (a
//!   replayed row) is rejected; the device keeps recent nonces until they
//!   expire (`remote.used_nonces`).
//! - Payloads are parsed strictly; anything odd is rejected, never guessed.

use blockit_core::config::{Strictness, UninstallToken, UsedNonce, WrongPolicy};
use std::collections::HashMap;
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
    /// Chosen by the phone and covered by the signature (S14b).
    #[serde(default)]
    pub nonce: Option<Uuid>,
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
    /// S17c: how "This is wrong" works (wait, uses a day, tell or ask).
    SetWrongPolicy(WrongPolicy),
    /// Leave YouTube out of SafeSearch (true) or restrict it again.
    SetAllowYoutube(bool),
    /// The partner allows the update to this version (never an uninstall).
    ApproveUpdate { version: String },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    Apply(Action),
    /// Applied before; only the ack was missing.
    AckAgain,
    Reject(String),
}

/// The signing keys the device knows, by partner (from
/// `device_pending_commands().keys`).
pub type PartnerKeys = HashMap<Uuid, Vec<String>>;

pub fn decide(
    c: &PendingCommand,
    device_id: Uuid,
    last_seq: u64,
    server_now_ms: i64,
    keys: &PartnerKeys,
    used: &[UsedNonce],
) -> Decision {
    if c.seq <= last_seq {
        return Decision::AckAgain;
    }
    if c.expires_at_ms <= server_now_ms {
        return Decision::Reject("expired".into());
    }
    let (Some(partner), Some(nonce), Some(sig)) = (c.issued_by, c.nonce, c.signature.as_deref())
    else {
        return Decision::Reject("not signed".into());
    };
    let Some(theirs) = keys.get(&partner).filter(|k| !k.is_empty()) else {
        return Decision::Reject("no signing key for this partner".into());
    };
    let msg = crate::keys::command_message(
        &device_id.to_string(),
        &nonce.to_string(),
        &c.kind,
        &c.payload,
        c.expires_at_ms,
    );
    if !theirs.iter().any(|k| crate::keys::verify_b64(k, &msg, sig)) {
        return Decision::Reject("bad signature".into());
    }
    if used.iter().any(|u| u.nonce == nonce) {
        return Decision::Reject("replayed".into());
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
        "set_wrong_policy" => {
            use blockit_core::config::{WRONG_LIMIT_MAX, WRONG_WAIT_MAX, WRONG_WAIT_MIN};
            let n = |k: &str| field(p, k).and_then(Value::as_u64);
            let wait = n("wait_secs").ok_or("wait_secs missing")?;
            let limit = n("daily_limit").ok_or("daily_limit missing")?;
            if !(WRONG_WAIT_MIN as u64..=WRONG_WAIT_MAX as u64).contains(&wait) {
                return Err(format!("wait_secs must be {WRONG_WAIT_MIN}..{WRONG_WAIT_MAX}"));
            }
            if limit > WRONG_LIMIT_MAX as u64 {
                return Err(format!("daily_limit must be 0..{WRONG_LIMIT_MAX}"));
            }
            Action::SetWrongPolicy(WrongPolicy {
                wait_secs: wait as u32,
                daily_limit: limit as u32,
                ask: field(p, "ask").and_then(Value::as_bool).ok_or("ask missing")?,
            })
        }
        "set_allow_youtube" => Action::SetAllowYoutube(
            field(p, "allow").and_then(Value::as_bool).ok_or("allow missing")?,
        ),
        "approve_update" => {
            let v = field(p, "version").and_then(Value::as_str).ok_or("version missing")?;
            if v.len() > 32 || v.starts_with('v') || crate::update::parse_version(v).is_none() {
                return Err("bad version".into());
            }
            Action::ApproveUpdate { version: v.into() }
        }
        _ => return Err("unknown command".into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: i64 = 1_800_000_000_000;

    const DEV: Uuid = Uuid::from_u128(1);
    const PARTNER: Uuid = Uuid::from_u128(9);

    fn key() -> crate::keys::DeviceKey {
        crate::keys::DeviceKey::from_seed(&zeroize::Zeroizing::new([3u8; 32]))
    }

    fn keys() -> PartnerKeys {
        HashMap::from([(PARTNER, vec![key().public_b64()])])
    }

    fn sign(c: &mut PendingCommand) {
        let msg = crate::keys::command_message(
            &DEV.to_string(),
            &c.nonce.unwrap().to_string(),
            &c.kind,
            &c.payload,
            c.expires_at_ms,
        );
        c.signature = Some(key().sign_b64(&msg));
    }

    /// A correctly signed command.
    fn cmd(seq: u64, kind: &str, payload: Value) -> PendingCommand {
        let mut c = PendingCommand {
            id: Uuid::nil(),
            seq,
            kind: kind.into(),
            payload,
            issued_by: Some(PARTNER),
            expires_at_ms: NOW + 60_000,
            signature: None,
            nonce: Some(Uuid::from_u128(1000 + seq as u128)),
        };
        sign(&mut c);
        c
    }

    fn d(c: &PendingCommand, last: u64) -> Decision {
        decide(c, DEV, last, NOW, &keys(), &[])
    }

    #[test]
    fn replay_and_expiry() {
        assert_eq!(d(&cmd(5, "resume", json!({})), 5), Decision::AckAgain);
        assert_eq!(d(&cmd(4, "resume", json!({})), 5), Decision::AckAgain);
        assert_eq!(d(&cmd(6, "resume", json!({})), 5), Decision::Apply(Action::Resume));
        let mut old = cmd(6, "resume", json!({}));
        old.expires_at_ms = NOW;
        sign(&mut old);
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
        assert_eq!(
            d(&cmd(1, "set_wrong_policy", json!({"wait_secs": 30, "daily_limit": 1, "ask": true})), 0),
            Decision::Apply(Action::SetWrongPolicy(WrongPolicy { wait_secs: 30, daily_limit: 1, ask: true }))
        );
        for bad in [
            json!({"wait_secs": 2, "daily_limit": 1, "ask": true}),
            json!({"wait_secs": 30, "daily_limit": 11, "ask": true}),
            json!({"wait_secs": 30, "daily_limit": 1}),
        ] {
            assert!(matches!(d(&cmd(1, "set_wrong_policy", bad), 0), Decision::Reject(_)));
        }
        assert!(matches!(d(&cmd(1, "explode", json!({})), 0), Decision::Reject(_)));
        assert!(matches!(d(&cmd(1, "resume", json!([1])), 0), Decision::Reject(_)));
        assert_eq!(
            d(&cmd(1, "approve_update", json!({"version": "1.2.3"})), 0),
            Decision::Apply(Action::ApproveUpdate { version: "1.2.3".into() })
        );
        for bad in [json!({}), json!({"version": "latest"}), json!({"version": "v1.2.3"}), json!({"version": 1})] {
            assert!(matches!(d(&cmd(1, "approve_update", bad), 0), Decision::Reject(_)));
        }
        for allow in [true, false] {
            assert_eq!(
                d(&cmd(1, "set_allow_youtube", json!({"allow": allow})), 0),
                Decision::Apply(Action::SetAllowYoutube(allow))
            );
        }
        for bad in [json!({}), json!({"allow": "yes"}), json!({"allow": 1})] {
            assert!(matches!(d(&cmd(1, "set_allow_youtube", bad), 0), Decision::Reject(_)));
        }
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

    #[test]
    fn every_command_must_be_signed_by_the_issuing_partner() {
        let good = cmd(2, "pause", json!({"minutes": 10}));
        assert_eq!(d(&good, 0), Decision::Apply(Action::Pause { minutes: 10 }));

        let mut unsigned = good.clone();
        unsigned.signature = None;
        assert_eq!(d(&unsigned, 0), Decision::Reject("not signed".into()));
        let mut no_nonce = good.clone();
        no_nonce.nonce = None;
        assert_eq!(d(&no_nonce, 0), Decision::Reject("not signed".into()));
        let mut orphan = good.clone();
        orphan.issued_by = None;
        assert_eq!(d(&orphan, 0), Decision::Reject("not signed".into()));

        // Issued by a partner the device has no key for, or signed by another key.
        let mut other = good.clone();
        other.issued_by = Some(Uuid::from_u128(10));
        assert_eq!(d(&other, 0), Decision::Reject("no signing key for this partner".into()));
        let mut ks = keys();
        let stranger = crate::keys::DeviceKey::from_seed(&zeroize::Zeroizing::new([4u8; 32]));
        ks.insert(Uuid::from_u128(10), vec![stranger.public_b64()]);
        assert_eq!(decide(&other, DEV, 0, NOW, &ks, &[]), Decision::Reject("bad signature".into()));

        // Any field changed after signing breaks it.
        let edits: [fn(&mut PendingCommand); 4] = [
            |c| c.payload = json!({"minutes": 200}),
            |c| c.kind = "set_strictness".into(),
            |c| c.expires_at_ms += 1,
            |c| c.nonce = Some(Uuid::from_u128(77)),
        ];
        for f in edits {
            let mut t = good.clone();
            f(&mut t);
            assert_eq!(d(&t, 0), Decision::Reject("bad signature".into()));
        }
        // Signed for another device.
        assert_eq!(
            decide(&good, Uuid::from_u128(2), 0, NOW, &keys(), &[]),
            Decision::Reject("bad signature".into())
        );
        // A second key of the same partner (another phone) works too.
        let mut two = keys();
        two.get_mut(&PARTNER).unwrap().insert(0, "A".repeat(43) + "=");
        assert_eq!(
            decide(&good, DEV, 0, NOW, &two, &[]),
            Decision::Apply(Action::Pause { minutes: 10 })
        );
        // Payload key order doesn't matter (canonical JSON).
        let mut reordered = cmd(3, "add_allow", json!({"domain": "example.com", "app": "x.exe"}));
        reordered.payload = serde_json::from_str(r#"{"app":"x.exe","domain":"example.com"}"#).unwrap();
        assert!(matches!(d(&reordered, 0), Decision::Apply(_)));
    }

    #[test]
    fn a_replayed_signed_command_is_refused() {
        let c = cmd(7, "pause", json!({"minutes": 10}));
        let used = [UsedNonce { nonce: c.nonce.unwrap(), expires_at_ms: c.expires_at_ms }];
        assert_eq!(
            decide(&c, DEV, 6, NOW, &keys(), &used),
            Decision::Reject("replayed".into())
        );
    }
}
