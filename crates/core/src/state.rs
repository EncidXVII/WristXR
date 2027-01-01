// Copyright (C) 2026 EncidXVII
// SPDX-License-Identifier: GPL-3.0-or-later

use crate::math::Pose;
use crate::panel::{Hand, Panel};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub const APP_DIR_NAME: &str = "WristXR";

/// Discord and the popular Discord clients (Vesktop / Vencord, Equibop, Legcord, WebCord, Dorion), by app name.
const DISCORD_APPS: [&str; 7] = ["discord", "vesktop", "vencord", "equibop", "legcord", "webcord", "dorion"];

/// True for Discord or a Discord client; their first notification line already names the sender.
pub fn is_discord_app(app: &str) -> bool {
    let app = app.to_lowercase();
    DISCORD_APPS.iter().any(|d| app.contains(d))
}

/// Which other apps' Windows notifications show on the watch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum NotifyFrom {
    /// Every app's (messengers too); the default, so nothing is held back until asked.
    #[default]
    AllApps,
    Discord,
    Off,
}

impl NotifyFrom {
    pub fn next(self) -> Self {
        match self {
            Self::AllApps => Self::Discord,
            Self::Discord => Self::Off,
            Self::Off => Self::AllApps,
        }
    }

    /// Whether a notification from the app with this display name should show.
    pub fn accepts(self, app: &str) -> bool {
        match self {
            Self::Discord => is_discord_app(app),
            Self::AllApps => true,
            Self::Off => false,
        }
    }
}

/// Accent colour (Setup > Theme). Only the accent changes; greys, fonts and the warning red stay. Each is light
/// enough for dark text on it at 7:1 or better.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Accent {
    #[default]
    Lime,
    Mint,
    Aqua,
    Sky,
    Violet,
    Pink,
    Amber,
    White,
}

impl Accent {
    pub const ALL: [Self; 8] =
        [Self::Lime, Self::Mint, Self::Aqua, Self::Sky, Self::Violet, Self::Pink, Self::Amber, Self::White];

    /// 0xRRGGBB.
    pub fn rgb(self) -> u32 {
        match self {
            Self::Lime => 0xC6FF1A,
            Self::Mint => 0x5CF2A0,
            Self::Aqua => 0x3DF2E0,
            Self::Sky => 0x5CC8FF,
            Self::Violet => 0xB49AFF,
            Self::Pink => 0xFF7ADB,
            Self::Amber => 0xFFB627,
            Self::White => 0xF5F5F7,
        }
    }

    /// Fluent id of its name.
    pub fn name_id(self) -> &'static str {
        match self {
            Self::Lime => "theme-lime",
            Self::Mint => "theme-mint",
            Self::Aqua => "theme-aqua",
            Self::Sky => "theme-sky",
            Self::Violet => "theme-violet",
            Self::Pink => "theme-pink",
            Self::Amber => "theme-amber",
            Self::White => "theme-white",
        }
    }
}

/// What the closed watch shows (Watch > Layout). The open watch is the same in every layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum WatchLayout {
    /// Time, L and R batteries, the song line.
    #[default]
    Standard,
    /// Time and every battery as a number (L, R, lowest tracker).
    Batteries,
    /// Time, batteries, and a small two-line player.
    Music,
    /// Music with the date where the batteries were.
    Player,
    /// Time, batteries, and game fps with CPU and GPU load and frame times.
    Performance,
    /// One slim bar: time, battery numbers, the song.
    Compact,
    /// Performance with the date and how long the session has been where the batteries were.
    Game,
    /// The time and whatever the user picked (`State::wrist_items`).
    Custom,
}

impl WatchLayout {
    /// In the order Watch > Layout lists them.
    pub const ALL: [Self; 8] = [
        Self::Standard,
        Self::Batteries,
        Self::Music,
        Self::Player,
        Self::Performance,
        Self::Game,
        Self::Compact,
        Self::Custom,
    ];

