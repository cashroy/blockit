//! First-run "sign in" (S15): a parent signs in on the child's PC (email +
//! password, or Google in the system browser), and that session is used
//! **once** to claim this PC's own pairing code, then signed out. The PC
//! never keeps the parent's login, and the password only passes through
//! this process's memory on its way to Supabase.
//!
//! Google: Google refuses embedded web views, so the system browser opens
//! Supabase's Google sign-in with PKCE and a loopback redirect
//! (`http://127.0.0.1:<port>/callback`, RFC 8252). The redirect must be in
//! the Supabase project's allowed list (`http://127.0.0.1:*/**`).

use blockit_cloud::client::{Client, Tokens};
use blockit_cloud::http::NetError;
use blockit_cloud::winhttp::WinHttp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

/// How long the Google sign-in may take in the browser.
const GOOGLE_TIMEOUT: Duration = Duration::from_secs(300);

fn site_url() -> String {
    let v: Value = serde_json::from_str(include_str!("../../../config/site.json")).unwrap_or(Value::Null);
    v.get("site_url")
        .and_then(Value::as_str)
        .unwrap_or("https://blockit.cashroy.uk")
        .trim_end_matches('/')
        .to_string()
}

fn words(e: &NetError) -> String {
    match e {
        NetError::Offline(_) => "Can't reach block it. online. Check the internet connection.".into(),
        NetError::Status(_, m) if m.contains("Invalid login credentials") => {
            "That email and password don't match an account.".into()
        }
        NetError::Status(_, m) if m.contains("Email not confirmed") => {
            "Confirm your email first (we sent you a link), then sign in here.".into()
        }
        NetError::Status(_, m) | NetError::Bad(m) => m.clone(),
    }
}

/// S15b: a person the signed-in parent already manages.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersonChoice {
    id: String,
    name: String,
}

/// What signing in led to: paired (`name` = how the PC will show them), or
/// a choice of `people` to make first ("Who is this PC for?").
#[derive(Debug, Serialize)]
pub struct PairOutcome {
    name: Option<String>,
    people: Vec<PersonChoice>,
}

/// A sign-in waiting for "Who is this PC for?" (S15b): memory only, at
/// most 5 minutes, signed out when used, cancelled or replaced.
static HELD: Mutex<Option<(Tokens, Instant)>> = Mutex::new(None);
const HOLD_FOR: Duration = Duration::from_secs(5 * 60);

