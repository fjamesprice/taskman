//! Task Manager `settings.json`, same schema as
//! `%LOCALAPPDATA%\Microsoft\Windows\TaskManager\settings.json` (`PersistentSettings`).
//!
//! Phase 1 only needs the refresh rate. Unknown keys are kept verbatim so a file written by
//! the clone stays readable by the real Task Manager.

use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// `_tagTMREFRESH_RATE`, persisted as `RefreshRate`. Intervals from `SetRefreshRate`
/// 0x14013a664 (TASKMGR_RE.md, "Refresh rate").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum RefreshRate {
    /// 500 ms
    High,
    /// 1 s (default)
    #[default]
    Normal,
    /// 4 s
    Low,
    Paused,
}

impl RefreshRate {
    /// Sampling interval, or `None` when paused.
    pub fn interval(self) -> Option<Duration> {
        match self {
            RefreshRate::High => Some(Duration::from_millis(500)),
            RefreshRate::Normal => Some(Duration::from_millis(1000)),
            RefreshRate::Low => Some(Duration::from_millis(4000)),
            RefreshRate::Paused => None,
        }
    }

    /// Value stored in settings.json. See `refresh_rate_from_json` for the mapping source.
    pub fn to_json(self) -> u64 {
        match self {
            RefreshRate::High => REFRESH_JSON[0],
            RefreshRate::Normal => REFRESH_JSON[1],
            RefreshRate::Low => REFRESH_JSON[2],
            RefreshRate::Paused => REFRESH_JSON[3],
        }
    }

    pub fn from_json(v: u64) -> Option<Self> {
        REFRESH_JSON.iter().position(|x| *x == v).map(|i| [Self::High, Self::Normal, Self::Low, Self::Paused][i])
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "high" | "500" | "500ms" => Some(Self::High),
            "normal" | "1000" | "1s" => Some(Self::Normal),
            "low" | "4000" | "4s" => Some(Self::Low),
            "paused" | "pause" => Some(Self::Paused),
            _ => None,
        }
    }
}

