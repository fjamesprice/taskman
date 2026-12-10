//! UI resources for the clone: the string table (XAML resource strings and the
//! Taskmgr.exe.mui string table, both en-US) and the XAML sources of the shell and pages.
//!
//! The real app loads its XAML strings through `x:Uid` from its own `resources.pri`. The clone's
//! process uses WinUI's `resources.pri` (see `tm-shell`), so `x:Uid` can't work; instead the
//! XAML sources here carry `@{Key/Property}` placeholders that `xaml()` replaces with the
//! XML-escaped string before `XamlReader::Load`. Swapping the TSV swaps every UI string.
//! `Styles.xaml` is a ResourceDictionary the shell merges into `Application.Resources`.

use std::collections::HashMap;
use std::sync::OnceLock;

static TABLE: OnceLock<HashMap<&'static str, String>> = OnceLock::new();

fn table() -> &'static HashMap<&'static str, String> {
    TABLE.get_or_init(|| {
        let src: &'static str = include_str!("../strings/en-US.tsv");
        let mut m = HashMap::with_capacity(1400);
        for line in src.lines() {
            if line.starts_with("# ") || line.is_empty() {
                continue;
            }
            if let Some((k, v)) = line.split_once('\t') {
                m.insert(k, unescape(v));
            }
        }
        m
    })
}

fn unescape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut it = v.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n') => out.push('\n'),
                Some(o) => out.push(o),
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// A XAML resource string, keyed `Name/Property` as in the original's resources.pri
/// (`ProcessesPage_EndTaskButton/Label`) or by a bare name (`WindowsDefault`). Missing keys
/// return the key itself, so a gap shows up on screen instead of as an empty label.
pub fn s(key: &str) -> &str {
    table().get(key).map(String::as_str).unwrap_or(key)
}

/// A Taskmgr.exe.mui string by its resource id.
pub fn mui(id: u32) -> &'static str {
    table().get(format!("#{id}").as_str()).map(String::as_str).unwrap_or("")
}

/// Expands a FormatMessage-style template with `%1`..`%9`, accepting the `%1!s!` / `%2!d!`
/// type suffixes the string table uses.
pub fn fmt(template: &str, args: &[&str]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let b = template.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 1 < b.len() && b[i + 1].is_ascii_digit() {
            let n = (b[i + 1] - b'0') as usize;
            i += 2;
            if i < b.len() && b[i] == b'!' {
                if let Some(end) = template[i + 1..].find('!') {
                    i += end + 2;
                }
            }
            if let Some(a) = n.checked_sub(1).and_then(|k| args.get(k)) {
                out.push_str(a);
            }
            continue;
        }
        let ch = template[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn xml_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\n' => o.push_str("&#10;"),
            _ => o.push(c),
        }
    }
    o
}

