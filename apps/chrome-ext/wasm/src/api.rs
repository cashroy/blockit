//! JSON requests from the extension → the shared detection code.
//!
//! Every answer is JSON. Errors come back as `{"error": "..."}` (never a
//! panic across the boundary for bad input). Nothing here logs: screen text
//! and URLs only pass through.

use crate::blur::{BlurList, TextDecision, decide};
use crate::domain::{DomainList, parse_url};
use crate::gate::{ChangeGate, Mapping};
use crate::image::blocks::{BlockConfig, find as find_blocks};
use crate::image::plan::{PlanConfig, plan_all};
use crate::image::prep::{Fit, Layout, sample};
use crate::image::score::{
    ClassScores, CropVerdict, DETECTOR_LABELS, Detection, Thresholds, Voter, apply_check,
    explicit_by_tier, explicit_tier, judge, parse_yolo,
};
use crate::text::{TermList, TextVerdict};
use crate::Strictness;
use blockit_cloud::command::{Action, Decision, PartnerKeys, PendingCommand, decide as decide_cmd};
use blockit_core::config::UsedNonce;
use blockit_core::platform::{ImageView, PixelFormat, Rect};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::HashMap;

/// Model input sides (same as `blockit-detect::image::model`).
pub const CLASSIFIER_SIZE: u32 = 224;
pub const DETECTOR_SIZE: u32 = 320;
/// `image::model::DETECTOR_MIN_SCORE` and its NMS IoU.
pub const DETECTOR_MIN_SCORE: f32 = 0.2;
pub const DETECTOR_NMS: f32 = 0.45;
/// Most distinct words the page side looks for (as the PC's UIA stage).
pub const MAX_BLUR_WORDS: usize = 16;

struct Lists {
    terms: TermList,
    blur: BlurList,
    domains: DomainList,
}

#[derive(Default)]
struct Frame {
    data: Vec<u8>,
    w: u32,
    h: u32,
}

#[derive(Default)]
struct State {
    lists: Option<Lists>,
    frame: Frame,
    gate: Option<ChangeGate>,
    tensor: Vec<f32>,
    input: Vec<f32>,
    voters: HashMap<String, Voter>,
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State::default());
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    ST.with(|s| f(&mut s.borrow_mut()))
}

fn lists(st: &mut State) -> &Lists {
    st.lists.get_or_insert_with(|| Lists {
        terms: TermList::builtin(),
        blur: BlurList::builtin(),
        domains: DomainList::builtin(),
    })
}

pub fn rgba_to_bgra(v: &mut [u8]) {
    for p in v.chunks_exact_mut(4) {
        p.swap(0, 2);
    }
}

pub fn set_frame(data: Vec<u8>, w: u32, h: u32) {
    with(|st| st.frame = Frame { data, w, h });
}

pub fn tensor_ptr() -> *const f32 {
    with(|st| st.tensor.as_ptr())
}

pub fn input_f32(n: usize) -> *mut f32 {
    with(|st| {
        st.input.clear();
        st.input.resize(n, 0.0);
        st.input.as_mut_ptr()
    })
}

fn view(f: &Frame) -> Option<ImageView<'_>> {
    (f.w > 0 && f.h > 0 && f.data.len() >= (f.w * f.h * 4) as usize).then_some(ImageView {
        width: f.w,
        height: f.h,
        stride: f.w * 4,
        format: PixelFormat::Bgra8,
        data: &f.data,
    })
}

fn strictness(v: &Value) -> Strictness {
    match v.get("strictness").and_then(Value::as_str) {
        Some("relaxed") => Strictness::Relaxed,
        Some("strict") => Strictness::Strict,
        _ => Strictness::Standard,
    }
}

