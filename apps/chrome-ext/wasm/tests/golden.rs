//! Golden answers: every request here, answered natively, is stored in
//! `tests/golden.json`; `apps/chrome-ext/test/golden.test.mjs` replays them
//! through the built `.wasm` and must get the same answers. So the
//! extension and the PC agree on text, URLs, the change gate, crop plans,
//! model inputs, the cascade and partner commands.
//!
//! Regenerate after a deliberate change: `BLESS=1 cargo test --release`.

use blockit_cloud::keys::{DeviceKey, command_message};
use blockit_ext_wasm::api_call_json as call;
use serde_json::{Value, json};
use uuid::Uuid;
use zeroize::Zeroizing;

const LISTS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../crates/blockit-detect/lists/");

fn list(name: &str) -> Vec<String> {
    std::fs::read_to_string(format!("{LISTS}{name}"))
        .unwrap()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_whitespace().next())
        .filter(|w| !w.starts_with('.'))
        .map(String::from)
        .collect()
}

const FILLER: &str = "the weather was mild and we walked to the market to buy bread \
    apples and coffee before the school run then read the news about the local \
    council budget and the new library opening next week";

fn text_cases() -> Vec<Value> {
    let blur = list("blur.txt");
    let (a, b) = (&blur[0], &blur[blur.len() / 2]);
    let mut out = Vec::new();
    let texts = [
        FILLER.to_string(),
        format!("{FILLER} {a}"),
        format!("{a} {b} {a} {b} {a} {b} {a}"),
        format!("{a} {b}"),
        format!("{FILLER} {FILLER} {b} {FILLER}"),
        "".to_string(),
    ];
    for t in &texts {
        for s in ["relaxed", "standard", "strict"] {
            out.push(json!({"op": "text", "text": t, "strictness": s}));
            out.push(json!({"op": "title", "title": t, "strictness": s}));
        }
    }
    let dom = list("domains.txt");
    let urls = [
        "https://example.com/news/today".to_string(),
        format!("https://www.{}/videos", dom[0]),
        format!("https://sub.{}/", dom[dom.len() - 1]),
        format!("https://www.google.com/search?q={a}+{b}"),
        format!("https://{a}{b}.example/watch"),
        "chrome://settings".to_string(),
        "about:blank".to_string(),
    ];
    for u in &urls {
        for s in ["relaxed", "standard", "strict"] {
            out.push(json!({"op": "url", "url": u, "strictness": s}));
        }
        out.push(json!({"op": "url", "url": u, "allowed": true}));
    }
    out
}

fn image_cases() -> Vec<Value> {
    let mut out = Vec::new();
    for (seed, (w, h)) in [(1u32, (320u32, 200u32)), (2, (480, 270)), (3, (200, 360))] {
        out.push(json!({"op": "synth_frame", "w": w, "h": h, "seed": seed}));
        out.push(json!({"op": "gate"}));
        out.push(json!({"op": "plan", "regions": []}));
        out.push(json!({"op": "plan", "regions": [[0, 0, w / 2, h / 2], [10, 10, 40, 40]]}));
        for crop in [json!([0, 0, w, h]), json!([w / 4, h / 4, w / 2, h / 3])] {
            out.push(json!({"op": "fingerprint", "crop": crop}));
            out.push(json!({"op": "prep", "crop": crop, "kind": "classifier", "digest": true}));
            out.push(json!({"op": "prep", "crop": crop, "kind": "detector", "digest": true}));
        }
        // A second frame: the gate sees what moved.
        out.push(json!({"op": "synth_frame", "w": w, "h": h, "seed": seed + 10}));
        out.push(json!({"op": "gate"}));
        out.push(json!({"op": "gate", "reset": true}));
    }
    let probs = [
        [0.1, 0.0, 0.85, 0.02, 0.03],
        [0.0, 0.1, 0.3, 0.4, 0.2],
        [0.0, 0.2, 0.05, 0.7, 0.05],
        [0.0, 0.0, 0.01, 0.99, 0.0],
        [0.0, 0.05, 0.3, 0.05, 0.6],
    ];
    for p in probs {
        for s in ["relaxed", "standard", "strict"] {
            out.push(json!({"op": "judge", "probs": p, "strictness": s}));
            out.push(json!({"op": "judge", "probs": p, "strictness": s, "det": [0.9, 0.6, 0.3]}));
            out.push(json!({"op": "judge", "probs": p, "strictness": s, "det": [0.1, 0.1, 0.1], "check": 0.2}));
            out.push(json!({"op": "judge", "probs": p, "strictness": s, "check": 0.05}));
        }
    }
    for v in ["weak", "clean", "weak", "positive"] {
        out.push(json!({"op": "vote", "key": "tab1", "verdict": v}));
    }
    out.push(json!({"op": "vote", "key": "tab1", "reset": true}));
    out
}

