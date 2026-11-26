//! Game mode and stream mode rules (OS-independent; `win/game.rs` gathers
//! the facts).
//!
//! **Game mode** needs positive evidence that the app in front is a game:
//! not every fullscreen app is one, and a fullscreen browser or video
//! player must keep full scanning (else fullscreen video is a loophole).
//! Evidence: Game Bar's known games (GameConfigStore), a store's library
//! folder (Steam/Epic/Xbox/GOG/...), or the user's own list. In game mode
//! the scan thread releases screen capture (duplication can stop a
//! fullscreen game from using independent flip) and only takes a single
//! frame every [`game_check_every`]; title/process checks keep running.
//!
//! **Stream mode**: while a streaming/recording app runs, the block card is
//! visible to capture (owner decision, S7), so viewers see the card and
//! not what it covers.

use blockit_core::config::{Strictness, Toggle};
use blockit_core::event::Source;
use blockit_detect::context::is_browser;
use std::time::Duration;

/// Library folders of game stores (lowercase, `\` separators).
const GAME_DIRS: &[&str] = &[
    r"\steamapps\common\",
    r"\epic games\",
    r"\xboxgames\",
    r"\gog galaxy\games\",
    r"\gog games\",
    r"\riot games\",
    r"\ea games\",
    r"\ubisoft game launcher\games\",
    r"\amazon games\library\",
    r"\itch\apps\",
];

/// Launchers and helpers that live in those folders but aren't games.
const NOT_GAMES_DIRS: &[&str] = &[
    r"\epic games\launcher\",
    r"\epic games\epic online services\",
    r"\riot games\riot client\",
    r"\steamapps\common\steamworks shared\",
    r"\steamapps\common\steam controller configs\",
];

/// Video/photo/media apps: never games, whatever the evidence says.
const MEDIA_APPS: &[&str] = &[
    "vlc.exe",
    "mpc-hc.exe",
    "mpc-hc64.exe",
    "mpc-be.exe",
    "mpc-be64.exe",
    "mpv.exe",
    "potplayer.exe",
    "potplayermini.exe",
    "potplayermini64.exe",
    "wmplayer.exe",
    "microsoft.media.player.exe",
    "video.ui.exe",
    "kodi.exe",
    "plex.exe",
    "plexmediaplayer.exe",
    "stremio.exe",
    "netflix.exe",
    "photos.exe",
    "microsoft.photos.exe",
    "irfanview.exe",
    "i_view64.exe",
    "xnview.exe",
    "nomacs.exe",
    "imageglass.exe",
    "steamwebhelper.exe",
    "discord.exe",
];

/// Streaming / recording apps (lowercase exe names). Always-running helpers
/// (NVIDIA's overlay, Discord) are left out: they'd keep the card visible
/// all the time.
const CAPTURE_APPS: &[&str] = &[
    "obs64.exe",
    "obs32.exe",
    "obs.exe",
    "streamlabs obs.exe",
    "streamlabs desktop.exe",
    "xsplit.core.exe",
    "xsplitbroadcaster.exe",
    "prismlivestudio.exe",
    "twitch studio.exe",
    "meld studio.exe",
    "bcastdvr.exe", // Game Bar: only runs while recording/broadcasting
    "bandicam.exe",
    "action.exe",
];

pub fn is_media_app(exe: &str) -> bool {
    MEDIA_APPS.iter().any(|m| m.eq_ignore_ascii_case(exe))
}

pub fn is_capture_app(exe: &str) -> bool {
    CAPTURE_APPS.iter().any(|m| m.eq_ignore_ascii_case(exe))
}

/// Lowercase with `\` separators, for path matching.
pub fn norm_path(p: &str) -> String {
    p.to_lowercase().replace('/', "\\")
}

/// Is the executable at `path` a game (positive evidence only)?
/// `known` = Game Bar's known game paths, normalised with [`norm_path`].
pub fn is_game(path: &str, known: &[String], user: &[String]) -> bool {
    let exe = path.rsplit(['\\', '/']).next().unwrap_or(path);
    if exe.is_empty() || is_browser(exe) || is_media_app(exe) {
        return false;
    }
    if user.iter().any(|u| u.eq_ignore_ascii_case(exe)) {
        return true;
    }
    let p = norm_path(path);
    if known.contains(&p) {
        return true;
    }
    GAME_DIRS.iter().any(|d| p.contains(d)) && !NOT_GAMES_DIRS.iter().any(|d| p.contains(d))
}

/// Should game mode be on for the app in front?
pub fn game_mode(toggle: Toggle, fullscreen: bool, exe: &str, recognised: bool) -> bool {
    if !fullscreen || is_browser(exe) || is_media_app(exe) {
        return false;
    }
    match toggle {
        Toggle::Off => false,
        Toggle::Auto => recognised,
        Toggle::On => true,
    }
}