fn rect(v: &Value) -> Option<Rect> {
    let a = v.as_array()?;
    let n = |i: usize| a.get(i).and_then(Value::as_f64);
    let (x, y, w, h) = (n(0)?, n(1)?, n(2)?, n(3)?);
    (w >= 1.0 && h >= 1.0).then(|| Rect {
        x: x.round() as i32,
        y: y.round() as i32,
        w: w.round() as u32,
        h: h.round() as u32,
    })
}

fn rects(v: Option<&Value>) -> Vec<Rect> {
    v.and_then(Value::as_array)
        .map(|a| a.iter().filter_map(rect).collect())
        .unwrap_or_default()
}

fn r2j(r: &Rect) -> Value {
    json!([r.x, r.y, r.w, r.h])
}

fn verdict_hit(v: TextVerdict, cat_explicit: &str) -> Value {
    match v {
        TextVerdict::Clean => Value::Null,
        TextVerdict::Explicit(s) => json!({"category": cat_explicit, "score": s}),
        TextVerdict::Suggestive(s) => json!({"category": "suggestive", "score": s}),
    }
}

fn verdict_name(v: CropVerdict) -> &'static str {
    match v {
        CropVerdict::Clean => "clean",
        CropVerdict::Weak => "weak",
        CropVerdict::Positive => "positive",
    }
}

/// One request in, one JSON answer out.
pub fn call(req: &[u8]) -> String {
    let v: Value = match serde_json::from_slice(req) {
        Ok(v) => v,
        Err(e) => return json!({"error": format!("bad request: {e}")}).to_string(),
    };
    let op = v.get("op").and_then(Value::as_str).unwrap_or("");
    let out = match op {
        "text" => text(&v),
        "url" => url(&v),
        "title" => title(&v),
        "gate" => gate(&v),
        "plan" => plan(&v),
        "prep" => prep(&v),
        "fingerprint" => fingerprint(&v),
        "detections" => detections(&v),
        "judge" => judge_op(&v),
        "vote" => vote(&v),
        "hash_password" => hash_password(&v),
        "verify_password" => verify_password(&v),
        "device_key" => device_key(&v),
        "command" => command(&v),
        "quotes" => quotes(),
        "version" => json!({"version": env!("CARGO_PKG_VERSION")}),
        "synth_frame" => synth_frame(&v),
        _ => json!({"error": "unknown op"}),
    };
    out.to_string()
}

// ---------------------------------------------------------------- text

/// Page text (stage C, S16b): clean, word boxes, or block.
fn text(v: &Value) -> Value {
    let t = v.get("text").and_then(Value::as_str).unwrap_or("");
    let s = strictness(v);
    let max = v
        .get("max_words")
        .and_then(Value::as_u64)
        .map_or(MAX_BLUR_WORDS, |n| n as usize);
    with(|st| {
        let l = lists(st);
        let score = l.terms.score(t);
        match decide(&l.terms, &l.blur, t, s) {
            TextDecision::Clean => json!({"decision": "clean", "tokens": score.tokens}),
            TextDecision::Blur => json!({
                "decision": "blur",
                "tokens": score.tokens,
                "words": l.blur.words_in(t, max),
            }),
            TextDecision::Block(tv) => json!({
                "decision": "block",
                "tokens": score.tokens,
                "hit": verdict_hit(tv, "explicit_text"),
            }),
        }
    })
}

/// Stage B (`ContextChecker::check_url`): a blocklisted domain blocks at
/// every strictness (and can't be allowlisted); else host words + path/query
/// (search terms) are scored. `allowed` = the host is on the allowlist.
fn url(v: &Value) -> Value {
    let raw = v.get("url").and_then(Value::as_str).unwrap_or("");
    let s = strictness(v);
    let allowed = v.get("allowed").and_then(Value::as_bool).unwrap_or(false);
    let Some(u) = parse_url(raw) else {
        return json!({"hit": null, "host": null});
    };
    with(|st| {
        let l = lists(st);
        if l.domains.is_blocked(&u.host) {
            return json!({"hit": {"category": "adult_domain", "score": f32::MAX}, "host": u.host, "listed": true});
        }
        if allowed {
            return json!({"hit": null, "host": u.host});
        }
        let text = format!("{} {}", u.host, u.rest);
        let mut hit = verdict_hit(l.terms.score(&text).verdict(s), "explicit_text");
        if !hit.is_null() && l.terms.score(&u.host).verdict(s) != TextVerdict::Clean {
            hit["category"] = json!("adult_domain");
        }
        json!({"hit": hit, "host": u.host})
    })
}

