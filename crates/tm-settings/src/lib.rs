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
    /// App history's begin time after Delete usage history (UTC FILETIME; `DAT_14052ec78`,
    /// read by `_LoadBeginTimestamp`, written by `_ResetUsageData`).
    pub const APP_HISTORY_LAST_RESET: &str = "AppHistoryLastResetTime";
    pub const SHOW_ECO_MODE_DIALOG: &str = "ShowEcoModeDialog";
    /// `EcoMode::m_efficiencyModeObjectDenyList` as `PersistentSettings::JsonToUserSettings`
    /// reads it (see `Settings::efficiency_mode_deny_list`).
    pub const EFFICIENCY_MODE_DENY_LIST: &str = "EfficiencyModeDenyList";
    pub const GROUPING_ON: &str = "GroupingOn";
    /// Resource values > Percents (columns.md: monitor bytes +0x3668/+0x3669 and the global
    /// memory flag; key names from the settings key table).
    pub const MEMORY_AS_PERCENTAGE: &str = "MemoryAsPercentage";
    pub const DISK_AS_PERCENTAGE: &str = "DiskAsPercentage";
    pub const NETWORK_AS_PERCENTAGE: &str = "NetworkAsPercentage";
    /// Not seen in a settings.json yet; the string sits in the binary next to the theme
    /// enum (inferred key, 0 system / 1 light / 2 dark).
    pub const APP_THEME: &str = "AppTheme";
}

/// One `TM_LIST_SETTING` as settings.json stores it (columns.md section 2).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ListColumn {
    pub element_id: String,
    pub child_col_index: i64,
    /// DirectUI relative pixels (DIPs).
    pub width: u32,
    pub min_width: u32,
    pub order: u32,
    /// 255 ascending, otherwise descending (0 = never sorted).
    pub sort_dir: u32,
    pub flags: u32,
}

impl ListColumn {
    fn from_json(v: &Value) -> Option<Self> {
        let u = |k: &str| v.get(k).and_then(Value::as_u64);
        Some(ListColumn {
            element_id: v.get("ColElementId")?.as_str()?.to_string(),
            // Task Manager writes -1 as 4294967295.
            child_col_index: v.get("ChildColIndex").and_then(Value::as_i64).map(|i| if i == u32::MAX as i64 { -1 } else { i }).unwrap_or(-1),
            width: u("ColWidthRp")? as u32,
            min_width: u("ColMinWidthRp").unwrap_or(30) as u32,
            order: u("ColOrder")? as u32,
            sort_dir: u("SortDir").unwrap_or(0) as u32,
            flags: u("Flags")? as u32,
        })
    }

    fn to_json(&self) -> Value {
        let mut o = Map::new();
        o.insert("ColElementId".into(), Value::from(self.element_id.clone()));
        o.insert("ChildColIndex".into(), Value::from(if self.child_col_index < 0 { u32::MAX as i64 } else { self.child_col_index }));
        o.insert("ColWidthRp".into(), Value::from(self.width));
        o.insert("ColMinWidthRp".into(), Value::from(self.min_width));
        o.insert("ColOrder".into(), Value::from(self.order));
        o.insert("SortDir".into(), Value::from(self.sort_dir));
        o.insert("Flags".into(), Value::from(self.flags));
        Value::Object(o)
    }
}

/// One `TableSetting.Tables[]` entry (the Details and Services ListViews): a bit mask of the
/// shown columns, a width and an order per column bit, the sort column bit and direction.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct TableSetting {
    pub selected: u64,
    pub widths: Vec<u32>,
    pub order: Vec<u32>,
    pub sort: u32,
    pub descending: bool,
}

/// The two shapes of `EfficiencyModeDenyList`.
#[derive(Clone, Debug, PartialEq)]
pub enum DenyList {
    /// (processName, commandLine, packageName).
    Objects(Vec<(String, String, String)>),
    /// The old format: "name", "name command line" or "name command line <package>".
    Strings(Vec<String>),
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