/// How often game mode takes one frame of the game (adult games exist).
pub fn game_check_every(s: Strictness) -> Duration {
    Duration::from_secs(match s {
        Strictness::Relaxed => 20,
        Strictness::Standard => 10,
        Strictness::Strict => 4,
    })
}

/// Should the card be visible to screen capture?
pub fn card_in_capture(toggle: Toggle, capture_app_running: bool) -> bool {
    match toggle {
        Toggle::Off => false,
        Toggle::Auto => capture_app_running,
        Toggle::On => true,
    }
}

/// Battery mode on?
pub fn battery_mode(toggle: Toggle, on_battery: bool) -> bool {
    match toggle {
        Toggle::Off => false,
        Toggle::Auto => on_battery,
        Toggle::On => true,
    }
}

/// Minimise a game that was blocked while in game mode? Only when the block
/// came from its title, process or page (sure signals). Screen-only blocks
/// (classifier, detector, OCR) never minimise a game (owner decision
/// 2026-11-25, S8): a false positive must not throw someone out of a match
/// while pixel recall/precision on games is unmeasured. The card still
/// covers it where it can be drawn.
pub fn minimise_blocked_game(source: Source) -> bool {
    !matches!(source, Source::Classifier | Source::Detector | Source::Ocr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_only_blocks_never_minimise_a_game() {
        assert!(!minimise_blocked_game(Source::Classifier));
        assert!(!minimise_blocked_game(Source::Detector));
        assert!(!minimise_blocked_game(Source::Ocr));
        assert!(minimise_blocked_game(Source::WindowTitle));
        assert!(minimise_blocked_game(Source::Process));
        assert!(minimise_blocked_game(Source::BrowserUrl));
    }

    #[test]
    fn games_need_positive_evidence() {
        let known = vec![norm_path(r"D:\Games\FallGuys\FallGuys_client_game.exe")];
        let none: &[String] = &[];
        assert!(is_game(
            r"C:\Program Files (x86)\Steam\steamapps\common\Muck\Muck.exe",
            none,
            none
        ));
        assert!(is_game(
            r"D:\SteamLibrary\steamapps\common\Schedule I\Schedule I.exe",
            none,
            none
        ));
        assert!(is_game(r"C:\XboxGames\Halo\Content\halo.exe", none, none));
        assert!(is_game(
            r"d:\games\fallguys\FALLGUYS_CLIENT_GAME.exe",
            &known,
            none
        ));
        assert!(is_game(
            r"C:\Odd\place\elden.exe",
            none,
            &["ELDEN.exe".into()]
        ));
        // Launchers, browsers, players: no.
        assert!(!is_game(
            r"C:\Program Files (x86)\Epic Games\Launcher\Portal\Binaries\Win64\EpicGamesLauncher.exe",
            none,
            none
        ));
        assert!(!is_game(
            r"C:\Program Files\VideoLAN\VLC\vlc.exe",
            none,
            &["vlc.exe".into()]
        ));
        let chrome = r"C:\Program Files\Google\Chrome\Application\chrome.exe";
        assert!(!is_game(chrome, &[norm_path(chrome)], none));
        assert!(!is_game(r"C:\Windows\notepad.exe", none, none));
    }

    #[test]
    fn game_mode_rules() {
        assert!(game_mode(Toggle::Auto, true, "muck.exe", true));
        assert!(
            !game_mode(Toggle::Auto, false, "muck.exe", true),
            "windowed"
        );
        assert!(!game_mode(Toggle::Auto, true, "unknown.exe", false));
        assert!(game_mode(Toggle::On, true, "unknown.exe", false));
        assert!(!game_mode(Toggle::On, true, "chrome.exe", false));
        assert!(!game_mode(Toggle::On, true, "vlc.exe", true));
        assert!(!game_mode(Toggle::Off, true, "muck.exe", true));
        assert!(game_check_every(Strictness::Strict) < game_check_every(Strictness::Standard));
    }

    #[test]
    fn stream_and_battery_toggles() {
        assert!(is_capture_app("OBS64.exe"));
        assert!(!is_capture_app("discord.exe"));
        assert!(card_in_capture(Toggle::Auto, true));
        assert!(!card_in_capture(Toggle::Auto, false));
        assert!(card_in_capture(Toggle::On, false));
        assert!(!card_in_capture(Toggle::Off, true));
        assert!(battery_mode(Toggle::Auto, true));
        assert!(!battery_mode(Toggle::Off, true));
    }
}
