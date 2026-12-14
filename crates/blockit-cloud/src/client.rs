//! Supabase REST calls the device makes: anonymous sign-in, token refresh,
//! RPCs (PostgREST `/rest/v1/rpc/*`) and inserts. The device only ever
//! uses the project's public (anon/publishable) key plus its own session;
//! RLS on the server decides what it may touch.

use crate::http::{Http, Method, NetError, Request};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use zeroize::Zeroizing;

/// Where the backend lives. Both values are public by design (they also
/// ship in the website); the service-role key never leaves Supabase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    /// `https://<ref>.supabase.co`
    pub url: String,
    /// Anon / publishable key.
    pub key: String,
}

impl Project {
    pub fn realtime_url(&self) -> String {
        format!(
            "{}/realtime/v1/websocket?apikey={}&vsn=1.0.0",
            self.url.replacen("https://", "wss://", 1),
            crate::http::qs(&self.key)
        )
    }
}

/// A device session from Supabase Auth.
#[derive(Clone, Deserialize)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
    /// Seconds.
    pub expires_in: u64,
    pub user: AuthUser,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tokens")
            .field("user", &self.user.id)
            .field("expires_in", &self.expires_in)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct AuthUser {
    pub id: Uuid,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub user_metadata: Value,
}

impl AuthUser {
    /// A name for the partner list: Google's name, else the email's first
    /// part (they can rename themselves on the website).
    pub fn display_name(&self) -> String {
        let meta = |k: &str| {
            self.user_metadata
                .get(k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let n = meta("full_name")
            .or_else(|| meta("name"))
            .or_else(|| self.email.as_deref().and_then(|e| e.split('@').next()).map(str::to_string))
            .unwrap_or_else(|| "Parent".into());
        n.chars().take(40).collect()
    }
}

#[derive(Debug)]
pub struct Client<'a> {
    pub http: &'a dyn Http,
    pub project: &'a Project,
}

impl std::fmt::Debug for dyn Http + '_ {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Http")
    }
}

/// Short message from an error body (PostgREST `{message}` or GoTrue
/// `{msg}`/`{error_description}`), never more than 200 chars.
fn error_text(body: &[u8]) -> String {
    let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let s = ["message", "msg", "error_description", "error"]
        .iter()
        .find_map(|k| v.get(k).and_then(Value::as_str))
        .map(str::to_string)
        .unwrap_or_else(|| String::from_utf8_lossy(body).into_owned());
    s.chars().take(200).collect()
}

