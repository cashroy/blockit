//! block it. for Chromebook: the PC's detection code in WebAssembly.
//!
//! The text scorer, word blur, domain list, change gate, crop planner,
//! model input prep and cascade thresholds are the **same source files** the
//! Windows/macOS agent uses (included by path, unchanged), so a page scores
//! the same in the extension as on the PC. Command checks (signatures,
//! replay, expiry), the password hash and the quote pack come from
//! `blockit-cloud` / `blockit-core` as they are. Only the ONNX models run in
//! JavaScript (ONNX Runtime Web); this module prepares their inputs and
//! judges their outputs.
//!
//! The JS side talks through a tiny C ABI: `bi_alloc` a buffer, write a JSON
//! request into it, `bi_call(ptr, len)` → length of the JSON answer at
//! `bi_out_ptr()`. Frames go in as RGBA (`bi_frame`), tensors come out as
//! f32 at `bi_tensor_ptr()`.
#![allow(dead_code)]

#[path = "../../../../crates/blockit-detect/src/normalize.rs"]
pub mod normalize;
#[path = "../../../../crates/blockit-detect/src/text.rs"]
pub mod text;
#[path = "../../../../crates/blockit-detect/src/blur.rs"]
pub mod blur;
#[path = "../../../../crates/blockit-detect/src/domain.rs"]
pub mod domain;
#[path = "../../../../crates/blockit-capture/src/gate.rs"]
pub mod gate;

pub mod image {
    // Inside an inline module the paths are relative to `src/image/`.
    #[path = "../../../../../crates/blockit-detect/src/image/blocks.rs"]
    pub mod blocks;
    #[path = "../../../../../crates/blockit-detect/src/image/plan.rs"]
    pub mod plan;
    #[path = "../../../../../crates/blockit-detect/src/image/prep.rs"]
    pub mod prep;
    #[path = "../../../../../crates/blockit-detect/src/image/score.rs"]
    pub mod score;
}

pub use blockit_core::config::Strictness;

mod api;
pub use api::{call, call_json as api_call_json};

use std::cell::RefCell;

thread_local! {
    static OUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Allocate `len` bytes for the JS side to fill.
#[unsafe(no_mangle)]
pub extern "C" fn bi_alloc(len: usize) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(len.max(1));
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p
}

/// Free a buffer from [`bi_alloc`].
///
/// # Safety
/// `ptr`/`len` must come from one `bi_alloc(len)` call, freed once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bi_free(ptr: *mut u8, len: usize) {
    if !ptr.is_null() {
        drop(unsafe { Vec::from_raw_parts(ptr, 0, len.max(1)) });
    }
}

/// Run one JSON request; returns the answer's length (read it at [`bi_out_ptr`]).
///
/// # Safety
/// `ptr` must point at `len` initialised bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bi_call(ptr: *const u8, len: usize) -> usize {
    let req = unsafe { std::slice::from_raw_parts(ptr, len) };
    let out = call(req);
    OUT.with(|o| {
        let mut o = o.borrow_mut();
        *o = out.into_bytes();
        o.len()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn bi_out_ptr() -> *const u8 {
    OUT.with(|o| o.borrow().as_ptr())
}

/// Hand over an RGBA frame (`w * h * 4` bytes at `ptr`, from `bi_alloc`);
/// the module keeps it (converted to BGRA) for the image requests.
///
/// # Safety
/// `ptr` must come from `bi_alloc(w * h * 4)`; ownership moves here.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bi_frame(ptr: *mut u8, w: u32, h: u32) {
    let len = (w as usize) * (h as usize) * 4;
    let mut v = unsafe { Vec::from_raw_parts(ptr, len, len.max(1)) };
    api::rgba_to_bgra(&mut v);
    api::set_frame(v, w, h);
}

#[unsafe(no_mangle)]
pub extern "C" fn bi_tensor_ptr() -> *const f32 {
    api::tensor_ptr()
}

/// Model output in: reserve `n` floats, return where JS writes them.
#[unsafe(no_mangle)]
pub extern "C" fn bi_input_f32(n: usize) -> *mut f32 {
    api::input_f32(n)
}

// getrandom's "custom" backend (set in `.cargo/config.toml` for wasm32):
// randomness comes from the page's `crypto.getRandomValues` through the
// `env.bi_random` import. One symbol serves getrandom 0.3 and 0.4 (both
// declare it with the same signature).
#[cfg(target_arch = "wasm32")]
mod rand {
    #[link(wasm_import_module = "env")]
    unsafe extern "C" {
        fn bi_random(dest: *mut u8, len: usize);
    }

    /// # Safety
    /// `dest` must be valid for `len` bytes (getrandom guarantees it).
    #[unsafe(no_mangle)]
    unsafe extern "Rust" fn __getrandom_v03_custom(
        dest: *mut u8,
        len: usize,
    ) -> Result<(), getrandom::Error> {
        unsafe { bi_random(dest, len) };
        Ok(())
    }
}
