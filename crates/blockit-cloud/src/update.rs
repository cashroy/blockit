//! S21 update notices: is a newer block it. release out, and (Windows) a
//! verified download of its installer.
//!
//! The check is one plain GET to GitHub's `releases/latest` for
//! `cashroy/blockit` with the app's user agent: nothing about the person or
//! the device is sent. Used by the app (Home banner, once per start) and the
//! tray (at most once a day, see `blockit-tray`).
//!
//! The download only accepts the release's own `blockit-X.Y.Z-x64.msi`
//! asset, linked from `https://github.com/cashroy/blockit/releases/download/`,
//! redirected only to GitHub's own hosts, of the size GitHub states, and
//! with the SHA-256 GitHub's API publishes for it (the `digest` field). The
//! installer still runs through the uninstall gate ("Allow an update" +
//! password), so a download alone changes nothing.
//!
//! Platforms: Windows uses the `.msi`. The Mac (`.pkg`) and Chromebook
//! (unpacked zip, tag `vX.Y.Z-chromebook`) have their own release tags; the
//! Mac agent gets its hook later ([`Platform::Mac`] returns no asset yet).

use crate::http::{Http, Method, Request};

/// The newest full (not pre-) release.
pub const LATEST_URL: &str = "https://api.github.com/repos/cashroy/blockit/releases/latest";
/// Release pages: the only pages the app opens.
pub const RELEASES_PAGE: &str = "https://github.com/cashroy/blockit/releases/";
/// Release assets: the only place an installer is fetched from.
pub const DOWNLOAD_PREFIX: &str = "https://github.com/cashroy/blockit/releases/download/";
/// Largest installer we accept (0.1.9 is 32 MB).
pub const MAX_INSTALLER: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    /// Hook for the Mac agent (branch `mac-fixes`): no installer asset yet.
    Mac,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
    pub sha256: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// `X.Y.Z` (no leading `v`).
    pub version: String,
    /// The release page (`https://github.com/cashroy/blockit/releases/tag/…`).
    pub page: String,
    /// The installer for this platform, when the release has a valid one.
    pub installer: Option<Asset>,
}

/// `X.Y.Z` → numbers; anything else (`models-1`, `0.2.0-mac-test`) is `None`.
pub fn parse_version(v: &str) -> Option<(u32, u32, u32)> {
    let v = v.trim().trim_start_matches('v');
    let mut it = v.split('.').map(|p| {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            None
        } else {
            p.parse::<u32>().ok()
        }
    });
    let r = (it.next()??, it.next()??, it.next()??);
    it.next().is_none().then_some(r)
}

/// `candidate` is a strictly newer `X.Y.Z` than `current`.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    matches!((parse_version(candidate), parse_version(current)), (Some(a), Some(b)) if a > b)
}