const NOW: i64 = 1_800_000_000_000;

fn command_cases() -> Vec<Value> {
    let dev = Uuid::from_u128(1);
    let partner = Uuid::from_u128(9);
    let key = DeviceKey::from_seed(&Zeroizing::new([3u8; 32]));
    let keys = json!({ partner.to_string(): [key.public_b64()] });
    let signed = |seq: u64, kind: &str, payload: Value| {
        let nonce = Uuid::from_u128(1000 + seq as u128);
        let exp = NOW + 60_000;
        let msg = command_message(&dev.to_string(), &nonce.to_string(), kind, &payload, exp);
        json!({
            "id": Uuid::nil(), "seq": seq, "kind": kind, "payload": payload,
            "issued_by": partner, "expires_at_ms": exp,
            "signature": key.sign_b64(&msg), "nonce": nonce,
        })
    };
    let mut cmds = vec![
        signed(6, "resume", json!({})),
        signed(7, "pause", json!({"minutes": 30})),
        signed(8, "set_strictness", json!({"strictness": "strict"})),
        signed(9, "add_allow", json!({"domain": "example.com"})),
        signed(5, "resume", json!({})),
        signed(10, "pause", json!({"minutes": 9999})),
    ];
    let mut forged = signed(11, "resume", json!({}));
    forged["kind"] = json!("pause");
    forged["payload"] = json!({"minutes": 60});
    cmds.push(forged);
    let mut out: Vec<Value> = cmds
        .into_iter()
        .map(|c| {
            json!({"op": "command", "cmd": c, "device_id": dev, "last_seq": 5,
                   "now_ms": NOW, "keys": keys, "used": []})
        })
        .collect();
    out.push(json!({"op": "device_key", "seed": blockit_cloud::keys::b64_encode(&[7u8; 32])}));
    out.push(json!({"op": "verify_password", "password": "wrong", "hash": "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHQ$abc"}));
    out
}

#[test]
fn golden() {
    let mut reqs = text_cases();
    reqs.extend(image_cases());
    reqs.extend(command_cases());
    // A real hash, checked both ways (hashes are salted, so not stored as an answer).
    let h = call(&json!({"op": "hash_password", "password": "correct horse"}))["hash"].clone();
    assert!(h.as_str().unwrap().starts_with("$argon2id$"));
    let v = call(&json!({"op": "verify_password", "password": "correct horse", "hash": h}));
    assert_eq!(v["ok"], json!(true)); // the wasm round trip is in test/golden.test.mjs
    let cases: Vec<Value> = reqs
        .into_iter()
        .map(|r| {
            let a = call(&r);
            assert!(a.get("error").is_none(), "{r} -> {a}");
            json!({"req": r, "res": a})
        })
        .collect();
    let q = call(&json!({"op": "quotes"}));
    assert!(q["quotes"].as_array().unwrap().len() > 20);

    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden.json");
    let now = serde_json::to_string_pretty(&cases).unwrap() + "\n";
    if std::env::var_os("BLESS").is_some() {
        std::fs::write(path, now).unwrap();
        return;
    }
    let was = std::fs::read_to_string(path).expect("run with BLESS=1 once");
    assert!(was.replace("\r\n", "\n") == now, "golden answers changed: rerun with BLESS=1 if meant");
}
