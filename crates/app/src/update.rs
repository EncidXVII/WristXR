// Copyright (C) 2026 EncidXVII
// SPDX-License-Identifier: GPL-3.0-or-later

//! Update check for GitHub builds: latest release vs this version. The tray offers it: installed with one click when
//! the release is signed and this copy can replace itself (see `updater`), a link to the release page otherwise.
//! Network only to GitHub, generic User-Agent, no identifiers.
use serde::Deserialize;

/// `owner/name` of the release repository; empty disables the check.
#[cfg(any(windows, target_os = "linux"))]
pub const REPO: &str = "EncidXVII/WristXR";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub url: String,
    /// This platform's package, when the release has it with a signature.
    pub package: Option<String>,
}

#[derive(Deserialize)]
struct Latest {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
}

/// The release package for this platform, as the packaging scripts name it.
fn package_name(version: &str) -> Option<String> {
    let platform = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => "windows-x64.zip",
        ("linux", "x86_64") => "linux-x64.tar.gz",
        ("linux", "aarch64") => "linux-arm64.tar.gz",
        _ => return None,
    };
    Some(format!("WristXR-{version}-{platform}"))
}

fn parts(v: &str) -> Vec<u64> {
    v.trim_start_matches('v').split(['.', '-']).map_while(|p| p.parse().ok()).collect()
}

/// True when `candidate` is a newer version than `current` (numeric, `v` prefix allowed).
pub fn newer(candidate: &str, current: &str) -> bool {
    parts(candidate) > parts(current)
}

/// Parses the GitHub "latest release" response; `Some` only when it is newer than `current`.
pub fn parse(json: &str, current: &str) -> Option<Release> {
    let l: Latest = serde_json::from_str(json).ok()?;
    if !newer(&l.tag_name, current) {
        return None;
    }
    let version = l.tag_name.trim_start_matches('v').to_owned();
    // The version goes into a download address and a file name: digits and dots only, or no one-click update.
    let plain = version.chars().all(|c| c.is_ascii_digit() || c == '.');
    let has = |name: &str| l.assets.iter().any(|a| a.name == name);
    let package = package_name(&version).filter(|n| plain && has(n) && has(&format!("{n}.minisig")));
    Some(Release { version, url: l.html_url, package })
}

/// curl, quiet and without a window. It ships with Windows 10+ and with every Linux desktop; no HTTP client crate
/// needed.
#[cfg(any(windows, target_os = "linux"))]
pub fn curl() -> std::process::Command {
    let mut cmd = std::process::Command::new(if cfg!(windows) { "curl.exe" } else { "curl" });
    cmd.args(["-sfL", "-H", "User-Agent: WristXR-update-check"]);
    hide_console(&mut cmd);
    cmd
}

/// The app has no console, so without this a console program it runs would flash one.
#[cfg(any(windows, target_os = "linux"))]
pub fn hide_console(_cmd: &mut std::process::Command) {
    // CREATE_NO_WINDOW
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(_cmd, 0x0800_0000);
}

/// Checks once on a background thread; the receiver yields a release only when one is newer.
#[cfg(any(windows, target_os = "linux"))]
pub fn check_in_background() -> std::sync::mpsc::Receiver<Release> {
    let (tx, rx) = std::sync::mpsc::channel();
    if !REPO.is_empty() {
        std::thread::spawn(move || {
            let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
            let out = curl().args(["--max-time", "10", &url]).output();
            if let Some(r) =
                out.ok().and_then(|o| parse(&String::from_utf8_lossy(&o.stdout), env!("CARGO_PKG_VERSION")))
            {
                let _ = tx.send(r);
            }
        });
    }
    rx
}

/// Opens the release page in the default browser.
#[cfg(any(windows, target_os = "linux"))]
pub fn open(url: &str) {
    if url.starts_with("https://github.com/") {
        browse(url);
    }
}

/// Opens one of the app's own links (Setup > About) in the default browser.
#[cfg(any(windows, target_os = "linux"))]
pub fn browse(url: &str) {
    let _ = std::process::Command::new(if cfg!(windows) { "explorer.exe" } else { "xdg-open" }).arg(url).spawn();
}