    /// Shows fps, load and frame times when closed (whatever the FPS and load switch says).
    pub fn shows_load(self) -> bool {
        matches!(self, Self::Performance | Self::Game)
    }

    /// What Custom starts out with when it is first picked from this layout: about what it already showed.
    pub fn as_items(self) -> WatchItems {
        use WatchItem as I;
        WatchItems::of(match self {
            Self::Standard | Self::Music | Self::Compact => &[I::Batteries, I::Song],
            Self::Batteries => &[I::Batteries],
            Self::Player => &[I::Date, I::Song],
            Self::Performance | Self::Custom => &[I::Batteries, I::Fps, I::CpuLoad, I::GpuLoad, I::FrameTime],
            Self::Game => &[I::Date, I::Session, I::Fps, I::CpuLoad, I::GpuLoad, I::FrameTime],
        })
    }

    /// Fluent ids of its name and one-line description.
    pub fn ids(self) -> (&'static str, &'static str) {
        match self {
            Self::Standard => ("layout-standard", "layout-standard-hint"),
            Self::Batteries => ("layout-batteries", "layout-batteries-hint"),
            Self::Music => ("layout-music", "layout-music-hint"),
            Self::Player => ("layout-player", "layout-player-hint"),
            Self::Performance => ("layout-performance", "layout-performance-hint"),
            Self::Compact => ("layout-compact", "layout-compact-hint"),
            Self::Game => ("layout-game", "layout-game-hint"),
            Self::Custom => ("layout-custom", "layout-custom-hint"),
        }
    }
}

/// One thing the Custom watch can show besides the time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WatchItem {
    /// Beside the time; shares that spot with the date.
    Batteries,
    Date,
    /// How long SteamVR has been running.
    Session,
    Song,
    Fps,
    CpuLoad,
    GpuLoad,
    GpuTemp,
    FrameTime,
}

impl WatchItem {
    /// In the order the editor lists them.
    pub const ALL: [Self; 9] = [
        Self::Batteries,
        Self::Date,
        Self::Session,
        Self::Song,
        Self::Fps,
        Self::CpuLoad,
        Self::GpuLoad,
        Self::GpuTemp,
        Self::FrameTime,
    ];

    /// Fluent id of its name.
    pub fn id(self) -> &'static str {
        match self {
            Self::Batteries => "item-batteries",
            Self::Date => "item-date",
            Self::Session => "item-session",
            Self::Fps => "item-fps",
            Self::GpuTemp => "item-gpu-temp",
            Self::CpuLoad => "item-cpu-load",
            Self::GpuLoad => "item-gpu-load",
            Self::FrameTime => "item-frame-time",
            Self::Song => "item-song",
        }
    }
}

/// What the Custom watch shows. It always fits: at most [`WatchItems::MAX_ROWS`] rows, and the batteries or the date
/// beside the time, never both.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Vec<WatchItem>", into = "Vec<WatchItem>")]
pub struct WatchItems(u16);

impl From<Vec<WatchItem>> for WatchItems {
    fn from(items: Vec<WatchItem>) -> Self {
        Self::of(&items)
    }
}

impl From<WatchItems> for Vec<WatchItem> {
    fn from(items: WatchItems) -> Self {
        WatchItem::ALL.into_iter().filter(|i| items.has(*i)).collect()
    }
}

impl WatchItems {
    /// Rows under the time.
    pub const MAX_ROWS: usize = 3;

    /// These items; one that no longer fits is left out.
    pub fn of(items: &[WatchItem]) -> Self {
        items.iter().fold(Self::default(), |s, &i| if s.has(i) { s } else { s.toggled(i) })
    }

    pub fn has(self, item: WatchItem) -> bool {
        self.0 & (1 << item as u8) != 0
    }

    pub fn count(self) -> usize {
        self.0.count_ones() as usize
    }