impl Client<'_> {
    fn call(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        extra: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<Vec<u8>, NetError> {
        let mut headers = vec![
            ("apikey".to_string(), self.project.key.clone()),
            ("Content-Type".to_string(), "application/json".to_string()),
        ];
        if let Some(t) = token {
            headers.push(("Authorization".into(), format!("Bearer {t}")));
        }
        for (k, v) in extra {
            headers.push(((*k).into(), (*v).into()));
        }
        let req = Request {
            method,
            url: format!("{}{path}", self.project.url),
            headers,
            body: body.map(|b| serde_json::to_vec(b).unwrap_or_default()),
        };
        let resp = self.http.send(&req)?;
        if (200..300).contains(&resp.status) {
            Ok(resp.body)
        } else {
            Err(NetError::Status(resp.status, error_text(&resp.body)))
        }
    }

    fn tokens(&self, path: &str, body: Value) -> Result<Tokens, NetError> {
        let raw = Zeroizing::new(self.call(Method::Post, path, None, &[], Some(&body))?);
        serde_json::from_slice(&raw).map_err(|e| NetError::Bad(format!("auth answer: {e}")))
    }

    /// A new anonymous user: one per device (registration).
    pub fn sign_up_anonymously(&self) -> Result<Tokens, NetError> {
        self.tokens("/auth/v1/signup", serde_json::json!({ "data": {} }))
    }

    /// Swap a refresh token for a new session (rotation: the old refresh
    /// token is spent, so store the new one before using the session).
    pub fn refresh(&self, refresh_token: &str) -> Result<Tokens, NetError> {
        self.tokens(
            "/auth/v1/token?grant_type=refresh_token",
            serde_json::json!({ "refresh_token": refresh_token }),
        )
    }

    /// Call a Postgres function through PostgREST.
    pub fn rpc<T: DeserializeOwned>(
        &self,
        token: &str,
        name: &str,
        args: Value,
    ) -> Result<T, NetError> {
        let body = self.call(
            Method::Post,
            &format!("/rest/v1/rpc/{name}"),
            Some(token),
            &[],
            Some(&args),
        )?;
        let body = if body.is_empty() { b"null".to_vec() } else { body };
        serde_json::from_slice(&body).map_err(|e| NetError::Bad(format!("{name}: {e}")))
    }

    /// S16d: an RPC as the anonymous role (publishable key only, no
    /// account): "Help improve block it." works for every install.
    pub fn rpc_anon(&self, name: &str, args: Value) -> Result<(), NetError> {
        self.call(
            Method::Post,
            &format!("/rest/v1/rpc/{name}"),
            None,
            &[],
            Some(&args),
        )
        .map(|_| ())
    }

    /// Read rows: `query` is PostgREST's (`select=…&order=…`). RLS decides
    /// which rows come back.
    pub fn select<T: DeserializeOwned>(
        &self,
        token: &str,
        table: &str,
        query: &str,
    ) -> Result<Vec<T>, NetError> {
        let body = self.call(
            Method::Get,
            &format!("/rest/v1/{table}?{query}"),
            Some(token),
            &[],
            None,
        )?;
        serde_json::from_slice(&body).map_err(|e| NetError::Bad(format!("{table}: {e}")))
    }

    /// Update rows matching `filter` (`id=eq.…`).
    pub fn patch(&self, token: &str, table: &str, filter: &str, set: &Value) -> Result<(), NetError> {
        self.call(
            Method::Patch,
            &format!("/rest/v1/{table}?{filter}"),
            Some(token),
            &[("Prefer", "return=minimal")],
            Some(set),
        )
        .map(|_| ())
    }

    /// S15, the PC's first-run screen: a parent's email + password sign-in,
    /// used once to claim this PC's own pairing code and then signed out.
    /// Nothing of it is stored.
    pub fn sign_in_password(&self, email: &str, password: &str) -> Result<Tokens, NetError> {
        self.tokens(
            "/auth/v1/token?grant_type=password",
            serde_json::json!({ "email": email, "password": password }),
        )
    }

    /// S15: a new parent account from the PC (the confirmation email links
    /// to the website; no session until it's confirmed).
    pub fn sign_up_password(&self, email: &str, password: &str, redirect: &str) -> Result<(), NetError> {
        self.call(
            Method::Post,
            &format!("/auth/v1/signup?redirect_to={}", crate::http::qs(redirect)),
            None,
            &[],
            Some(&serde_json::json!({
                "email": email,
                "password": password,
                // The website's wording for this account (a parent).
                "data": { "kind": "parent" },
            })),
        )
        .map(|_| ())
    }

    /// S15: swap a PKCE code from the Google redirect for a session.
    pub fn exchange_pkce(&self, code: &str, verifier: &str) -> Result<Tokens, NetError> {
        self.tokens(
            "/auth/v1/token?grant_type=pkce",
            serde_json::json!({ "auth_code": code, "code_verifier": verifier }),
        )
    }

    /// End a session (its refresh token stops working).
    pub fn sign_out(&self, access_token: &str) -> Result<(), NetError> {
        self.call(
            Method::Post,
            "/auth/v1/logout?scope=local",
            Some(access_token),
            &[],
            None,
        )
        .map(|_| ())
    }

    /// Insert rows (an array) into a table; nothing is read back.
    pub fn insert(&self, token: &str, table: &str, rows: &Value) -> Result<(), NetError> {
        self.call(
            Method::Post,
            &format!("/rest/v1/{table}"),
            Some(token),
            &[("Prefer", "return=minimal")],
            Some(rows),
        )
        .map(|_| ())
    }

    /// S17c: insert one row and read back its server-made `id` (the RLS
    /// select policy must let the caller see the row).
    pub fn insert_returning_id(&self, token: &str, table: &str, row: &Value) -> Result<Uuid, NetError> {
        #[derive(Deserialize)]
        struct Row {
            id: Uuid,
        }
        let body = self.call(
            Method::Post,
            &format!("/rest/v1/{table}?select=id"),
            Some(token),
            &[("Prefer", "return=representation")],
            Some(row),
        )?;
        let rows: Vec<Row> =
            serde_json::from_slice(&body).map_err(|e| NetError::Bad(format!("{table}: {e}")))?;
        rows.first()
            .map(|r| r.id)
            .ok_or_else(|| NetError::Bad(format!("{table}: no row returned")))
    }
}