    /// `EfficiencyModeDenyList` as `PersistentSettings::JsonToUserSettings` 0x1400c7428 reads
    /// it: an array whose first element is an object is the new format, read with
    /// `GetValueWithSizeLimit(.., 100)` into (processName, commandLine, packageName); any other
    /// array is the old format of plain strings, the first 100 (`GetVectorSetting`), which
    /// `EcoMode::ConvertOldToNewFormatDenyList` parses. None without the key or with no entries.
    /// Missing fields of an object read as empty, and objects past the 100th are dropped
    /// (inferred: the converter's own code was not opened).
    pub fn efficiency_mode_deny_list(&self) -> Option<DenyList> {
        let a = self.doc.get(keys::EFFICIENCY_MODE_DENY_LIST)?.as_array()?;
        if a.first().is_some_and(Value::is_object) {
            let s = |o: &Value, k: &str| o.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
            let v: Vec<_> = a.iter().take(100).filter(|o| o.is_object()).map(|o| (s(o, "processName"), s(o, "commandLine"), s(o, "packageName"))).collect();
            (!v.is_empty()).then_some(DenyList::Objects(v))
        } else {
            let v: Vec<String> = a.iter().take(100).filter_map(|s| s.as_str().map(str::to_string)).collect();
            (!v.is_empty()).then_some(DenyList::Strings(v))
        }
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

    /// `ListSettings.Lists[TabId == tab].Columns` (DirectUI tabs: 0 Processes, 2 App history,
    /// 3 Startup apps, 4 Users).
    pub fn list_columns(&self, tab: u32) -> Option<Vec<ListColumn>> {
        let lists = self.doc.get("ListSettings")?.get("Lists")?.as_array()?;
        let list = lists.iter().find(|l| l.get("TabId").and_then(Value::as_u64) == Some(tab as u64))?;
        Some(list.get("Columns")?.as_array()?.iter().filter_map(ListColumn::from_json).collect())
    }

    /// Replaces one tab's list, keeping the other tabs' lists and their order.
    pub fn set_list_columns(&mut self, tab: u32, cols: &[ListColumn]) {
        let ls = self.doc.entry("ListSettings").or_insert_with(|| Value::Object(Map::new()));
        if !ls.is_object() {
            *ls = Value::Object(Map::new());
        }
        let lists = ls.as_object_mut().unwrap().entry("Lists").or_insert_with(|| Value::Array(Vec::new()));
        if !lists.is_array() {
            *lists = Value::Array(Vec::new());
        }
        let arr = lists.as_array_mut().unwrap();
        let mut o = Map::new();
        o.insert("TabId".into(), Value::from(tab));
        o.insert("Columns".into(), Value::Array(cols.iter().map(ListColumn::to_json).collect()));
        match arr.iter_mut().find(|l| l.get("TabId").and_then(Value::as_u64) == Some(tab as u64)) {
            Some(l) => *l = Value::Object(o),
            None => arr.push(Value::Object(o)),
        }
    }

    /// `TableSetting.Tables[index]` (0 Details, 1 Services) for one column-layout variant
    /// (`TwoCpuMetrics`, `Isolation` or `IsolationWithNpu`, picked by the feature state).
    pub fn table(&self, index: usize, variant: &str) -> Option<TableSetting> {
        let t = self.doc.get("TableSetting")?.get("Tables")?.as_array()?.get(index)?;
        let arr = |k: &str| -> Option<Vec<u32>> { Some(t.get(format!("{k}_{variant}").as_str())?.as_array()?.iter().map(|v| v.as_u64().unwrap_or(0) as u32).collect()) };
        Some(TableSetting {
            selected: t.get(format!("SelectedColumns_{variant}").as_str())?.as_u64()?,
            widths: arr("ColumnWidths")?,
            order: arr("ColumnOrder")?,
            sort: t.get("Sort").and_then(Value::as_u64).unwrap_or(0) as u32,
            descending: t.get("Descending").and_then(Value::as_bool).unwrap_or(false),
        })
    }

    /// Writes one variant of `TableSetting.Tables[index]`, keeping the other variants' keys.
    pub fn set_table(&mut self, index: usize, variant: &str, t: &TableSetting) {
        let ts = self.doc.entry("TableSetting").or_insert_with(|| Value::Object(Map::new()));
        if !ts.is_object() {
            *ts = Value::Object(Map::new());
        }
        let tables = ts.as_object_mut().unwrap().entry("Tables").or_insert_with(|| Value::Array(Vec::new()));
        if !tables.is_array() {
            *tables = Value::Array(Vec::new());
        }
        let arr = tables.as_array_mut().unwrap();
        while arr.len() <= index {
            arr.push(Value::Object(Map::new()));
        }
        if !arr[index].is_object() {
            arr[index] = Value::Object(Map::new());
        }
        let o = arr[index].as_object_mut().unwrap();
        o.insert(format!("SelectedColumns_{variant}"), Value::from(t.selected));
        o.insert(format!("ColumnWidths_{variant}"), Value::Array(t.widths.iter().map(|&w| Value::from(w)).collect()));
        o.insert(format!("ColumnOrder_{variant}"), Value::Array(t.order.iter().map(|&w| Value::from(w)).collect()));
        o.insert("Sort".into(), Value::from(t.sort));
        o.insert("Descending".into(), Value::from(t.descending));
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
    fn efficiency_mode_deny_list_formats() {
        let s = Settings::parse(br#"{"EfficiencyModeDenyList":[{"processName":"a.exe","packageName":"P"},{"commandLine":"-x"}]}"#).unwrap();
        assert_eq!(s.efficiency_mode_deny_list(), Some(DenyList::Objects(vec![("a.exe".into(), "".into(), "P".into()), ("".into(), "-x".into(), "".into())])));
        let s = Settings::parse(br#"{"EfficiencyModeDenyList":["a.exe","b.exe -k x"]}"#).unwrap();
        assert_eq!(s.efficiency_mode_deny_list(), Some(DenyList::Strings(vec!["a.exe".into(), "b.exe -k x".into()])));
        for empty in [&br#"{"EfficiencyModeDenyList":[]}"#[..], br#"{"CpuMode":1}"#] {
            assert_eq!(Settings::parse(empty).unwrap().efficiency_mode_deny_list(), None);
        }
        let many: Vec<String> = (0..150).map(|i| format!("\"p{i}.exe\"")).collect();
        let s = Settings::parse(format!(r#"{{"EfficiencyModeDenyList":[{}]}}"#, many.join(",")).as_bytes()).unwrap();
        assert!(matches!(s.efficiency_mode_deny_list(), Some(DenyList::Strings(v)) if v.len() == 100));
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
    fn list_columns_round_trip() {
        let src = br#"{"ListSettings":{"Lists":[{"TabId":0,"Columns":[{"ColElementId":"TmColFriendlyName","ChildColIndex":0,"ColWidthRp":350,"ColMinWidthRp":30,"ColOrder":0,"SortDir":255,"Flags":38797569},{"ColElementId":"TmColType","ChildColIndex":4294967295,"ColWidthRp":150,"ColMinWidthRp":30,"ColOrder":1,"SortDir":0,"Flags":17829888}]},{"TabId":3,"Columns":[]}]}}"#;
        let mut s = Settings::parse(src).unwrap();
        let cols = s.list_columns(0).unwrap();
        assert_eq!(cols.len(), 2);
        assert_eq!(cols[0].width, 350);
        assert_eq!(cols[0].sort_dir, 255);
        assert_eq!(cols[1].child_col_index, -1);
        s.set_list_columns(0, &cols);
        let t = Settings::parse(&s.to_bytes()).unwrap();
        assert_eq!(t.list_columns(0).unwrap(), cols);
        assert!(t.list_columns(3).unwrap().is_empty());
        assert!(String::from_utf8(t.to_bytes()).unwrap().contains("\"ChildColIndex\":4294967295"));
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