    /// Shows a number that needs the game's or the computer's load sampled.
    pub fn shows_load(self) -> bool {
        use WatchItem as I;
        [I::Fps, I::GpuTemp, I::CpuLoad, I::GpuLoad, I::FrameTime].into_iter().any(|i| self.has(i))
    }

    fn without(self, item: WatchItem) -> Self {
        Self(self.0 & !(1 << item as u8))
    }

    fn with(self, item: WatchItem) -> Self {
        // One spot beside the time: the batteries and the date take each other's place.
        let s = match item {
            WatchItem::Batteries => self.without(WatchItem::Date),
            WatchItem::Date => self.without(WatchItem::Batteries),
            _ => self,
        };
        Self(s.0 | 1 << item as u8)
    }

    /// `item` is on, or there is room for it.
    pub fn fits(self, item: WatchItem) -> bool {
        self.has(item) || self.with(item).rows().len() <= Self::MAX_ROWS
    }

    /// With `item` added or taken away; unchanged when there is no room for it.
    pub fn toggled(self, item: WatchItem) -> Self {
        if self.has(item) {
            self.without(item)
        } else if self.fits(item) {
            self.with(item)
        } else {
            self
        }
    }

    /// The rows under the time, top down, up to three items each. The order is fixed: the short ones share a row, CPU
    /// and GPU load another so they compare at a glance, and the frame time and the song have one each. Those first two
    /// become one where the watch would be too tall otherwise.
    pub fn rows(self) -> Vec<Vec<WatchItem>> {
        use WatchItem as I;
        let on = |items: &[I]| items.iter().copied().filter(|i| self.has(*i)).collect::<Vec<_>>();
        let (short, load) = (on(&[I::Fps, I::Session, I::GpuTemp]), on(&[I::CpuLoad, I::GpuLoad]));
        let wide = on(&[I::FrameTime, I::Song]);
        let full = wide.len() + 2 > Self::MAX_ROWS;
        let numbers = short.len() + load.len();
        let mut rows = if numbers <= 2 && short.len() == load.len() || full && numbers <= 3 {
            vec![[short, load].concat()]
        } else {
            vec![short, load]
        };
        rows.extend(wide.into_iter().map(|i| vec![i]));
        rows.retain(|r| !r.is_empty());
        rows
    }
}

/// The single auto-restored layout.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub dominant: Hand,
    pub panels: Vec<Panel>,
    pub chatbox: bool,
    pub typing_sounds: bool,
    /// First-run flow finished (hand, main screen, keyboard test).
    pub onboarded: bool,
    /// Defaults for newly added screens (can come from the switch-over import).
    pub default_curved: bool,
    pub default_opacity: f32,
    /// Send the current track to the VRChat chatbox when it changes.
    pub media_to_chatbox: bool,
    pub haptics: bool,
    pub update_check: bool,
    /// The watch shows only while you look at it.
    pub wrist_fade: bool,
    /// The watch opens up and down from where it is, not only down.
    pub wrist_centered: bool,
    pub wrist_battery: bool,
    /// Game fps and CPU / GPU load on the watch.
    pub wrist_load: bool,
    pub wrist_media: bool,
    pub wrist_layout: WatchLayout,
    /// What the Custom layout shows; `None` until it is first picked.
    pub wrist_items: Option<WatchItems>,
    pub accent: Accent,
    pub notify_from: NotifyFrom,
    /// Laser smoothing (tremor filter).
    pub smoothing: bool,
    /// Holding the trigger right-clicks too (A/X always does).
    pub hold_right_click: bool,
    /// Trigger-drag on a screen scrolls it (off: it drags, to select text).
    pub drag_scroll: bool,
    /// The watch was moved or tilted on its wrist: keep it as it is. Saved under its own name, so a spot kept by
    /// an older build (on the controller's top, or without its tilt) is dropped once.
    #[serde(rename = "watch_placed")]
    pub wrist_moved: bool,
    /// Where the head was when the main screen was last placed: its distance and height are measured from here when
    /// the layout is brought in front of you (shown again, or the next start).
    pub layout_head: Option<Pose>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            dominant: Hand::Right,
            panels: Vec::new(),
            chatbox: false,
            typing_sounds: false,
            onboarded: false,
            default_curved: false,
            default_opacity: 1.0,
            media_to_chatbox: false,
            haptics: true,
            update_check: true,
            wrist_fade: true,
            wrist_centered: false,
            wrist_battery: true,
            wrist_load: false,
            wrist_media: true,
            wrist_layout: WatchLayout::Standard,
            wrist_items: None,
            accent: Accent::Lime,
            notify_from: NotifyFrom::AllApps,
            smoothing: true,
            hold_right_click: true,
            drag_scroll: false,
            wrist_moved: false,
            layout_head: None,
        }
    }
}

