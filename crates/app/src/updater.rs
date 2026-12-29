// Copyright (C) 2026 EncidXVII
// SPDX-License-Identifier: GPL-3.0-or-later

//! The one-click update, for copies unpacked from a GitHub release (AUR, Nix and Steam update their own).
//!
//! 1. The package and its signature are downloaded; nothing touches the disk before the signature checks out against
//!    `packaging/update-key.pub`. The signed comment is the package's file name, so a package signed for another
//!    version or platform is refused too.
//! 2. The new program is asked its version, which shows that it runs here at all. Then it takes the old one's place;
//!    the old one stays beside it as `WristXR.old.exe` (`wristxr.old`).
//! 3. The old program starts the new one and watches (`--watch-update`). Once the overlay has run for a while, the
//!    new one deletes `.update/pending`, and the next start tidies up. If it crashes, fails or hangs before that, the
//!    old program and the settings come back.
//!
//! Every later version must keep `--version`, `--trial` and deleting `.update/pending`, or the version before it
//! takes it for broken and undoes the update.
use crate::plat::STEAMVR_SERVER;
use crate::update::{REPO, Release, curl, hide_console};
use minisign_verify::{PublicKey, Signature};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};
use wxr_core::state::State;

/// The public half of the key updates are signed with (RELEASING.md). Empty: no one-click updates, only the link.
const KEY: &str = include_str!("../../../packaging/update-key.pub");

/// Started to watch over a new version.
pub const WATCH: &str = "--watch-update";
/// A new version that has not proven itself yet.
const TRIAL: &str = "--trial";
/// The old version, back after a failed update.
const ROLLED_BACK: &str = "--rolled-back";
/// Exit code of a trial that never began, because another WristXR runs: says nothing about the new version.
pub const BUSY: u8 = 75;

/// An overlay that ran this long works.
pub const PROVEN_AFTER: Duration = Duration::from_secs(20);
/// A trial that is neither proven nor over by now hangs. Long, since on Wayland the first screen waits for the user to
/// answer the sharing prompt.
const TRIAL_LIMIT: Duration = Duration::from_secs(180);
/// How long a started WristXR waits for the one before it to end (which takes 3 seconds at most).
const INSTANCE_WAIT: Duration = Duration::from_secs(15);
const CONNECT_WAIT: Duration = Duration::from_secs(10);
const PROBE_LIMIT: Duration = Duration::from_secs(20);
/// A file just run or written can be held for a moment, by the system or a virus scanner.
const FILE_WAIT: Duration = Duration::from_secs(5);

const PACKAGE_MAX: u64 = 200 << 20;
const SIGNATURE_MAX: u64 = 64 << 10;

const PROGRAM: &str = if cfg!(windows) { "WristXR.exe" } else { "wristxr" };
const OLD_PROGRAM: &str = if cfg!(windows) { "WristXR.old.exe" } else { "wristxr.old" };
/// What the package has beside the program.
const EXTRAS: &[&str] =
    &["README.md", "LICENSE", "NOTICE", "THIRD_PARTY_NOTICES.md", "uninstall.sh", "Uninstall WristXR.cmd"];

type Result<T> = std::result::Result<T, String>;

fn arg(name: &str) -> bool {
    std::env::args().any(|a| a == name)
}

pub fn on_trial() -> bool {
    arg(TRIAL)
}

pub fn rolled_back() -> bool {
    arg(ROLLED_BACK)
}