/// Stage A for a tab: its title.
fn title(v: &Value) -> Value {
    let t = v.get("title").and_then(Value::as_str).unwrap_or("");
    let s = strictness(v);
    with(|st| {
        let l = lists(st);
        json!({"hit": verdict_hit(l.terms.score(t).verdict(s), "explicit_text")})
    })
}

// ---------------------------------------------------------------- pixels

/// Golden tests: a made-up frame (grey page, a few flat/noisy "photos"),
/// the same natively and in WASM. `seed` moves the photos.
fn synth_frame(v: &Value) -> Value {
    let w = v.get("w").and_then(Value::as_u64).unwrap_or(320) as u32;
    let h = v.get("h").and_then(Value::as_u64).unwrap_or(200) as u32;
    let seed = v.get("seed").and_then(Value::as_u64).unwrap_or(1) as u32;
    let mut d = vec![0u8; (w * h * 4) as usize];
    let mut x32 = seed.wrapping_mul(2_654_435_761).max(1);
    let mut rnd = || {
        x32 ^= x32 << 13;
        x32 ^= x32 >> 17;
        x32 ^= x32 << 5;
        x32
    };
    for p in d.chunks_exact_mut(4) {
        p.copy_from_slice(&[238, 238, 238, 255]);
    }
    let boxes = 2 + seed % 3;
    for b in 0..boxes {
        let bw = w / 4 + (rnd() % (w / 4)).min(w / 2);
        let bh = h / 4 + (rnd() % (h / 4)).min(h / 2);
        let bx = rnd() % (w - bw).max(1);
        let by = rnd() % (h - bh).max(1);
        let base = [(60 + 50 * b) as u8, (120 + 30 * b) as u8, (200 - 40 * b) as u8];
        for y in by..by + bh {
            for x in bx..bx + bw {
                let n = (rnd() % 40) as u8;
                let i = ((y * w + x) * 4) as usize;
                d[i] = base[0].saturating_add(n);
                d[i + 1] = base[1].saturating_add(n / 2);
                d[i + 2] = base[2].saturating_sub(n);
            }
        }
    }
    set_frame(d, w, h);
    json!({"ok": true, "w": w, "h": h})
}

/// Change gate on the current frame: changed image regions (frame px).
fn gate(v: &Value) -> Value {
    if v.get("reset").and_then(Value::as_bool) == Some(true) {
        with(|st| {
            if let Some(g) = st.gate.as_mut() {
                g.reset();
            }
        });
        return json!({"ok": true});
    }
    with(|st| {
        let State { frame, gate, .. } = st;
        let Some(img) = view(frame) else {
            return json!({"error": "no frame"});
        };
        let g = gate.get_or_insert_with(ChangeGate::default);
        let o = g.check_image(img, None, Mapping::IDENTITY);
        let image: Vec<Value> = o.image_regions().map(|r| r2j(&r.thumb)).collect();
        json!({
            "changed": o.is_changed(),
            "fraction": o.changed_fraction(),
            "image_regions": image,
        })
    })
}