impl State {
    pub fn default_path() -> Option<PathBuf> {
        directories::ProjectDirs::from("", "", APP_DIR_NAME).map(|d| d.config_dir().join("state.json"))
    }

    pub fn next_id(&self) -> u32 {
        self.panels.iter().map(|p| p.id + 1).max().unwrap_or(1)
    }

    /// What the Custom watch shows.
    pub fn items(&self) -> WatchItems {
        self.wrist_items.unwrap_or_else(|| self.wrist_layout.as_items())
    }

    /// Reads a settings file. Layouts up to 0.9.5 that Custom took over come back as the same watch made with it.
    fn parse(bytes: &[u8]) -> serde_json::Result<Self> {
        let mut v: serde_json::Value = serde_json::from_slice(bytes)?;
        let song = v["wrist_media"].as_bool().unwrap_or(true);
        let custom = match v["wrist_layout"].as_str() {
            Some("Clock") => Some(WatchItems::of(&[WatchItem::Date])),
            Some("NoBatteries") if song => Some(WatchItems::of(&[WatchItem::Date, WatchItem::Song])),
            Some("NoBatteries") => Some(WatchItems::of(&[WatchItem::Date])),
            _ => None,
        };
        if let Some(items) = custom {
            v["wrist_layout"] = "Custom".into();
            v["wrist_items"] = serde_json::to_value(items)?;
        }
        serde_json::from_value(v)
    }

