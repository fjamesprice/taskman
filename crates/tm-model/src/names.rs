//! Friendly names on the Processes page, as `WdcApplicationsMonitor` computes them with
//! feature 57159351 off (decompiled from the persistent Ghidra project, `taskmgr-exe.md`
//! section 12):
//!
//! - `ResolveImageFriendlyName`: desktop processes (UI context not immersive) use
//!   `ResolveImageFriendlyName_Desktop`: classification 1-4 and PID 4 keep the image name;
//!   otherwise the version-info FileDescription with the WOW suffix ("%s (%s)", "32 bit"),
//!   or the image name (extension kept) when there is none. Immersive processes use the name
//!   from their property store (the app's display name) plus the WOW suffix, falling back to
//!   the image name without extension. Background brokers get "<immersive> <desktop>".
//! - `GetFriendlyNameFromWindow` (only for group members, never for `_IsBrowserProcess`
//!   images): a member with exactly one window shows that window's title.
//! - Edge and WebView2 processes are named by their Chromium role.

use tm_data::cpu::{PID_SYSTEM_INTERRUPTS, PID_TRANSIENT};
use tm_data::snapshot::Process;

/// `_IsBrowserProcess` 0x140069a40: images whose single window never renames the process.
pub const BROWSERS: [&str; 18] = [
    "msedge.exe", "msedge_proxy.exe", "msedge_pwa_launcher.exe", "MicrosoftEdgeCP.exe", "MicrosoftEdge.exe", "MicrosoftEdgeSH.exe",
    "MicrosoftEdgeDevtools.exe", "MicrosoftEdgeBCHost.exe", "Windows.WARP.JITService.exe", "chrome.exe", "firefox.exe", "opera.exe",
    "iexplore.exe", "vivaldi.exe", "brave.exe", "tor.exe", "maxthon.exe", "epic.exe",
];

pub fn is_browser(image_name: &str) -> bool {
    BROWSERS.iter().any(|b| b.eq_ignore_ascii_case(image_name)) || image_name.eq_ignore_ascii_case("palemoon.exe")
}

fn wow_suffix(p: &Process, name: String) -> String {
    // AppendWowSuffixToFriendlyName: 32-bit x86 process on a 64-bit OS.
    if p.info.machine == 0x014c && p.info.native_machine != 0x014c && p.info.native_machine != 0 {
        format!("{name} (32 bit)")
    } else {
        name
    }
}

fn strip_ext(s: &str) -> &str {
    match s.rfind('.') {
        Some(i) if i > 0 => &s[..i],
        _ => s,
    }
}

/// Name of a process row before any window-title rename.
pub fn process_name(p: &Process) -> String {
    match p.pid {
        0 => return "System Idle Process".into(),
        PID_SYSTEM_INTERRUPTS if p.synthetic => return "System interrupts".into(),
        PID_TRANSIENT if p.synthetic => return "Transient processes".into(),
        4 => return p.name.clone(),
        _ => {}
    }
    if (1..=4).contains(&p.classification) {
        return p.name.clone();
    }
    let desktop = || {
        let d = p.info.description.trim();
        if d.is_empty() {
            p.name.clone()
        } else {
            wow_suffix(p, d.to_string())
        }
    };
    // Immersive UI context: the Start menu cache's name (`ResolveImageFriendlyName_Immersive`).
    // The isolation word that can skip this (WAI+0x4dc in ResolveImageFriendlyName) is only
    // ever set for the old Edge's processes (`ResolveImageFriendlyName_MsEdgeSpartan`, every
    // store to +0x4dc in the binary), so AppContainer processes take it too (observed:
    // SearchHost "Search", NarratorQuickStart "Narrator").
    match p.info.ui_context {
        Some(1) => {
            let n = p.info.app_display_name.trim();
            if n.is_empty() {
                strip_ext(&p.name).to_string()
            } else {
                wow_suffix(p, n.to_string())
            }
        }
        _ => desktop(),
    }
}