/// Crops to classify (`Pipeline::scan`: blocks inside big regions, then
/// `plan_all`). `regions` empty = a full scan of the frame.
fn plan(v: &Value) -> Value {
    let regions = rects(v.get("regions"));
    let pc = PlanConfig::default();
    let bc = BlockConfig::default();
    with(|st| {
        let Some(img) = view(&st.frame) else {
            return json!({"error": "no frame"});
        };
        let whole = [Rect {
            x: 0,
            y: 0,
            w: img.width,
            h: img.height,
        }];
        let areas = if regions.is_empty() { &whole[..] } else { &regions[..] };
        let m = pc.split_min_side;
        let mut blocks: Vec<Rect> = areas
            .iter()
            .filter(|r| r.w >= m && r.h >= m)
            .flat_map(|r| find_blocks(&img, *r, &bc))
            .collect();
        blocks.sort_by_key(|r| std::cmp::Reverse(r.area()));
        let p = plan_all(img.width, img.height, &regions, &blocks, &pc);
        json!({
            "now": p.now.iter().map(r2j).collect::<Vec<_>>(),
            "later": p.later.iter().map(r2j).collect::<Vec<_>>(),
            "max_crops": pc.max_crops,
        })
    })
}

/// Model input for one crop into the tensor buffer. `kind`: `classifier`
/// (and the checker: same input) or `detector`.
fn prep(v: &Value) -> Value {
    let Some(crop) = v.get("crop").and_then(rect) else {
        return json!({"error": "crop"});
    };
    let det = v.get("kind").and_then(Value::as_str) == Some("detector");
    let (size, fit, layout) = if det {
        (DETECTOR_SIZE, Fit::Letterbox, Layout::Nchw)
    } else {
        (CLASSIFIER_SIZE, Fit::Stretch, Layout::Nhwc)
    };
    with(|st| {
        let State { frame, tensor, .. } = st;
        let Some(img) = view(frame) else {
            return json!({"error": "no frame"});
        };
        tensor.clear();
        tensor.resize((3 * size * size) as usize, 0.0);
        match sample(&img, crop, size, fit, layout, tensor) {
            Some(p) => json!({
                "ok": true,
                "digest": v.get("digest").and_then(Value::as_bool).unwrap_or(false).then(|| digest(tensor)),
                "len": tensor.len(),
                "size": size,
                "placement": [p.crop.x, p.crop.y, p.crop.w, p.crop.h, p.sx, p.sy],
            }),
            None => json!({"ok": false}),
        }
    })
}

/// Golden tests: a checksum of a tensor (sum, weighted sum, a few values).
fn digest(t: &[f32]) -> Value {
    let sum: f64 = t.iter().map(|&x| x as f64).sum();
    let wsum: f64 = t.iter().enumerate().map(|(i, &x)| x as f64 * ((i % 97) as f64)).sum();
    let pick: Vec<f32> = (0..8).map(|i| t[i * t.len() / 8]).collect();
    json!({"sum": (sum * 1e4).round() / 1e4, "wsum": (wsum * 1e3).round() / 1e3, "pick": pick})
}

/// `model.rs` fingerprint: 8×8 RGB, 4 bits per channel (clean-crop cache key).
fn fingerprint(v: &Value) -> Value {
    let Some(crop) = v.get("crop").and_then(rect) else {
        return json!({"error": "crop"});
    };
    with(|st| {
        let Some(img) = view(&st.frame) else {
            return json!({"error": "no frame"});
        };
        let mut buf = [0f32; 192];
        if sample(&img, crop, 8, Fit::Stretch, Layout::Nhwc, &mut buf).is_none() {
            return json!({"key": null});
        }
        let key: String = buf
            .iter()
            .map(|v| char::from_digit(((v * 15.0 + 0.5) as u32).min(15), 16).unwrap_or('0'))
            .collect();
        json!({"key": key})
    })
}