    /// Missing or corrupt file yields defaults; the app must always start. A file that does not parse (damaged, or
    /// written by a newer version) is kept as `state.json.bad`, because the next save writes over `state.json`.
    pub fn load(path: &Path) -> Self {
        // A file that is there but cannot be read right now (a scanner or backup holds it) is tried again for half
        // a second: defaults here would be saved over the real settings.
        let mut read = fs::read(path);
        for _ in 0..5 {
            if !matches!(&read, Err(e) if e.kind() != io::ErrorKind::NotFound) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            read = fs::read(path);
        }
        match read {
            Ok(bytes) => Self::parse(&bytes).unwrap_or_else(|e| {
                tracing::warn!(%e, "state file unreadable, using defaults");
                if let Err(e) = fs::copy(path, path.with_extension("json.bad")) {
                    tracing::warn!(%e, "could not keep the unreadable state file");
                }
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    /// Atomic: write a temp file, then rename over the old one.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(self).map_err(io::Error::other)?)?;
        fs::rename(tmp, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_that_went_away_come_back_as_the_same_watch() {
        use WatchItem as I;
        let load = |json: &str| State::parse(json.as_bytes()).expect("parses");
        let s = load(r#"{"wrist_layout":"Clock","haptics":false,"default_opacity":0.7}"#);
        assert_eq!((s.wrist_layout, s.items()), (WatchLayout::Custom, WatchItems::of(&[I::Date])));
        assert!(!s.haptics && s.default_opacity == 0.7, "the other settings stay");
        let s = load(r#"{"wrist_layout":"NoBatteries"}"#);
        assert_eq!((s.wrist_layout, s.items()), (WatchLayout::Custom, WatchItems::of(&[I::Date, I::Song])));
        let s = load(r#"{"wrist_layout":"NoBatteries","wrist_media":false}"#);
        assert_eq!(s.items(), WatchItems::of(&[I::Date]));
        assert_eq!(load(r#"{"wrist_layout":"Player"}"#).wrist_layout, WatchLayout::Player);
        assert_eq!(load(r#"{"wrist_layout":"Game"}"#).wrist_layout, WatchLayout::Game);
        assert_eq!(load("{}"), State::default());
        assert!(State::parse(b"[1]").is_err() && State::parse(b"{").is_err(), "a damaged file is still reported");
        let mine = State {
            wrist_layout: WatchLayout::Custom,
            wrist_items: Some(WatchItems::of(&[I::Fps, I::Song])),
            ..State::default()
        };
        assert_eq!(State::parse(&serde_json::to_vec(&mine).expect("json")).expect("parses"), mine);
    }

    #[test]
    fn custom_items_always_fit_the_watch() {
        use WatchItem as I;
        // Every combination reachable by tapping stays within the rows, and the spot beside the time is never shared.
        let mut seen = std::collections::HashSet::new();
        let mut todo = vec![WatchItems::default()];
        while let Some(s) = todo.pop() {
            if !seen.insert(s.0) {
                continue;
            }
            let rows = s.rows();
            assert!(rows.len() <= WatchItems::MAX_ROWS && rows.iter().all(|r| r.len() <= 3), "{rows:?}");
            assert!(!(s.has(I::Batteries) && s.has(I::Date)));
            let beside = usize::from(s.has(I::Batteries) || s.has(I::Date));
            assert_eq!(rows.iter().map(Vec::len).sum::<usize>() + beside, s.count(), "every item has a place");
            todo.extend(I::ALL.map(|i| s.toggled(i)));
        }
        // Only the frame time and the song with four or more of the numbers do not fit: 6 of 128, each of the rest
        // with the batteries, the date or neither.
        assert_eq!(seen.len(), (128 - 6) * 3);
        let full = WatchItems::of(&[I::Fps, I::Session, I::GpuTemp, I::CpuLoad, I::GpuLoad, I::Song]);
        assert_eq!(full.rows(), [vec![I::Fps, I::Session, I::GpuTemp], vec![I::CpuLoad, I::GpuLoad], vec![I::Song]]);
        assert!(!full.fits(I::FrameTime) && full.toggled(I::FrameTime) == full, "no room: nothing changes");
        assert_eq!(WatchItems::of(&[I::Fps, I::CpuLoad]).rows(), [[I::Fps, I::CpuLoad]]);
        let load = WatchItems::of(&[I::Fps, I::CpuLoad, I::GpuLoad, I::Song]);
        assert_eq!(load.rows(), [vec![I::Fps], vec![I::CpuLoad, I::GpuLoad], vec![I::Song]]);
        let tight = load.toggled(I::FrameTime);
        assert_eq!(tight.rows(), [vec![I::Fps, I::CpuLoad, I::GpuLoad], vec![I::FrameTime], vec![I::Song]]);
        assert!(!tight.fits(I::Session), "a fourth number would need a fourth row");
        for layout in WatchLayout::ALL {
            assert!(layout.as_items().rows().len() <= WatchItems::MAX_ROWS, "{layout:?}");
        }
    }

    #[test]
    fn discord_clients_count_as_discord() {
        for app in ["Discord", "Discord PTB", "Vesktop", "Equibop", "Legcord", "WebCord"] {
            assert!(NotifyFrom::Discord.accepts(app), "{app}");
        }
        assert!(!NotifyFrom::Discord.accepts("Steam"));
        assert!(NotifyFrom::AllApps.accepts("Steam") && !NotifyFrom::Off.accepts("Vesktop"));
    }
}