/// svchost.exe hosting services: one service -> "Service Host: <display name>" (33588);
/// otherwise the `-k` group's string (33556-33587, 48464) or the raw group name (inferred
/// from the first elevated run: "Service Host: DCOM Server Process Launcher (5)",
/// "LocalServiceNoNetworkFirewall (2)").
pub fn service_host_name(p: &Process, services: &[&tm_data::services::Service]) -> Option<String> {
    if !p.name.eq_ignore_ascii_case("svchost.exe") {
        return None;
    }
    // UpdateServiceDescription 0x1400e7c50: a split host (command line contains "-s") gets
    // "Service Host: " + the service's display name. Protected hosts have no readable command
    // line, so they keep the group name.
    if visible_command_line(p).contains("-s") {
        if let Some(s) = services.first() {
            return Some(format!("Service Host: {}", s.display_name));
        }
    }
    let cl = &p.info.command_line;
    let mut it = cl.split_whitespace();
    let mut group = None;
    while let Some(a) = it.next() {
        if a.eq_ignore_ascii_case("-k") {
            group = it.next().map(|g| g.trim_matches('"').to_string());
            break;
        }
    }
    let group = group?;
    const TABLE: [(&str, &str); 32] = [
        ("AppHost", "IIS Application Host Helper Service"),
        ("AxInstSvGroup", "ActiveX Installer"),
        ("BthSvcs", "Bluetooth Support"),
        ("DcomLaunch", "DCOM Server Process Launcher"),
        ("Defragsvc", "Disk Defragmenter"),
        ("GpSvcGroup", "Group Policy"),
        ("IIsSvcs", "Internet Information Service"),
        ("ImgSvc", "Windows Image Acquisition (WIA)"),
        ("LocalService", "Local Service"),
        ("LocalServiceAndNoImpersonation", "Local Service (No Impersonation)"),
        ("LocalServiceNetworkRestricted", "Local Service (Network Restricted)"),
        ("LocalServiceNoNetwork", "Local Service (No Network)"),
        ("LocalServicePeernet", "Local Service (Peer Networking)"),
        ("LocalSystemNetworkRestricted", "Local System (Network Restricted)"),
        ("Netsvcs", "Local System"),
        ("NetworkService", "Network Service"),
        ("NetworkServiceAndNoImpersonation", "Network Service (No Impersonation)"),
        ("NetworkServiceNetworkRestricted", "Network Service (Network Restricted)"),
        ("PeerDist", "BranchCache"),
        ("Print", "Printer Services"),
        ("RegSvc", "Remote Registry"),
        ("Rpcss", "Remote Procedure Call"),
        ("SdrSvc", "Windows Backup"),
        ("SecSvcs", "Windows Defender"),
        ("Swprv", "Microsoft Software Shadow Copy Provider"),
        ("WbioSvcGroup", "Windows Biometric"),
        ("WcsSvc", "Windows Color System"),
        ("WersvcGroup", "Windows Error Reporting"),
        ("IcService", "Virtual Machine Heartbeat"),
        ("srmsvcs", "File Server Resource Manager"),
        ("UnistackSvcGroup", "Unistack Service Group"),
        ("utcsvc", "UtcSvc"),
    ];
    // AssignServiceHostFriendlyName, 57159351 off: the 32-entry table at 0x1402d1840 (no
    // "wsappx"); groups not in it keep the raw group name.
    match TABLE.iter().find(|(k, _)| k.eq_ignore_ascii_case(&group)) {
        Some((_, v)) => Some(format!("Service Host: {v}")),
        None => Some(group),
    }
}

/// The command line as Task Manager sees it: empty when it could not read the PEB.
pub fn visible_command_line(p: &Process) -> &str {
    if p.info.vm_read {
        &p.info.command_line
    } else {
        ""
    }
}

/// Group row name: the app's display name for package groups, otherwise the root's name.
pub fn group_name(root: &Process, package_group: bool) -> String {
    if package_group && !root.info.app_display_name.is_empty() {
        root.info.app_display_name.clone()
    } else {
        process_name(root)
    }
}