/// Detector output (written with `bi_input_f32`) → explicit score per tier
/// and the explicit boxes of `tier` in frame px.
fn detections(v: &Value) -> Value {
    let tier = v.get("tier").and_then(Value::as_u64).unwrap_or(1) as usize;
    let pl: Vec<f64> = v
        .get("placement")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_f64).collect())
        .unwrap_or_default();
    with(|st| {
        let dets: Vec<Detection> =
            parse_yolo(&st.input, DETECTOR_LABELS.len(), DETECTOR_MIN_SCORE, DETECTOR_NMS);
        let by_tier = explicit_by_tier(&dets);
        let boxes: Vec<Value> = if pl.len() == 6 {
            let place = crate::image::prep::Placement {
                crop: Rect {
                    x: pl[0] as i32,
                    y: pl[1] as i32,
                    w: pl[2] as u32,
                    h: pl[3] as u32,
                },
                sx: pl[4] as f32,
                sy: pl[5] as f32,
            };
            dets.iter()
                .filter(|d| explicit_tier(d.class).is_some_and(|k| k <= tier))
                .map(|d| r2j(&place.to_source(d.bbox)))
                .collect()
        } else {
            Vec::new()
        };
        json!({"by_tier": by_tier, "boxes": boxes})
    })
}

/// The cascade for one crop with the screen thresholds
/// (`Thresholds::for_screen`): `probs` (classifier, 5), optional `det`
/// (detector explicit score per tier, 3) and `check` (checker explicit).
fn judge_op(v: &Value) -> Value {
    let s = strictness(v);
    let t = Thresholds::for_screen(s);
    let probs: Vec<f32> = v
        .get("probs")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_f64).map(|x| x as f32).collect())
        .unwrap_or_default();
    let c = ClassScores::from_probs(&probs);
    let det = v
        .get("det")
        .and_then(Value::as_array)
        .and_then(|a| a.get(t.tier))
        .and_then(Value::as_f64)
        .map(|x| x as f32);
    let check = v.get("check").and_then(Value::as_f64).map(|x| x as f32);
    let mut verdict = judge(&c, det, &t);
    let needs_check = verdict != CropVerdict::Clean;
    verdict = apply_check(verdict, det, check, &t);
    json!({
        "score": t.score(&c),
        "explicit": c.explicit(),
        "needs_detector": t.needs_detector(&c),
        "needs_check": needs_check,
        // Clean-crop cache: only scores under the flag line are kept.
        "cacheable": t.score(&c) < t.flag,
        "tier": t.tier,
        "verdict": verdict_name(verdict),
    })
}

/// Temporal vote per page (`Voter::default`: 2 weak of the last 3 block).
fn vote(v: &Value) -> Value {
    let key = v.get("key").and_then(Value::as_str).unwrap_or("").to_string();
    let verdict = match v.get("verdict").and_then(Value::as_str) {
        Some("positive") => CropVerdict::Positive,
        Some("weak") => CropVerdict::Weak,
        _ => CropVerdict::Clean,
    };
    with(|st| {
        if v.get("reset").and_then(Value::as_bool) == Some(true) {
            st.voters.remove(&key);
            return json!({"block": false});
        }
        if st.voters.len() > 64 && !st.voters.contains_key(&key) {
            st.voters.clear();
        }
        let b = st.voters.entry(key).or_default().push(verdict);
        json!({"block": b})
    })
}

// ---------------------------------------------------------------- account

/// Argon2id, the same parameters as the PC (`blockit-core::crypto`).
fn hash_password(v: &Value) -> Value {
    let p = v.get("password").and_then(Value::as_str).unwrap_or("");
    match blockit_core::crypto::hash_password(p) {
        Ok(h) => json!({"hash": h}),
        Err(e) => json!({"error": e.to_string()}),
    }
}

fn verify_password(v: &Value) -> Value {
    let p = v.get("password").and_then(Value::as_str).unwrap_or("");
    let h = v.get("hash").and_then(Value::as_str).unwrap_or("");
    json!({"ok": blockit_core::crypto::verify_password(p, h).unwrap_or(false)})
}

