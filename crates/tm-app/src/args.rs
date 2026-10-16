//! Command line, as `Settings::ParseArguments` 0x14028a890 reads it (taskmgr-exe.md 7.1-7.2):
//! a flag is `-name` or `/name` (short) or `--longname`; following tokens that don't start
//! with `-` or `/` are its values; a repeated flag fails with string 47032 and an unknown one
//! with 47033. Matching is case-insensitive (inferred).
//!
//! Clone-only flags (long form only, not in the original's table): `--exit-after <s>`,
//! `--log <path>`, `--settings <path>`, `--relaunch-from <pid>`, `--page <name>` (Processes,
//! Performance, AppHistory, StartupApps, Users, Details, Services, Settings).

use std::path::PathBuf;
use tm_shell::PageId;

#[derive(Default, Debug)]
pub struct Args {
    pub start_page: Option<PageId>,
    pub always_on_top: bool,
    pub legacy_ui: bool,
    pub low_memory: bool,
    /// Numeric entry point (0 none, 2 Ctrl+Shift+Esc, 3 Ctrl+Alt+Del, ...); only telemetry in
    /// the original.
    pub entry_point: Option<u32>,
    pub exit_after: Option<f64>,
    pub log: Option<PathBuf>,
    pub settings: Option<PathBuf>,
    pub relaunch_from: Option<u32>,
}

/// (short, long) names from the flag table.
const FLAGS: &[(&str, &str)] = &[
    ("0", ""),
    ("1", ""),
    ("2", ""),
    ("3", ""),
    ("7", ""),
    ("9", ""),
    ("10", ""),
    ("11", ""),
    ("startup", "startup"),
    ("d", "disable-xaml"),
    ("lm", "low-memory"),
];

const CLONE_FLAGS: &[&str] = &["exit-after", "log", "settings", "relaunch-from", "page"];

pub fn parse(it: impl Iterator<Item = String>) -> Result<Args, String> {
    let tokens: Vec<String> = it.collect();
    let mut a = Args::default();
    let mut seen: Vec<String> = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let t = &tokens[i];
        let (name, long) = if let Some(n) = t.strip_prefix("--") {
            (n.to_ascii_lowercase(), true)
        } else if let Some(n) = t.strip_prefix('-').or_else(|| t.strip_prefix('/')) {
            (n.to_ascii_lowercase(), false)
        } else {
            return Err(tm_res::mui(47033).replace("%ls", t).replace("%d", &i.to_string()));
        };
        // Values: the following tokens that are not flags.
        let mut values = Vec::new();
        let mut j = i + 1;
        while j < tokens.len() && !(tokens[j].starts_with('-') || tokens[j].starts_with('/')) {
            values.push(tokens[j].clone());
            j += 1;
        }
        let known = if long {
            FLAGS.iter().find(|(_, l)| !l.is_empty() && *l == name).map(|(s, _)| s.to_string()).or_else(|| CLONE_FLAGS.contains(&name.as_str()).then(|| name.clone()))
        } else {
            FLAGS.iter().find(|(s, _)| *s == name).map(|(s, _)| s.to_string())
        };
        let Some(key) = known else {
            return Err(tm_res::mui(47033).replace("%ls", t).replace("%d", &i.to_string()));
        };
        if seen.contains(&key) {
            return Err(tm_res::mui(47032).replace("%ls", t).replace("%d", &i.to_string()));
        }
        seen.push(key.clone());
        let first = values.first().cloned();
        match key.as_str() {
            "startup" => a.start_page = Some(PageId::StartupApps),
            "d" => a.legacy_ui = true,
            "lm" => a.low_memory = true,
            "1" => {
                a.always_on_top = true;
                a.entry_point = Some(1);
            }
            "exit-after" => a.exit_after = first.and_then(|v| v.parse().ok()),
            "log" => a.log = first.map(PathBuf::from),
            "settings" => a.settings = first.map(PathBuf::from),
            "relaunch-from" => a.relaunch_from = first.and_then(|v| v.parse().ok()),
            "page" => a.start_page = first.and_then(|v| PageId::from_name(&v)),
            n => a.entry_point = n.parse().ok(),
        }
        i = j;
    }
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Result<Args, String> {
        parse(s.split_whitespace().map(String::from))
    }

    #[test]
    fn flags() {
        assert_eq!(p("/startup").unwrap().start_page, Some(PageId::StartupApps));
        assert_eq!(p("--startup").unwrap().start_page, Some(PageId::StartupApps));
        assert_eq!(p("-2").unwrap().entry_point, Some(2));
        assert!(p("/1").unwrap().always_on_top);
        assert!(p("--disable-xaml").unwrap().legacy_ui);
        assert!(p("/LM").unwrap().low_memory);
        assert_eq!(p("--exit-after 3").unwrap().exit_after, Some(3.0));
        assert!(p("").is_ok());
    }

    #[test]
    fn errors() {
        assert!(p("/startup /startup").unwrap_err().contains("already defined"));
        assert!(p("/bogus").unwrap_err().contains("unknown argument"));
        assert!(p("--exit-after").is_ok());
        assert!(p("-exit-after 3").is_err(), "clone flags are long-only");
    }
}