fn hex32(s: &str) -> Option<[u8; 32]> {
    let s = s.strip_prefix("sha256:")?;
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// The release in a `releases/latest` answer, when it is newer than
/// `current` and is one of ours. Its installer is kept only if every check
/// on the asset passes (otherwise the app falls back to the release page).
pub fn parse_latest(body: &[u8], current: &str, platform: Platform) -> Option<Release> {
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    if v["draft"].as_bool() == Some(true) || v["prerelease"].as_bool() == Some(true) {
        return None;
    }
    let tag = v["tag_name"].as_str()?;
    let page = v["html_url"].as_str()?;
    let version = tag.trim_start_matches('v');
    if !page.starts_with(RELEASES_PAGE) || page.contains(['"', ' ', '\\']) {
        return None;
    }
    if !is_newer(version, current) {
        return None;
    }
    let installer = match platform {
        Platform::Windows => {
            let name = format!("blockit-{version}-x64.msi");
            let want_url = format!("{DOWNLOAD_PREFIX}{tag}/{name}");
            v["assets"].as_array().and_then(|assets| {
                assets.iter().find_map(|a| {
                    if a["name"].as_str()? != name
                        || a["browser_download_url"].as_str()? != want_url
                    {
                        return None;
                    }
                    let size = a["size"].as_u64()?;
                    if size == 0 || size > MAX_INSTALLER {
                        return None;
                    }
                    Some(Asset {
                        name: name.clone(),
                        url: want_url.clone(),
                        size,
                        sha256: hex32(a["digest"].as_str()?)?,
                    })
                })
            })
        }
        Platform::Mac => None,
    };
    Some(Release {
        version: version.into(),
        page: page.into(),
        installer,
    })
}

/// One GET. `Ok(None)`: GitHub answered and nothing newer (or the answer
/// was unexpected); `Err`: no answer (offline, rate limited), try later.
pub fn check(
    http: &dyn Http,
    current: &str,
    platform: Platform,
) -> Result<Option<Release>, String> {
    let r = http
        .send(&Request {
            method: Method::Get,
            url: LATEST_URL.into(),
            headers: vec![("Accept".into(), "application/vnd.github+json".into())],
            body: None,
        })
        .map_err(|e| format!("{e:?}"))?;
    if r.status != 200 {
        return Err(format!("HTTP {}", r.status));
    }
    Ok(parse_latest(&r.body, current, platform))
}

/// GitHub's own hosts: an asset link redirects from github.com to its
/// download host (`release-assets.githubusercontent.com` today).
pub fn trusted_download_host(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit_once(':').map_or(host, |(h, _)| h);
    host == "github.com" || host.ends_with(".githubusercontent.com")
}

#[cfg(windows)]
pub use win::{download, verify_file};

#[cfg(windows)]
mod win {
    use super::{Asset, Release, trusted_download_host};
    use crate::winhttp::WinHttp;
    use std::io::{Read, Write};
    use std::path::{Path, PathBuf};
    use windows::Win32::Security::Cryptography::{
        BCRYPT_HASH_HANDLE, BCRYPT_SHA256_ALG_HANDLE, BCryptCreateHash, BCryptDestroyHash,
        BCryptFinishHash, BCryptHashData,
    };

    /// Incremental SHA-256 (Windows CNG, no extra crates).
    struct Sha256(BCRYPT_HASH_HANDLE);

    impl Sha256 {
        fn new() -> Result<Self, String> {
            let mut h = BCRYPT_HASH_HANDLE::default();
            // SAFETY: the pseudo-handle algorithm; CNG allocates the object.
            unsafe { BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut h, None, None, 0) }
                .ok()
                .map_err(|e| format!("hash: {e}"))?;
            Ok(Self(h))
        }

        fn update(&mut self, data: &[u8]) {
            // SAFETY: a live hash handle and a readable slice.
            let _ = unsafe { BCryptHashData(self.0, data, 0) };
        }

        fn finish(self) -> [u8; 32] {
            let mut out = [0u8; 32];
            // SAFETY: a live hash handle; 32 bytes for SHA-256.
            let _ = unsafe { BCryptFinishHash(self.0, &mut out, 0) };
            out
        }
    }

    impl Drop for Sha256 {
        fn drop(&mut self) {
            // SAFETY: destroyed once.
            let _ = unsafe { BCryptDestroyHash(self.0) };
        }
    }

    /// The file is exactly the asset (size + SHA-256). Run again right
    /// before the installer starts.
    pub fn verify_file(path: &Path, asset: &Asset) -> bool {
        let Ok(mut f) = std::fs::File::open(path) else {
            return false;
        };
        let Ok(mut h) = Sha256::new() else {
            return false;
        };
        let mut buf = vec![0u8; 256 * 1024];
        let mut total = 0u64;
        loop {
            match f.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    total += n as u64;
                    if total > asset.size {
                        return false;
                    }
                    h.update(&buf[..n]);
                }
                Err(_) => return false,
            }
        }
        total == asset.size && h.finish() == asset.sha256
    }

    /// Downloads the release's installer into `dir` and checks it. Returns
    /// its path. `progress(done, total)` is called as bytes arrive.
    pub fn download(
        rel: &Release,
        dir: &Path,
        progress: &dyn Fn(u64, u64),
    ) -> Result<PathBuf, String> {
        let asset = rel
            .installer
            .as_ref()
            .ok_or("This release has no installer we can check.")?;
        std::fs::create_dir_all(dir).map_err(|e| format!("Couldn't make a folder: {e}"))?;
        let path = dir.join(&asset.name);
        if verify_file(&path, asset) {
            progress(asset.size, asset.size);
            return Ok(path);
        }
        let part = dir.join(format!("{}.part", asset.name));
        let http = WinHttp::with_timeout(30_000).map_err(|e| e.to_string())?;
        let mut file =
            std::fs::File::create(&part).map_err(|e| format!("Couldn't save the file: {e}"))?;
        let mut hash = Sha256::new()?;
        let mut done = 0u64;
        let got = http.download(&asset.url, asset.size, &mut |chunk: &[u8]| {
            hash.update(chunk);
            done += chunk.len() as u64;
            progress(done, asset.size);
            file.write_all(chunk).map_err(|e| e.to_string())
        });
        drop(file);
        let fail = |msg: String| {
            let _ = std::fs::remove_file(&part);
            Err(msg)
        };
        let final_url = match got {
            Ok((200, url)) => url,
            Ok((status, _)) => return fail(format!("GitHub answered {status}. Try again later.")),
            Err(e) => return fail(format!("The download stopped ({e}). Try again.")),
        };
        if !trusted_download_host(&final_url) {
            return fail("The download didn't come from GitHub, so it was deleted.".into());
        }
        if done != asset.size || hash.finish() != asset.sha256 {
            return fail("The download didn't match the release, so it was deleted.".into());
        }
        std::fs::rename(&part, &path).map_err(|e| format!("Couldn't save the file: {e}"))?;
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "8e6743ffb7a081c017c5d93d4d96140c3884f2cc83a2ea3f058e9340c1582ca6";

    fn rel(tag: &str, assets: &str) -> Vec<u8> {
        format!(
            r#"{{"tag_name":"{tag}","html_url":"{RELEASES_PAGE}tag/{tag}","draft":false,"prerelease":false,"assets":[{assets}]}}"#
        )
        .into_bytes()
    }

    fn msi(tag: &str, v: &str, size: u64, digest: &str) -> String {
        format!(
            r#"{{"name":"blockit-{v}-x64.msi","browser_download_url":"{DOWNLOAD_PREFIX}{tag}/blockit-{v}-x64.msi","size":{size},"digest":"{digest}"}}"#
        )
    }

    #[test]
    fn versions() {
        assert_eq!(parse_version("v0.1.10"), Some((0, 1, 10)));
        assert_eq!(parse_version("1.0.0"), Some((1, 0, 0)));
        assert_eq!(parse_version("0.2.0-mac-test"), None);
        assert_eq!(parse_version("models-1"), None);
        assert_eq!(parse_version("1.0"), None);
        assert_eq!(parse_version("1.0.0.1"), None);
        assert_eq!(parse_version("1.+2.0"), None);
        assert!(is_newer("0.1.10", "0.1.9"));
        assert!(is_newer("1.0.0", "0.9.99"));
        assert!(!is_newer("0.1.9", "0.1.9"));
        assert!(!is_newer("0.1.8", "0.1.9"));
        assert!(!is_newer("junk", "0.1.9"));
        assert!(!is_newer("0.2.0", "junk"));
    }

    #[test]
    fn only_newer_releases() {
        let p = Platform::Windows;
        assert_eq!(
            parse_latest(&rel("v0.1.8", ""), "0.1.7", p)
                .unwrap()
                .version,
            "0.1.8"
        );
        assert_eq!(
            parse_latest(&rel("0.2.0", ""), "0.1.7", p).unwrap().version,
            "0.2.0"
        );
        assert!(parse_latest(&rel("v0.1.7", ""), "0.1.7", p).is_none());
        assert!(parse_latest(&rel("v0.1.6", ""), "0.1.7", p).is_none());
        assert!(parse_latest(&rel("v0.1.10", ""), "0.1.9", p).is_some());
        assert!(parse_latest(&rel("models-1", ""), "0.1.7", p).is_none());
        assert!(parse_latest(b"not json", "0.1.7", p).is_none());
        let pre = br#"{"tag_name":"v9.0.0","html_url":"https://github.com/cashroy/blockit/releases/tag/v9.0.0","prerelease":true}"#;
        assert!(parse_latest(pre, "0.1.7", p).is_none());
    }

    #[test]
    fn foreign_links_ignored() {
        let b = br#"{"tag_name":"v9.0.0","html_url":"https://evil.example/x"}"#;
        assert!(parse_latest(b, "0.1.7", Platform::Windows).is_none());
    }

    #[test]
    fn installer_checks() {
        let p = Platform::Windows;
        let good = msi("v0.2.0", "0.2.0", 1000, &format!("sha256:{SHA}"));
        let r = parse_latest(&rel("v0.2.0", &good), "0.1.9", p).unwrap();
        let a = r.installer.unwrap();
        assert_eq!(a.size, 1000);
        assert_eq!(a.sha256[0], 0x8e);
        assert_eq!(a.sha256[31], 0xa6);
        // Mac: the hook only.
        assert!(
            parse_latest(&rel("v0.2.0", &good), "0.1.9", Platform::Mac)
                .unwrap()
                .installer
                .is_none()
        );
        // No digest, wrong digest, too big, empty, wrong name or host.
        for bad in [
            msi("v0.2.0", "0.2.0", 1000, ""),
            msi("v0.2.0", "0.2.0", 1000, "sha256:abc"),
            msi("v0.2.0", "0.2.0", 1000, &format!("md5:{SHA}")),
            msi(
                "v0.2.0",
                "0.2.0",
                MAX_INSTALLER + 1,
                &format!("sha256:{SHA}"),
            ),
            msi("v0.2.0", "0.2.0", 0, &format!("sha256:{SHA}")),
            msi("v0.2.0", "0.1.9", 1000, &format!("sha256:{SHA}")),
            good.replace("github.com/cashroy", "github.com/evil"),
        ] {
            let r = parse_latest(&rel("v0.2.0", &bad), "0.1.9", p).unwrap();
            assert!(r.installer.is_none(), "{bad}");
        }
    }

    #[test]
    fn download_hosts() {
        assert!(trusted_download_host(
            "https://github.com/cashroy/blockit/releases/download/v1/x.msi"
        ));
        assert!(trusted_download_host(
            "https://release-assets.githubusercontent.com/github-production-release-asset/1?x=y"
        ));
        assert!(trusted_download_host(
            "https://objects.githubusercontent.com:443/a"
        ));
        assert!(!trusted_download_host("http://github.com/x"));
        assert!(!trusted_download_host("https://github.com.evil.example/x"));
        assert!(!trusted_download_host(
            "https://evilgithubusercontent.com/x"
        ));
        assert!(!trusted_download_host(
            "https://evil.example/?h=.githubusercontent.com"
        ));
    }
}