/// Device key from a 32-byte seed (base64): its public half for
/// `register_device`.
fn device_key(v: &Value) -> Value {
    let seed = v
        .get("seed")
        .and_then(Value::as_str)
        .and_then(blockit_cloud::keys::b64_decode)
        .filter(|s| s.len() == 32);
    let Some(seed) = seed else {
        return json!({"error": "seed"});
    };
    let mut s = zeroize::Zeroizing::new([0u8; 32]);
    s.copy_from_slice(&seed);
    let k = blockit_cloud::keys::DeviceKey::from_seed(&s);
    json!({"public": k.public_b64(), "key_id": k.key_id()})
}

/// `blockit_cloud::command::decide`: seq, server-clock expiry, the issuing
/// partner's Ed25519 signature, replay, payload rules.
fn command(v: &Value) -> Value {
    let cmd: PendingCommand = match v.get("cmd").cloned().map(serde_json::from_value) {
        Some(Ok(c)) => c,
        _ => return json!({"decision": "reject", "reason": "bad command row"}),
    };
    let Some(device) = v
        .get("device_id")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<uuid::Uuid>().ok())
    else {
        return json!({"error": "device_id"});
    };
    let last_seq = v.get("last_seq").and_then(Value::as_u64).unwrap_or(0);
    let now = v.get("now_ms").and_then(Value::as_i64).unwrap_or(0);
    let keys: PartnerKeys = v
        .get("keys")
        .cloned()
        .and_then(|k| serde_json::from_value(k).ok())
        .unwrap_or_default();
    let used: Vec<UsedNonce> = v
        .get("used")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|u| {
                    Some(UsedNonce {
                        nonce: u.get("nonce")?.as_str()?.parse().ok()?,
                        expires_at_ms: u.get("expires_at_ms")?.as_i64()?,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    match decide_cmd(&cmd, device, last_seq, now, &keys, &used) {
        Decision::AckAgain => json!({"decision": "ack_again"}),
        Decision::Reject(r) => json!({"decision": "reject", "reason": r}),
        Decision::Apply(a) => json!({"decision": "apply", "action": action(a)}),
    }
}

fn action(a: Action) -> Value {
    match a {
        Action::Pause { minutes } => json!({"kind": "pause", "minutes": minutes}),
        Action::Resume => json!({"kind": "resume"}),
        Action::SetStrictness(s) => json!({"kind": "set_strictness", "strictness": s}),
        Action::AddAllow { app, domain } => json!({"kind": "add_allow", "app": app, "domain": domain}),
        Action::UninstallToken(t) => {
            json!({"kind": "uninstall_token", "hash": t.hash, "expires_at_ms": t.expires_at_ms})
        }
        Action::ResetPassword(t) => {
            json!({"kind": "reset_password", "hash": t.hash, "expires_at_ms": t.expires_at_ms})
        }
        Action::ApproveUnblock { request_id, minutes } => {
            json!({"kind": "approve_unblock", "request_id": request_id, "minutes": minutes})
        }
        Action::DenyUnblock { request_id } => json!({"kind": "deny_unblock", "request_id": request_id}),
        // No "This is wrong" button on the Chromebook card yet.
        Action::SetWrongPolicy(_) => json!({"kind": "set_wrong_policy"}),
        // Not on Chromebook yet: the extension refuses these.
        Action::ApproveUpdate { version } => json!({"kind": "approve_update", "version": version}),
        Action::SetAllowYoutube(allow) => json!({"kind": "set_allow_youtube", "allow": allow}),
    }
}

/// The built-in quote pack (`crates/blockit-core/data/quotes.txt`).
fn quotes() -> Value {
    let q: Vec<Value> = blockit_core::quotes::builtin()
        .iter()
        .map(|b| json!([b.text, b.author]))
        .collect();
    json!({"quotes": q})
}

/// For the golden tests: the same answers natively.
pub fn call_json(req: &Value) -> Value {
    serde_json::from_str(&call(req.to_string().as_bytes())).unwrap_or(Value::Null)
}