fn take_held() -> Option<(Tokens, Instant)> {
    HELD.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// Claim `code` with this session (into `person` when given), then end the
/// session either way.
fn claim_and_sign_out(c: &Client<'_>, t: &Tokens, code: &str, person: Option<&str>) -> Result<String, String> {
    let name = t.user.display_name();
    let r = c.rpc::<Value>(
        &t.access_token,
        "claim_pairing_code",
        json!({ "p_code": code, "p_display_name": name, "p_person": person }),
    );
    if let Err(e) = c.sign_out(&t.access_token) {
        eprintln!("blockit: sign-out after pairing failed: {e}");
    }
    match r {
        Ok(Value::Null) => Err("That pairing code has expired. A new one is on the screen: try again.".into()),
        Ok(_) => Ok(name),
        Err(e) => Err(words(&e)),
    }
}

/// After a sign-in: pair at once when they manage nobody yet, else hold
/// the session and ask who this PC is for.
fn pair_or_ask(c: &Client<'_>, t: Tokens, code: &str) -> Result<PairOutcome, String> {
    let people: Vec<PersonChoice> = c
        .select(&t.access_token, "people", "select=id,name&order=created_at.asc&limit=50")
        .unwrap_or_default();
    if people.is_empty() {
        let name = claim_and_sign_out(c, &t, code, None)?;
        return Ok(PairOutcome { name: Some(name), people });
    }
    if let Some((old, _)) = HELD
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .replace((t, Instant::now()))
    {
        let _ = c.sign_out(&old.access_token);
    }
    Ok(PairOutcome { name: None, people })
}

/// S15b: finish pairing a held sign-in: `person` = one of theirs, or none
/// for a new person.
#[tauri::command(async)]
pub fn account_pair_finish(code: String, person: Option<String>) -> Result<String, String> {
    let h = http()?;
    let p = blockit_cloud::project();
    let c = Client { http: &h, project: &p };
    match take_held() {
        Some((t, at)) if at.elapsed() < HOLD_FOR => claim_and_sign_out(&c, &t, &code, person.as_deref()),
        Some((t, _)) => {
            let _ = c.sign_out(&t.access_token);
            Err("That took a while, so you were signed out. Sign in again.".into())
        }
        None => Err("Sign in again.".into()),
    }
}

/// S15b: drop a held sign-in ("Back").
#[tauri::command(async)]
pub fn account_pair_cancel() {
    if let Some((t, _)) = take_held()
        && let Ok(h) = http()
    {
        let p = blockit_cloud::project();
        let _ = Client { http: &h, project: &p }.sign_out(&t.access_token);
    }
}

fn http() -> Result<WinHttp, String> {
    WinHttp::new().map_err(|e| format!("Couldn't start a connection: {e}"))
}

/// Sign in with email + password and pair this PC to that account.
/// Returns the name the PC will show for them.
#[tauri::command(async)]
pub fn account_pair(email: String, password: String, code: String) -> Result<PairOutcome, String> {
    let password = Zeroizing::new(password);
    let h = http()?;
    let p = blockit_cloud::project();
    let c = Client { http: &h, project: &p };
    let t = c
        .sign_in_password(email.trim(), &password)
        .map_err(|e| words(&e))?;
    pair_or_ask(&c, t, &code)
}

/// Make a new parent account. Supabase emails a confirmation link (it opens
/// the website); then they sign in here.
#[tauri::command(async)]
pub fn account_sign_up(email: String, password: String) -> Result<(), String> {
    let password = Zeroizing::new(password);
    if password.chars().count() < 10 {
        return Err("Use at least 10 characters.".into());
    }
    let h = http()?;
    let p = blockit_cloud::project();
    let c = Client { http: &h, project: &p };
    c.sign_up_password(email.trim(), &password, &format!("{}/app/", site_url()))
        .map_err(|e| words(&e))
}

fn random_bytes<const N: usize>() -> Result<Zeroizing<[u8; N]>, String> {
    use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
    let mut b = Zeroizing::new([0u8; N]);
    // SAFETY: writes exactly the slice we pass.
    unsafe { BCryptGenRandom(None, &mut b[..], BCRYPT_USE_SYSTEM_PREFERRED_RNG) }
        .ok()
        .map_err(|e| e.to_string())?;
    Ok(b)
}

fn sha256(data: &[u8]) -> Result<[u8; 32], String> {
    use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};
    let mut out = [0u8; 32];
    // SAFETY: pseudo-handle algorithm, no secret, output sized for SHA-256.
    unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut out) }
        .ok()
        .map_err(|e| e.to_string())?;
    Ok(out)
}

/// Base64url without padding (RFC 7636).
pub fn b64url(data: &[u8]) -> String {
    blockit_cloud::keys::b64_encode(data)
        .trim_end_matches('=')
        .replace('+', "-")
        .replace('/', "_")
}

fn open_browser(url: &str) -> Result<(), String> {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::HSTRING;
    // Only our own Supabase sign-in page is ever opened here.
    if !url.starts_with(blockit_cloud::PROJECT_URL) {
        return Err("unexpected address".into());
    }
    let (verb, file) = (HSTRING::from("open"), HSTRING::from(url));
    // SAFETY: valid strings that outlive the call.
    let r = unsafe { ShellExecuteW(None, &verb, &file, None, None, SW_SHOWNORMAL) };
    if (r.0 as isize) <= 32 {
        return Err("Couldn't open the web browser.".into());
    }
    Ok(())
}