/// JSON values of `RefreshRate` for High, Normal, Low, Paused. `_tagTMREFRESH_RATE` is the
/// interval in milliseconds, with 501 for Paused: `AtmBaseView::RefreshRateToStringID`
/// 0x1401cfd24 maps 500 -> 0x8430, 501 -> 0x842D "Paused", 4000 -> 0x842E, anything else
/// -> 0x842F (observed, dumpbin disassembly). That the JSON key stores the same enum value
/// is inferred.
pub const REFRESH_JSON: [u64; 4] = [500, 1000, 4000, 501];

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Io(std::io::Error),
    #[error("{0}")]
    Json(serde_json::Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Key names from Taskmgr.exe's settings key table (UTF-16 strings next to `ListSettings`).
pub mod keys {
    pub const IS_NAVIGATION_MENU_OPENED: &str = "IsNavigationMenuOpened";
    pub const DEFAULT_START_PAGE: &str = "DefaultStartPage";
    pub const ALWAYS_ON_TOP: &str = "AlwaysOnTop";
    pub const MINIMIZE_ON_USE: &str = "MinimizeOnUse";
    pub const HIDE_WHEN_MIN: &str = "HideWhenMin";
    pub const SHOW_FULL_ACCOUNT_NAME: &str = "ShowFullAccountName";
    pub const APP_HISTORY_SHOW_ALL: &str = "AppHistoryShowAllProcesses";
    pub const SHOW_ECO_MODE_DIALOG: &str = "ShowEcoModeDialog";
    pub const GROUPING_ON: &str = "GroupingOn";
    /// Not seen in a settings.json yet; the string sits in the binary next to the theme
    /// enum (inferred key, 0 system / 1 light / 2 dark).
    pub const APP_THEME: &str = "AppTheme";
}

#[derive(Clone, Debug, Default)]
pub struct Settings {
    /// The whole document; typed accessors read from it.
    pub doc: Map<String, Value>,
}

impl Settings {
    /// The real Task Manager's file.
    pub fn system_path() -> Option<PathBuf> {
        std::env::var_os("LOCALAPPDATA").map(|p| Path::new(&p).join(r"Microsoft\Windows\TaskManager\settings.json"))
    }

    /// The clone's own file (phase 7 writes it; phase 1 only reads it).
    pub fn clone_path() -> Option<PathBuf> {
        std::env::var_os("LOCALAPPDATA").map(|p| Path::new(&p).join(r"taskman\settings.json"))
    }

    pub fn load(path: &Path) -> Result<Self, Error> {
        let text = std::fs::read(path).map_err(Error::Io)?;
        Self::parse(&text)
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        // Task Manager writes UTF-8 without a BOM; accept one anyway.
        let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        let v: Value = serde_json::from_slice(bytes).map_err(Error::Json)?;
        Ok(Settings { doc: v.as_object().cloned().unwrap_or_default() })
    }

    /// Loads the clone's file, falling back to defaults when it is missing or unreadable.
    pub fn load_or_default() -> Self {
        Self::clone_path().and_then(|p| Self::load(&p).ok()).unwrap_or_default()
    }

    /// `RefreshRate`, Normal when absent (Task Manager writes the key only after a change).
    pub fn refresh_rate(&self) -> RefreshRate {
        self.doc.get("RefreshRate").and_then(Value::as_u64).and_then(RefreshRate::from_json).unwrap_or_default()
    }

    pub fn set_refresh_rate(&mut self, r: RefreshRate) {
        self.doc.insert("RefreshRate".into(), Value::from(r.to_json()));
    }

    /// Writes the file (creating its folder), through a temporary file so a crash mid-write
    /// can't leave a truncated settings.json.
    pub fn save(&self, path: &Path) -> Result<(), Error> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(Error::Io)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, self.to_bytes()).map_err(Error::Io)?;
        std::fs::rename(&tmp, path).map_err(Error::Io)
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        self.doc.get(key).and_then(Value::as_bool)
    }

    pub fn set_bool(&mut self, key: &str, v: bool) {
        self.doc.insert(key.into(), Value::from(v));
    }

    pub fn get_u64(&self, key: &str) -> Option<u64> {
        self.doc.get(key).and_then(Value::as_u64)
    }

    pub fn set_u64(&mut self, key: &str, v: u64) {
        self.doc.insert(key.into(), Value::from(v));
    }

    /// `FullPosition`: the restored window rectangle in screen coordinates, including the
    /// invisible resize borders (observed: Left/Right are 7 px outside the DWM frame bounds).
    pub fn full_position(&self) -> Option<Rect> {
        let o = self.doc.get("FullPosition")?.as_object()?;
        let g = |k: &str| o.get(k).and_then(Value::as_i64).map(|v| v as i32);
        let r = Rect { left: g("Left")?, top: g("Top")?, right: g("Right")?, bottom: g("Bottom")? };
        (r.right > r.left && r.bottom > r.top).then_some(r)
    }

    pub fn set_full_position(&mut self, r: Rect) {
        let mut o = Map::new();
        o.insert("Left".into(), Value::from(r.left));
        o.insert("Top".into(), Value::from(r.top));
        o.insert("Right".into(), Value::from(r.right));
        o.insert("Bottom".into(), Value::from(r.bottom));
        self.doc.insert("FullPosition".into(), Value::Object(o));
    }

    /// Serializes without a BOM. Task Manager writes plain UTF-8 and its
    /// `Windows.Data.Json` parse rejects a BOM, after which it silently uses defaults (seen
    /// in the second elevated run: rate and columns ignored).
    pub fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(&Value::Object(self.doc.clone())).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_normal() {
        let s = Settings::parse(b"\xEF\xBB\xBF{\"CpuMode\":1}").unwrap();
        assert_eq!(s.refresh_rate(), RefreshRate::Normal);
        assert_eq!(s.refresh_rate().interval(), Some(Duration::from_secs(1)));
    }

    #[test]
    fn writes_no_bom() {
        let s = Settings::parse(b"{\"CpuMode\":1}").unwrap();
        assert_eq!(s.to_bytes()[0], b'{');
    }

    #[test]
    fn round_trip_keeps_unknown_keys() {
        let mut s = Settings::parse(b"{\"CpuMode\":1,\"ListSettings\":{\"Lists\":[]}}").unwrap();
        s.set_refresh_rate(RefreshRate::Low);
        let t = Settings::parse(&s.to_bytes()).unwrap();
        assert_eq!(t.refresh_rate(), RefreshRate::Low);
        assert!(t.doc.contains_key("ListSettings"));
    }

    #[test]
    fn reads_the_system_file_if_present() {
        if let Some(p) = Settings::system_path() {
            if p.exists() {
                Settings::load(&p).expect("real settings.json parses");
            }
        }
    }
}