/// Chromium role of an Edge or WebView2 process, from its command line.
pub fn edge_role(p: &Process) -> Option<EdgeRole> {
    let n = p.name.to_ascii_lowercase();
    let webview = n == "msedgewebview2.exe";
    if !(webview || n == "msedge.exe") {
        return None;
    }
    let cl = &p.info.command_line;
    let arg = |k: &str| cl.split_whitespace().find_map(|a| a.strip_prefix(k)).map(|s| s.trim_matches('"').to_string());
    let ty = arg("--type=");
    let kind = match ty.as_deref() {
        None => EdgeKind::Browser,
        Some("crashpad-handler") => EdgeKind::Crashpad,
        Some("gpu-process") => EdgeKind::Gpu,
        Some("utility") => EdgeKind::Utility(arg("--utility-sub-type=").unwrap_or_default()),
        Some("renderer") if cl.contains("--extension-process") => EdgeKind::Extension,
        Some("renderer") => EdgeKind::Renderer,
        Some("ppapi") | Some("ppapi-broker") => EdgeKind::Plugin,
        Some(_) => EdgeKind::Utility(String::new()),
    };
    Some(EdgeRole { webview, kind, host_exe: arg("--webview-exe-name=").unwrap_or_default() })
}

#[derive(Clone, Debug)]
pub struct EdgeRole {
    pub webview: bool,
    pub kind: EdgeKind,
    pub host_exe: String,
}

#[derive(Clone, Debug)]
pub enum EdgeKind {
    Browser,
    Crashpad,
    Gpu,
    Utility(String),
    Renderer,
    Extension,
    Plugin,
}

/// "network.mojom.NetworkService" -> "Network Service".
fn pretty_subtype(s: &str) -> String {
    let last = s.rsplit('.').next().unwrap_or(s);
    let mut out = String::new();
    for (i, c) in last.chars().enumerate() {
        if i > 0 && c.is_uppercase() {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// Edge naming. `detailed` = the process is in an Edge/WebView2 group of its own, where the
/// real app takes the title from Edge's work-unit data; elsewhere (inside a package group)
/// it uses the plain role strings 30850-30856. The detailed titles are reconstructed from
/// the command line (inferred; tab titles are not available this way).
pub fn edge_name(r: &EdgeRole, detailed: bool, host_name: Option<&str>) -> String {
    let plain = match &r.kind {
        EdgeKind::Browser => {
            if r.webview {
                "Utility"
            } else {
                "Browser"
            }
        }
        EdgeKind::Crashpad => "Crashpad",
        EdgeKind::Gpu => "GPU Process",
        EdgeKind::Utility(_) => "Utility",
        EdgeKind::Renderer => "Renderer",
        EdgeKind::Extension => "Extension",
        EdgeKind::Plugin => "Plugin",
    };
    if !detailed {
        return plain.to_string();
    }
    let base = match &r.kind {
        EdgeKind::Browser if r.webview => return "WebView2 Manager".into(),
        EdgeKind::Browser => "Browser".to_string(),
        EdgeKind::Utility(sub) if !sub.is_empty() => format!("Utility: {}", pretty_subtype(sub)),
        EdgeKind::Renderer if r.webview => {
            let host = host_name.map(String::from).unwrap_or_else(|| strip_ext(&r.host_exe).to_string());
            return format!("WebView2: {host}");
        }
        _ => plain.to_string(),
    };
    if r.webview && !matches!(r.kind, EdgeKind::Crashpad) {
        format!("WebView2 {base}")
    } else {
        base
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtype() {
        assert_eq!(pretty_subtype("network.mojom.NetworkService"), "Network Service");
        assert_eq!(pretty_subtype("storage.mojom.StorageService"), "Storage Service");
    }

    #[test]
    fn browsers() {
        assert!(is_browser("Firefox.exe"));
        assert!(is_browser("vivaldi.exe"));
        assert!(!is_browser("Discord.exe"));
    }
}