/// The single instance. Around an update the one before may still be on its way out: that is waited for.
pub fn claim_instance() -> Option<wxr_sys::Instance> {
    let since = Instant::now();
    loop {
        let instance = wxr_sys::single_instance();
        if instance.is_some() || !(on_trial() || rolled_back()) || since.elapsed() >= INSTANCE_WAIT {
            return instance;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Connects to SteamVR. Around an update the version before may have crashed a moment ago, and until SteamVR has cleared
/// it away its overlays still hold our names: tried again for a while.
pub fn connect<T>(connect: impl Fn() -> Result<T>) -> Result<T> {
    let since = Instant::now();
    loop {
        match connect() {
            Err(e) if (on_trial() || rolled_back()) && since.elapsed() < CONNECT_WAIT => {
                tracing::warn!(%e, "not connected yet; trying again");
                std::thread::sleep(Duration::from_millis(250));
            }
            result => return result,
        }
    }
}

/// A folder WristXR was unpacked to.
#[derive(Clone, Debug)]
pub struct Install {
    folder: PathBuf,
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Kept,
    RolledBack,
    /// The trial was cut short by something else; the next start holds it again.
    Open,
}

impl Install {
    /// The copy this process runs from; `None` under any other name (a build from source, a renamed program). Ask
    /// before an update: afterwards the running program goes by its old name.
    pub fn here() -> Option<Self> {
        Self::of(&std::env::current_exe().ok()?, PROGRAM)
    }

    fn of(exe: &Path, name: &str) -> Option<Self> {
        let ours = exe.file_name()?.to_str()?.eq_ignore_ascii_case(name);
        ours.then_some(Self { folder: exe.parent()?.to_path_buf() })
    }

    fn program(&self) -> PathBuf {
        self.folder.join(PROGRAM)
    }

    fn old_program(&self) -> PathBuf {
        self.folder.join(OLD_PROGRAM)
    }

    /// The updater's own files: `pending` and `failed` hold a version, `void` marks a trial that was cut short.
    fn own(&self, name: &str) -> PathBuf {
        self.folder.join(".update").join(name)
    }

    fn pending(&self) -> Option<String> {
        fs::read_to_string(self.own("pending")).ok()
    }

    /// The version that was undone.
    pub fn failed(&self) -> Option<String> {
        fs::read_to_string(self.own("failed")).ok()
    }

    /// The new version works.
    pub fn confirm(&self) {
        for name in ["pending", "void", "failed"] {
            let _ = fs::remove_file(self.own(name));
        }
    }

    /// Whether this release can be installed with one click: signed, for a copy that is ours to replace, and not the
    /// version that already failed here.
    pub fn offers(&self, release: &Release) -> bool {
        !KEY.trim().is_empty()
            && release.package.is_some()
            && self.failed().as_ref() != Some(&release.version)
            && !self.managed()
            && self.writable()
    }

    /// Installed by something that updates it itself: Steam, Nix (flake.nix leaves these files), or the system's
    /// package manager.
    fn managed(&self) -> bool {
        self.folder.components().any(|c| c.as_os_str().eq_ignore_ascii_case("steamapps"))
            || self.folder.join(".nix-package").exists()
            || (cfg!(target_os = "linux") && ["/usr", "/nix", "/opt"].iter().any(|p| self.folder.starts_with(p)))
    }

    fn writable(&self) -> bool {
        let test = self.own("test");
        fs::create_dir_all(self.own(""))
            .and_then(|()| fs::write(&test, ""))
            .and_then(|()| fs::remove_file(&test))
            .is_ok()
    }

    /// Downloads, checks and puts in place; the running program is untouched until the last step. After `Ok`,
    /// `start_trial` and quit.
    pub fn install_in_background(&self, release: &Release) -> Receiver<Result<()>> {
        let (tx, rx) = channel();
        let (install, release) = (self.clone(), release.clone());
        std::thread::spawn(move || {
            let _ = tx.send(install.install(&release));
        });
        rx
    }

    fn install(&self, release: &Release) -> Result<()> {
        let name = release.package.as_deref().ok_or("no signed package")?;
        let url = format!("https://github.com/{REPO}/releases/download/v{}/{name}", release.version);
        let signature = String::from_utf8(download(&format!("{url}.minisig"), SIGNATURE_MAX)?).map_err(text)?;
        let package = download(&url, PACKAGE_MAX)?;
        verify(&package, &signature, KEY, name)?;
        let new = self.unpack(&package, name)?;
        probe(&new.join(PROGRAM), &release.version)?;
        self.swap(&new, &release.version)
    }

    /// Unpacks a package (verified!) and gives the folder its files are in.
    fn unpack(&self, package: &[u8], name: &str) -> Result<PathBuf> {
        let new = self.own("new");
        let _ = fs::remove_dir_all(&new);
        fs::create_dir_all(&new).map_err(text)?;
        let file = self.own(name);
        fs::write(&file, package).map_err(text)?;
        // Windows: System32's bsdtar reads zips; a GNU tar earlier on PATH would not.
        let mut tar = match std::env::var_os("SystemRoot") {
            Some(root) if cfg!(windows) => Command::new(Path::new(&root).join("System32").join("tar.exe")),
            _ => Command::new("tar"),
        };
        hide_console(&mut tar);
        tar.arg("-xf").arg(&file).arg("-C").arg(&new);
        // The Linux package has one folder with everything in it.
        if cfg!(not(windows)) {
            tar.args(["--strip-components=1", "--no-same-owner"]);
        }
        let out = tar.output().map_err(text);
        let _ = fs::remove_file(&file);
        let out = out?;
        if !out.status.success() {
            return Err(format!("unpacking failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        if !fs::symlink_metadata(new.join(PROGRAM)).is_ok_and(|m| m.is_file()) {
            return Err(format!("no {PROGRAM} in the package"));
        }
        Ok(new)
    }

    /// Puts the new program in the old one's place and keeps the old one beside it.
    fn swap(&self, new: &Path, version: &str) -> Result<()> {
        let (program, old, fresh) = (self.program(), self.old_program(), new.join(PROGRAM));
        // On the disk before it replaces anything.
        fs::File::options().write(true).open(&fresh).and_then(|f| f.sync_all()).map_err(text)?;
        if old.exists() {
            patiently(|| fs::remove_file(&old))?;
        }
        let _ = fs::remove_file(self.own("void"));
        fs::write(self.own("pending"), version).map_err(text)?;
        // A running program can be renamed on Windows but not replaced; on Linux it can be replaced, so there the
        // program is never missing, not even for a moment.
        let swapped = if cfg!(windows) {
            patiently(|| fs::rename(&program, &old)).and_then(|()| {
                patiently(|| fs::rename(&fresh, &program)).inspect_err(|_| {
                    let _ = patiently(|| fs::rename(&old, &program));
                })
            })
        } else {
            fs::copy(&program, &old).and_then(|_| fs::rename(&fresh, &program)).map_err(text)
        };
        if swapped.is_err() {
            let _ = fs::remove_file(self.own("pending"));
            return swapped;
        }
        for name in EXTRAS {
            if new.join(name).is_file() {
                let _ = fs::copy(new.join(name), self.folder.join(name));
            }
        }
        Ok(())
    }

    /// Hands over to the new version, under the old one's watch. The settings are kept as they are now, for the way
    /// back. Quit right after: the new version waits for that.
    pub fn start_trial(&self, state: &Path) -> Result<()> {
        fs::copy(state, self.own("state.json")).map_err(text)?;
        self.start_watch()
    }

    fn start_watch(&self) -> Result<()> {
        Command::new(self.old_program()).arg(WATCH).stdin(Stdio::null()).spawn().map(drop).map_err(text)
    }

    /// Runs the new version until it is proven or has failed, and undoes the update in that case. `start` starts the
    /// program with an argument; `steamvr_gone` tells whether SteamVR ended since.
    fn watch(
        &self,
        state: &Path,
        limit: Duration,
        start: impl Fn(&Path, &str) -> Command,
        steamvr_gone: impl Fn() -> bool,
    ) -> Result<Verdict> {
        let Some(version) = self.pending() else { return Ok(Verdict::Kept) };
        let since = Instant::now();
        if let Ok(mut trial) = start(&self.program(), TRIAL).spawn() {
            loop {
                let ended = trial.try_wait().map_err(text)?;
                if self.pending().is_none() {
                    return Ok(Verdict::Kept);
                }
                match ended {
                    // Quit in its first seconds: it ran.
                    Some(s) if s.success() => {
                        self.confirm();
                        return Ok(Verdict::Kept);
                    }
                    Some(s) if s.code() == Some(i32::from(BUSY)) => return Ok(Verdict::Open),
                    // SteamVR ended and took it along: once, that says nothing about the new version.
                    Some(_) if steamvr_gone() && !self.own("void").exists() => {
                        fs::write(self.own("void"), "").map_err(text)?;
                        return Ok(Verdict::Open);
                    }
                    Some(_) => break,
                    None if since.elapsed() >= limit => {
                        let _ = trial.kill();
                        let _ = trial.wait();
                        break;
                    }
                    None => std::thread::sleep(Duration::from_millis(100)),
                }
            }
        }
        self.roll_back(state, &version)?;
        start(&self.program(), ROLLED_BACK).spawn().map_err(text)?;
        Ok(Verdict::RolledBack)
    }

    fn roll_back(&self, state: &Path, version: &str) -> Result<()> {
        // First of all: while this has not worked, `pending` stays and the next start tries again.
        patiently(|| fs::rename(self.old_program(), self.program()))?;
        let _ = fs::write(self.own("failed"), version);
        let _ = fs::remove_file(self.own("pending"));
        // The new version may have saved settings this one cannot read.
        let _ = fs::copy(self.own("state.json"), state);
        // For a bug report: the log is written anew at the next start.
        let _ = fs::copy(state.with_file_name("wristxr.log"), state.with_file_name("wristxr-failed-update.log"));
        Ok(())
    }

    /// What an earlier update left. True when this start belongs to a trial, which the old version now runs.
    fn resume(&self, version: &str) -> bool {
        if !self.own("").exists() {
            return false;
        }
        if self.pending().is_some_and(|v| v == version) && self.old_program().exists() {
            return self.start_watch().is_ok();
        }
        // No trial is open (or its files are gone): tidy up. `failed` stays, so that version is not offered again.
        let _ = fs::remove_file(self.own("pending"));
        let _ = fs::remove_file(self.own("void"));
        let _ = fs::remove_file(self.own("state.json"));
        let _ = fs::remove_file(self.old_program());
        let _ = fs::remove_dir_all(self.own("new"));
        false
    }
}

/// At every start: an open trial goes on under watch (true: this process ends), a finished one is tidied up.
pub fn resume_trial() -> bool {
    !on_trial() && Install::here().is_some_and(|i| i.resume(env!("CARGO_PKG_VERSION")))
}

/// `--watch-update`, run by the old version from its old name.
pub fn watch_update() -> ExitCode {
    let install = std::env::current_exe().ok().and_then(|exe| Install::of(&exe, OLD_PROGRAM));
    let (Some(install), Some(state)) = (install, State::default_path()) else { return ExitCode::FAILURE };
    let start = |program: &Path, arg: &str| {
        let mut c = Command::new(program);
        c.arg(arg).stdin(Stdio::null());
        c
    };
    let steamvr = wxr_sys::ProcessWatch::by_name(STEAMVR_SERVER);
    match install.watch(&state, TRIAL_LIMIT, start, || steamvr.as_ref().is_some_and(|s| !s.alive())) {
        Ok(_) => ExitCode::SUCCESS,
        Err(e) => {
            wxr_sys::error_dialog(
                "WristXR",
                &format!("The update did not work and could not be undone ({e}). Download WristXR again from GitHub."),
            );
            ExitCode::FAILURE
        }
    }
}

fn text(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn patiently(op: impl Fn() -> io::Result<()>) -> Result<()> {
    let since = Instant::now();
    loop {
        match op() {
            Ok(()) => return Ok(()),
            Err(e) if since.elapsed() >= FILE_WAIT => return Err(text(e)),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

fn download(url: &str, max: u64) -> Result<Vec<u8>> {
    let out = curl()
        .args(["-S", "--proto", "=https", "--proto-redir", "=https", "--max-redirs", "5", "--connect-timeout", "15"])
        // Any size on any connection, as long as something comes.
        .args(["--speed-limit", "1000", "--speed-time", "30", "--max-filesize", &max.to_string(), url])
        .output()
        .map_err(text)?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(format!("download failed: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// The package is signed with our key, as the file `name`.
fn verify(package: &[u8], signature: &str, key: &str, name: &str) -> Result<()> {
    let key = PublicKey::decode(key).map_err(|e| format!("update key: {e}"))?;
    let signature = Signature::decode(signature).map_err(|e| format!("signature: {e}"))?;
    key.verify(package, &signature, false).map_err(|e| format!("signature: {e}"))?;
    if signature.trusted_comment() == name {
        Ok(())
    } else {
        Err(format!("signed as {:?}, not {name}", signature.trusted_comment()))
    }
}

/// The new program runs here (its libraries are there, nothing blocks it) and is the version it should be.
fn probe(program: &Path, version: &str) -> Result<()> {
    let mut child = Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(text)?;
    let since = Instant::now();
    while child.try_wait().map_err(text)?.is_none() {
        if since.elapsed() >= PROBE_LIMIT {
            let _ = child.kill();
            let _ = child.wait();
            return Err("the new version does not answer".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let out = child.wait_with_output().map_err(text)?;
    let says = String::from_utf8_lossy(&out.stdout);
    if out.status.success() && says.trim() == version {
        Ok(())
    } else {
        Err(format!("the new version does not run ({}, says {:?})", out.status, says.trim()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_KEY: &str = include_str!("../fixtures/update/test.pub");
    const TEST_SIGNATURE: &str = include_str!("../fixtures/update/test.minisig");
    const TEST_NAME: &str = "WristXR-9.9.9-test-x64.zip";

    #[test]
    fn only_what_our_key_signed_under_that_name_is_taken() {
        let ok = b"not a real package";
        assert_eq!(verify(ok, TEST_SIGNATURE, TEST_KEY, TEST_NAME), Ok(()));
        assert!(verify(b"not a real packagE", TEST_SIGNATURE, TEST_KEY, TEST_NAME).is_err(), "changed package");
        assert!(verify(ok, TEST_SIGNATURE, TEST_KEY, "WristXR-9.9.10-test-x64.zip").is_err(), "older one, renamed");
        let renamed = TEST_SIGNATURE.replace("9.9.9", "9.9.10");
        assert!(verify(ok, &renamed, TEST_KEY, "WristXR-9.9.10-test-x64.zip").is_err(), "changed signed name");
        // Minisign's own example key.
        let other = "untrusted comment: x\nRWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";
        assert!(verify(ok, TEST_SIGNATURE, other, TEST_NAME).is_err(), "another key");
        assert!(verify(ok, "", TEST_KEY, TEST_NAME).is_err() && verify(ok, TEST_SIGNATURE, "", TEST_NAME).is_err());
    }

    #[test]
    fn the_key_in_the_repository_is_empty_or_a_key() {
        assert!(KEY.trim().is_empty() || PublicKey::decode(KEY).is_ok());
    }

    /// A folder with an old and a new "program": copies of this test program, told by the environment what to do.
    struct Fixture {
        install: Install,
        state: PathBuf,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let folder = std::env::temp_dir().join(format!("wxr-updater-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&folder);
            let install = Install { folder: folder.join("app") };
            let new = install.own("new");
            fs::create_dir_all(&new).expect("folders");
            let this = std::env::current_exe().expect("exe");
            fs::copy(&this, install.program()).expect("old program");
            fs::copy(&this, new.join(PROGRAM)).expect("new program");
            // Told apart by a byte at the end, which both systems ignore.
            let mut f = fs::File::options().append(true).open(new.join(PROGRAM)).expect("new program");
            io::Write::write_all(&mut f, b"N").expect("mark");
            fs::write(new.join("README.md"), "new readme").expect("readme");
            let state = folder.join("state.json");
            fs::write(&state, "old settings").expect("state");
            Self { install, state }
        }

        fn swapped(name: &str) -> Self {
            let f = Self::new(name);
            f.install.swap(&f.install.own("new"), "9.9.9").expect("swap");
            fs::copy(&f.state, f.install.own("state.json")).expect("backup");
            fs::write(&f.state, "new settings").expect("state");
            f
        }

        fn is_new(&self) -> bool {
            fs::read(self.install.program()).expect("program").ends_with(b"N")
        }

        fn watch(&self, does: &str, steamvr_gone: bool) -> Verdict {
            let start =
                |program: &Path, arg: &str| stub(program, if arg == TRIAL { does } else { "quit" }, &self.install);
            self.install.watch(&self.state, Duration::from_secs(3), start, || steamvr_gone).expect("watch")
        }

        fn assert_undone(&self) {
            assert!(!self.is_new(), "the old program is back");
            assert_eq!(fs::read_to_string(&self.state).expect("state"), "old settings");
            assert_eq!((self.install.failed().as_deref(), self.install.pending()), (Some("9.9.9"), None));
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = patiently(|| fs::remove_dir_all(self.state.parent().expect("folder")));
        }
    }

    fn stub(program: &Path, does: &str, install: &Install) -> Command {
        let mut c = Command::new(program);
        c.args(["updater::tests::stub_program", "--exact", "--ignored"]);
        c.env("WXR_STUB", does).env("WXR_STUB_PENDING", install.own("pending")).stdout(Stdio::null());
        c
    }

    #[test]
    #[ignore = "the program the other tests start"]
    fn stub_program() {
        match std::env::var("WXR_STUB").as_deref() {
            Ok("prove") => {
                fs::remove_file(std::env::var_os("WXR_STUB_PENDING").expect("path")).expect("confirm");
                std::thread::sleep(Duration::from_millis(500));
            }
            Ok("crash") => std::process::abort(),
            Ok("fail") => std::process::exit(1),
            Ok("busy") => std::process::exit(i32::from(BUSY)),
            Ok("hang") => std::thread::sleep(Duration::from_secs(30)),
            _ => {}
        }
    }

    #[test]
    fn a_running_program_is_replaced_and_kept() {
        let f = Fixture::new("swap");
        let mut running = stub(&f.install.program(), "hang", &f.install).spawn().expect("start");
        let swapped = f.install.swap(&f.install.own("new"), "9.9.9");
        let _ = running.kill();
        let _ = running.wait();
        assert_eq!(swapped, Ok(()));
        assert!(f.is_new() && f.install.old_program().exists());
        assert_eq!(f.install.pending().as_deref(), Some("9.9.9"));
        assert_eq!(fs::read_to_string(f.install.folder.join("README.md")).expect("readme"), "new readme");
    }

    #[test]
    fn a_swap_that_fails_leaves_the_old_program() {
        let f = Fixture::new("noswap");
        fs::remove_file(f.install.own("new").join(PROGRAM)).expect("remove");
        assert!(f.install.swap(&f.install.own("new"), "9.9.9").is_err());
        assert!(f.install.program().exists() && !f.is_new() && f.install.pending().is_none());
    }

    #[test]
    fn a_version_that_works_stays() {
        for does in ["prove", "quit"] {
            let f = Fixture::swapped(does);
            assert_eq!(f.watch(does, false), Verdict::Kept, "{does}");
            assert!(f.is_new() && f.install.pending().is_none() && f.install.failed().is_none(), "{does}");
            assert_eq!(fs::read_to_string(&f.state).expect("state"), "new settings");
            // The next start tidies up.
            assert!(!f.install.resume("9.9.9"));
            assert!(f.is_new() && !f.install.old_program().exists() && !f.install.own("new").exists());
        }
    }

    #[test]
    fn a_version_that_crashes_fails_or_hangs_is_undone() {
        for does in ["crash", "fail", "hang"] {
            let f = Fixture::swapped(does);
            assert_eq!(f.watch(does, false), Verdict::RolledBack, "{does}");
            f.assert_undone();
        }
    }

    #[test]
    fn a_version_that_cannot_even_start_is_undone() {
        let f = Fixture::swapped("broken");
        fs::write(f.install.program(), "not a program").expect("break");
        assert_eq!(f.watch("quit", false), Verdict::RolledBack);
        f.assert_undone();
    }

    #[test]
    fn a_trial_cut_short_is_held_again() {
        let f = Fixture::swapped("open");
        assert_eq!(f.watch("busy", false), Verdict::Open);
        assert_eq!(f.watch("fail", true), Verdict::Open, "SteamVR ended first");
        assert!(f.is_new() && f.install.pending().is_some());
        assert_eq!(f.watch("fail", true), Verdict::RolledBack, "but only once");
        f.assert_undone();
    }

    #[test]
    fn only_a_copy_of_our_own_is_offered_the_update() {
        let f = Fixture::new("offer");
        assert!(!f.install.managed() && f.install.writable());
        fs::write(f.install.folder.join(".nix-package"), "").expect("nix");
        assert!(f.install.managed());
        assert!(Install { folder: ["x", "SteamApps", "common", "WristXR"].iter().collect() }.managed());
        assert!(Install::of(Path::new("target/release/wxr-app"), PROGRAM).is_none(), "a build from source");
        assert!(Install::of(&Path::new("somewhere").join(PROGRAM), PROGRAM).is_some());
    }

    /// Before publishing (RELEASING.md): the signed package for this computer goes through all the steps a user's
    /// WristXR takes with it, in a folder of its own. `WXR_PACKAGE` is the package; its signature lies beside it.
    #[test]
    #[ignore = "needs a signed package"]
    fn signed_package() {
        let path = PathBuf::from(std::env::var_os("WXR_PACKAGE").expect("WXR_PACKAGE"));
        let key = std::env::var("WXR_KEY").map_or_else(|_| KEY.to_owned(), |k| fs::read_to_string(k).expect("key"));
        let name = path.file_name().and_then(|n| n.to_str()).expect("name");
        let version = name.split('-').nth(1).expect("version");
        let signature = fs::read_to_string(path.with_file_name(format!("{name}.minisig"))).expect("signature");
        let package = fs::read(&path).expect("package");
        let f = Fixture::new("package");
        verify(&package, &signature, &key, name).expect("signature");
        let new = f.install.unpack(&package, name).expect("unpack");
        probe(&new.join(PROGRAM), version).expect("probe");
        f.install.swap(&new, version).expect("swap");
        probe(&f.install.program(), version).expect("in place");
    }
}