/// Value of `key` in a query string (percent-decoded).
pub fn query_value(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == key).then(|| percent_decode(v))
    })
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len()
                && b[i + 1].is_ascii_hexdigit()
                && b[i + 2].is_ascii_hexdigit() =>
            {
                let hex = |c: u8| (c as char).to_digit(16).unwrap_or(0) as u8;
                out.push(hex(b[i + 1]) << 4 | hex(b[i + 2]));
                i += 2;
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

const DONE_PAGE: &str = "<!doctype html><meta charset=utf-8><title>block it.</title>\
<body style=\"font-family:'LT Superior','Segoe UI',system-ui,sans-serif;color:#0b0b0b;\
display:grid;place-items:center;min-height:90vh;margin:0\"><div style=\"text-align:center\">\
<h1 style=\"font-weight:900;letter-spacing:-.03em\">You're signed in<span style=\"color:#e10600\">.</span></h1>\
<p style=\"opacity:.64\">Go back to block it. on your PC. You can close this tab.</p></div>";

const FAIL_PAGE: &str = "<!doctype html><meta charset=utf-8><title>block it.</title>\
<body style=\"font-family:'LT Superior','Segoe UI',system-ui,sans-serif;color:#0b0b0b;\
display:grid;place-items:center;min-height:90vh;margin:0\"><div style=\"text-align:center\">\
<h1 style=\"font-weight:900;letter-spacing:-.03em\">That didn't work<span style=\"color:#e10600\">.</span></h1>\
<p style=\"opacity:.64\">Go back to block it. on your PC and try again.</p></div>";

/// Wait for the browser to come back to `/callback`; returns its query.
fn wait_for_callback(l: &TcpListener, deadline: Instant) -> Result<String, String> {
    l.set_nonblocking(true).map_err(|e| e.to_string())?;
    loop {
        if Instant::now() > deadline {
            return Err("The Google sign-in took too long. Try again.".into());
        }
        match l.accept() {
            Ok((mut s, _)) => {
                let _ = s.set_nonblocking(false);
                let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
                let mut buf = [0u8; 8192];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.strip_prefix("GET "))
                    .and_then(|l| l.split(' ').next())
                    .unwrap_or("");
                let Some(q) = path.strip_prefix("/callback?").or_else(|| path.strip_prefix("/callback")) else {
                    // A favicon or something else: not ours.
                    let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    continue;
                };
                let ok = query_value(q, "code").is_some();
                let page = if ok { DONE_PAGE } else { FAIL_PAGE };
                let _ = s.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{page}",
                        page.len()
                    )
                    .as_bytes(),
                );
                return Ok(q.to_string());
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(150));
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// "Continue with Google": sign in in the system browser, pair, sign out.
#[tauri::command(async)]
pub fn google_pair(code: String) -> Result<PairOutcome, String> {
    let l = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
    let port = l.local_addr().map_err(|e| e.to_string())?.port();
    let verifier = b64url(&random_bytes::<32>()?[..]);
    let challenge = b64url(&sha256(verifier.as_bytes())?);
    let redirect = format!("http://127.0.0.1:{port}/callback");
    let url = format!(
        "{}/auth/v1/authorize?provider=google&redirect_to={}&code_challenge={challenge}\
         &code_challenge_method=s256&prompt=select_account",
        blockit_cloud::PROJECT_URL,
        blockit_cloud::http::qs(&redirect)
    );
    open_browser(&url)?;
    let q = wait_for_callback(&l, Instant::now() + GOOGLE_TIMEOUT)?;
    drop(l);
    let Some(auth_code) = query_value(&q, "code") else {
        let why = query_value(&q, "error_description").unwrap_or_else(|| "no code came back".into());
        return Err(format!("Google sign-in didn't finish ({why})."));
    };
    let h = http()?;
    let p = blockit_cloud::project();
    let c = Client { http: &h, project: &p };
    let t = c.exchange_pkce(&auth_code, &verifier).map_err(|e| words(&e))?;
    pair_or_ask(&c, t, &code)
}

/// This PC's name (the default name partners see).
#[tauri::command]
pub fn computer_name() -> String {
    std::env::var("COMPUTERNAME")
        .ok()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| "Windows PC".into())
        .chars()
        .take(64)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_parsing() {
        assert_eq!(query_value("code=ab%2Fc&x=1", "code").as_deref(), Some("ab/c"));
        assert_eq!(query_value("error_description=Bad+thing%21", "error_description").as_deref(), Some("Bad thing!"));
        assert_eq!(query_value("a=1", "code"), None);
        assert_eq!(query_value("code=%zz", "code").as_deref(), Some("%zz"));
        assert_eq!(query_value("code=%4", "code").as_deref(), Some("%4"));
    }

    #[test]
    fn pkce_shapes() {
        assert_eq!(b64url(&[0xfb, 0xff]), "-_8");
        // S256 of a verifier, cross-checked with Node's crypto (base64url).
        let v = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFzXjcQ";
        assert_eq!(b64url(&sha256(v.as_bytes()).unwrap()), "WdSxrfaBsfCgyt0Y4IONDhagRHGXytIJILaomSc9CKE");
        assert!(site_url().starts_with("https://"));
    }
}