/// Answer of `device_checkin()`: the server clock plus what the device
/// should mirror locally.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct Checkin {
    pub now_ms: i64,
    #[serde(default)]
    pub partners: Vec<PartnerRow>,
    #[serde(default)]
    pub pending: u32,
    /// S15b: the person this device belongs to.
    #[serde(default)]
    pub person_id: Option<Uuid>,
    /// S15b: bumped whenever the person's quotes, verse picks or pack choice
    /// change (re-read them when it moves).
    #[serde(default)]
    pub content_rev: Option<i64>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct PartnerRow {
    pub partner_id: Uuid,
    pub display_name: String,
    pub role: String,
    pub paired_at_ms: i64,
}

/// Answer of `device_pending_commands()`.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Pending {
    pub now_ms: i64,
    #[serde(default)]
    pub commands: Vec<crate::command::PendingCommand>,
    /// S14b: the signing keys of this device's partners.
    #[serde(default)]
    pub keys: crate::command::PartnerKeys,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct PairingCode {
    pub code: String,
    pub expires_at_ms: i64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Response;
    use std::sync::Mutex;

    #[derive(Debug, Default)]
    struct Fake {
        seen: Mutex<Vec<Request>>,
        reply: Mutex<Vec<Response>>,
    }

    impl Http for Fake {
        fn send(&self, r: &Request) -> Result<Response, NetError> {
            self.seen.lock().unwrap().push(r.clone());
            Ok(self.reply.lock().unwrap().remove(0))
        }
    }

    fn proj() -> Project {
        Project {
            url: "https://ref.supabase.co".into(),
            key: "pk".into(),
        }
    }

    #[test]
    fn rpc_sends_key_and_bearer_and_maps_errors() {
        let f = Fake::default();
        f.reply.lock().unwrap().push(Response {
            status: 200,
            body: br#"{"now_ms":5,"partners":[],"pending":2}"#.to_vec(),
        });
        f.reply.lock().unwrap().push(Response {
            status: 403,
            body: br#"{"code":"42501","message":"not a device"}"#.to_vec(),
        });
        let p = proj();
        let c = Client { http: &f, project: &p };
        let got: Checkin = c.rpc("tok", "device_checkin", serde_json::json!({})).unwrap();
        assert_eq!(got.pending, 2);
        let e = c
            .rpc::<Checkin>("tok", "device_checkin", serde_json::json!({}))
            .unwrap_err();
        assert_eq!(e, NetError::Status(403, "not a device".into()));
        let seen = f.seen.lock().unwrap();
        assert_eq!(seen[0].url, "https://ref.supabase.co/rest/v1/rpc/device_checkin");
        assert!(seen[0].headers.contains(&("apikey".into(), "pk".into())));
        assert!(seen[0].headers.contains(&("Authorization".into(), "Bearer tok".into())));
        assert!(!format!("{:?}", seen[0]).contains("tok"));
    }

    #[test]
    fn realtime_url() {
        assert_eq!(
            proj().realtime_url(),
            "wss://ref.supabase.co/realtime/v1/websocket?apikey=pk&vsn=1.0.0"
        );
    }
}