/// Replaces every `@{key}` in a XAML source with the escaped string for `key`.
pub fn localize(src: &str) -> String {
    let mut out = String::with_capacity(src.len() + 1024);
    let mut rest = src;
    while let Some(i) = rest.find("@{") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        match after.find('}') {
            Some(j) => {
                out.push_str(&xml_escape(s(&after[..j])));
                rest = &after[j + 1..];
            }
            None => {
                out.push_str(&rest[i..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// XAML sources, by name.
pub mod xaml {
    pub const SHELL: &str = include_str!("../xaml/Shell.xaml");
    pub const PROCESSES: &str = include_str!("../xaml/ProcessesPage.xaml");
    pub const PERFORMANCE: &str = include_str!("../xaml/PerformancePage.xaml");
    pub const APP_HISTORY: &str = include_str!("../xaml/AppHistoryPage.xaml");
    pub const STARTUP_APPS: &str = include_str!("../xaml/StartupAppsPage.xaml");
    pub const USERS: &str = include_str!("../xaml/UsersPage.xaml");
    pub const DETAILS: &str = include_str!("../xaml/DetailsPage.xaml");
    pub const SERVICES: &str = include_str!("../xaml/ServicesPage.xaml");
    pub const SETTINGS: &str = include_str!("../xaml/SettingsPage.xaml");
    pub const STYLES: &str = include_str!("../xaml/Styles.xaml");
    pub const SELECT_COLUMNS: &str = include_str!("../xaml/SelectColumnsDialog.xaml");
    pub const ECO_MODE_DIALOG: &str = include_str!("../xaml/EcoModeDialog.xaml");
    pub const AFFINITY_DIALOG: &str = include_str!("../xaml/AffinityDialog.xaml");
    pub const LIVE_KERNEL_DUMP_DIALOG: &str = include_str!("../xaml/LiveKernelDumpDialog.xaml");
}

/// Keys used in a XAML source that are missing from the string table.
pub fn missing_keys(src: &str) -> Vec<String> {
    src.split("@{")
        .skip(1)
        .filter_map(|p| p.split_once('}').map(|(k, _)| k))
        .filter(|k| !table().contains_key(k))
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_resolve() {
        assert_eq!(s("ProcessesPage_EndTaskButton/Label"), "End task");
        assert_eq!(mui(37001), "Name");
        assert_eq!(mui(37034), "%s Mbps");
        assert!(s("DialogPage_LKD_Dialog_Description_Successful").contains("\n\n"));
    }

    #[test]
    fn formats() {
        assert_eq!(fmt(mui(37023), &["Firefox", "38"]), "Firefox (38)");
        assert_eq!(fmt("Disk %1!d! (%2!s!)", &["0", "C:"]), "Disk 0 (C:)");
        assert_eq!(fmt("%1%2", &["12", "%"]), "12%");
    }

    #[test]
    fn localizes_xaml() {
        let x = localize(r#"<TextBlock Text="@{TaskManager_Filter_AppTitleTextBlock/Text}" Tag="@{Dark}"/>"#);
        assert_eq!(x, r#"<TextBlock Text="Task Manager" Tag="Dark"/>"#);
        for src in [
            xaml::SHELL,
            xaml::STYLES,
            xaml::PROCESSES,
            xaml::PERFORMANCE,
            xaml::APP_HISTORY,
            xaml::STARTUP_APPS,
            xaml::USERS,
            xaml::DETAILS,
            xaml::SERVICES,
            xaml::SETTINGS,
            xaml::SELECT_COLUMNS,
            xaml::ECO_MODE_DIALOG,
            xaml::AFFINITY_DIALOG,
            xaml::LIVE_KERNEL_DUMP_DIALOG,
        ] {
            assert_eq!(missing_keys(src), Vec::<String>::new());
            assert!(!localize(src).contains("@{"));
        }
    }
}

/// One item of a Taskmgr.exe.mui menu resource.
#[derive(Clone, Debug)]
pub struct MenuItem {
    pub id: u32,
    /// MENUITEMINFO fType (0x800 = separator).
    pub ftype: u32,
    pub text: String,
    pub children: Vec<MenuItem>,
}

impl MenuItem {
    pub fn is_separator(&self) -> bool {
        self.ftype & 0x800 != 0
    }
}

/// The popup of RT_MENU `id` (the submenu of its first menu-bar entry; for menu 30205, the
/// app's old menu bar, all entries are returned as children of a synthetic root).
pub fn menu(id: u32) -> Option<MenuItem> {
    let src = include_str!("../strings/menus-en-US.txt");
    let mut lines = src.lines().skip_while(|l| *l != format!("MENU {id}")).skip(1).take_while(|l| !l.starts_with("MENU "));
    let mut root = MenuItem { id: 0, ftype: 0, text: String::new(), children: Vec::new() };
    let mut stack: Vec<*mut MenuItem> = vec![&mut root];
    for line in lines.by_ref() {
        let mut p = line.splitn(4, '\t');
        let (Some(d), Some(i), Some(t), Some(text)) = (p.next(), p.next(), p.next(), p.next()) else { continue };
        let depth: usize = d.parse().ok()?;
        let item = MenuItem { id: i.parse().ok()?, ftype: u32::from_str_radix(t, 16).ok()?, text: text.to_string(), children: Vec::new() };
        stack.truncate(depth + 1);
        // SAFETY: every pointer in `stack` points into `root`'s tree, and an item's children
        // vector is only pushed to while it is the top of the stack.
        let parent = unsafe { &mut **stack.last()? };
        parent.children.push(item);
        let last: *mut MenuItem = parent.children.last_mut()?;
        stack.push(last);
    }
    if root.children.len() == 1 {
        return root.children.pop();
    }
    (!root.children.is_empty()).then_some(root)
}

#[cfg(test)]
mod menu_tests {
    #[test]
    fn process_context_menu() {
        let m = super::menu(30208).unwrap();
        assert_eq!(m.text, "Process Context");
        assert_eq!(m.children[0].id, 30437);
        let rv = m.children.iter().find(|c| c.id == 30531).unwrap();
        assert_eq!(rv.children.len(), 3);
        assert_eq!(rv.children[0].children[0].id, 30482);
        assert!(m.children.iter().any(|c| c.is_separator()));
        let h = super::menu(30216).unwrap();
        assert_eq!(h.children.len(), 3);
    }
}
