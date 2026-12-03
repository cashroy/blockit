//! Supabase Realtime (Phoenix channels, JSON v1) messages. The device joins
//! one channel listening for `INSERT` on its own `commands` rows and (S15b)
//! any change to its own `content_nudges` row; RLS applies to Realtime too. A change is only a **wake-up**: the commands
//! themselves are always read through `device_pending_commands()`, so
//! nothing that arrives on the socket is trusted as a command.

use serde_json::{Value, json};
use uuid::Uuid;

/// Phoenix drops a socket after 60 s without a heartbeat.
pub const HEARTBEAT_SECS: u64 = 25;

pub fn topic(device: Uuid) -> String {
    format!("realtime:device-{device}")
}

pub fn join(device: Uuid, access_token: &str, r: u64) -> String {
    json!({
        "topic": topic(device),
        "event": "phx_join",
        "payload": {
            "config": {
                "broadcast": { "self": false },
                "presence": { "key": "" },
                "postgres_changes": [{
                    "event": "INSERT",
                    "schema": "public",
                    "table": "commands",
                    "filter": format!("device_id=eq.{device}"),
                }, {
                    "event": "*",
                    "schema": "public",
                    "table": "content_nudges",
                    "filter": format!("device_id=eq.{device}"),
                }],
                "private": false,
            },
            "access_token": access_token,
        },
        "ref": r.to_string(),
        "join_ref": r.to_string(),
    })
    .to_string()
}

pub fn heartbeat(r: u64) -> String {
    json!({"topic": "phoenix", "event": "heartbeat", "payload": {}, "ref": r.to_string()})
        .to_string()
}

/// Hand the channel a refreshed JWT (it would close when the old one
/// expires otherwise).
pub fn access_token(device: Uuid, access_token: &str, r: u64) -> String {
    json!({
        "topic": topic(device),
        "event": "access_token",
        "payload": { "access_token": access_token },
        "ref": r.to_string(),
    })
    .to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Incoming {
    /// Answer to one of our messages (`ref`): join, heartbeat, token.
    Reply { r: Option<u64>, ok: bool, why: String },
    /// A row was inserted into our commands (poll now), or (`content`) the
    /// person's quotes/verses/pack changed (check in now).
    Change { content: bool },
    /// The server says the subscription works (`ok`) or failed.
    System { ok: bool, why: String },
    /// The channel was closed or errored: reconnect.
    Closed(String),
    Other,
}

pub fn parse(text: &str) -> Incoming {
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return Incoming::Other;
    };
    let event = v.get("event").and_then(Value::as_str).unwrap_or("");
    let p = v.get("payload").cloned().unwrap_or(Value::Null);
    let status_ok = p.get("status").and_then(Value::as_str) == Some("ok");
    let why = || -> String {
        let m = p
            .pointer("/response/reason")
            .or_else(|| p.get("message"))
            .or_else(|| p.pointer("/response/message"))
            .and_then(Value::as_str)
            .unwrap_or("");
        m.chars().take(160).collect()
    };
    match event {
        "phx_reply" => Incoming::Reply {
            r: v.get("ref")
                .and_then(Value::as_str)
                .and_then(|s| s.parse().ok()),
            ok: status_ok,
            why: why(),
        },
        "postgres_changes" => Incoming::Change {
            content: p.pointer("/data/table").and_then(Value::as_str) == Some("content_nudges"),
        },
        "system" => Incoming::System {
            ok: status_ok,
            why: why(),
        },
        "phx_close" | "phx_error" => Incoming::Closed(why()),
        _ => Incoming::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_filters_on_own_device() {
        let d = Uuid::from_u128(0xab);
        let j: Value = serde_json::from_str(&join(d, "jwt", 1)).unwrap();
        assert_eq!(j["event"], "phx_join");
        assert_eq!(
            j["payload"]["config"]["postgres_changes"][0]["filter"],
            format!("device_id=eq.{d}")
        );
        assert_eq!(j["payload"]["config"]["postgres_changes"][1]["table"], "content_nudges");
        assert_eq!(
            j["payload"]["config"]["postgres_changes"][1]["filter"],
            format!("device_id=eq.{d}")
        );
        assert_eq!(j["payload"]["access_token"], "jwt");
    }

    #[test]
    fn parses_server_messages() {
        assert_eq!(
            parse(r#"{"event":"phx_reply","payload":{"status":"ok","response":{}},"ref":"3","topic":"phoenix"}"#),
            Incoming::Reply { r: Some(3), ok: true, why: String::new() }
        );
        assert_eq!(
            parse(r#"{"event":"postgres_changes","payload":{"data":{"type":"INSERT","table":"commands"}},"ref":null,"topic":"realtime:x"}"#),
            Incoming::Change { content: false }
        );
        assert_eq!(
            parse(r#"{"event":"postgres_changes","payload":{"data":{"type":"UPDATE","table":"content_nudges"}},"ref":null,"topic":"realtime:x"}"#),
            Incoming::Change { content: true }
        );
        assert!(matches!(
            parse(r#"{"event":"system","payload":{"status":"error","message":"no"},"topic":"realtime:x"}"#),
            Incoming::System { ok: false, .. }
        ));
        assert!(matches!(parse(r#"{"event":"phx_error","payload":{}}"#), Incoming::Closed(_)));
        assert_eq!(parse("garbage"), Incoming::Other);
    }
}
