//! Display names of packaged apps, for Processes group rows ("Settings", "Phone Link").
//!
//! Source: the package manifest's `<Application Id=...>` VisualElements `DisplayName`
//! (falling back to the package `<Properties><DisplayName>`), with `ms-resource:` values
//! resolved through `SHLoadIndirectString`. Task Manager reads the same names from the state
//! repository (`StateRepositoryApplicationDataUnit`); the manifest is that data's origin
//! (inferred equivalent). Results are cached per AUMID.

use std::collections::HashMap;
use std::sync::Mutex;
use windows::core::{PCWSTR, PWSTR};

static CACHE: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn package_path(full_name: &str) -> Option<String> {
    use windows::Win32::Storage::Packaging::Appx::GetPackagePathByFullName;
    let w = wide(full_name);
    let mut len = 0u32;
    unsafe {
        let _ = GetPackagePathByFullName(PCWSTR(w.as_ptr()), &mut len, None);
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u16; len as usize];
        GetPackagePathByFullName(PCWSTR(w.as_ptr()), &mut len, Some(PWSTR(buf.as_mut_ptr()))).ok().ok()?;
        Some(String::from_utf16_lossy(&buf[..(len as usize).saturating_sub(1)]))
    }
}

fn attr(tag: &str, name: &str) -> Option<String> {
    // ` DisplayName="..."` (attribute names are case-sensitive in the manifest schema)
    let key = format!(" {name}=\"");
    let i = tag.find(&key)? + key.len();
    let j = tag[i..].find('"')? + i;
    Some(xml_unescape(&tag[i..j]))
}

fn xml_unescape(s: &str) -> String {
    s.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'")
}

/// `ms-resource:` resolution in the package's resource context.
fn resolve(value: &str, full_name: &str, package_name: &str) -> Option<String> {
    use windows::Win32::UI::Shell::SHLoadIndirectString;
    if !value.starts_with("ms-resource:") {
        return Some(value.to_string());
    }
    let rest = &value["ms-resource:".len()..];
    let uri = if rest.starts_with("//") {
        format!("ms-resource:{rest}")
    } else if rest.starts_with('/') {
        format!("ms-resource://{package_name}{rest}")
    } else if rest.contains('/') {
        format!("ms-resource://{package_name}/{rest}")
    } else {
        format!("ms-resource://{package_name}/Resources/{rest}")
    };
    let src = wide(&format!("@{{{full_name}?{uri}}}"));
    let mut out = [0u16; 512];
    unsafe { SHLoadIndirectString(PCWSTR(src.as_ptr()), &mut out, None) }.ok()?;
    let n = out.iter().position(|c| *c == 0).unwrap_or(out.len());
    let s = String::from_utf16_lossy(&out[..n]);
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// Display name of `shell:AppsFolder\<AUMID>` (what the state repository shows for the
/// app; observed to match Task Manager's names for immersive processes and package groups,
/// e.g. "Windows Shell Experience Host" where the manifest says "Windows Shell Experience").
/// Needs COM on the calling thread.
pub fn shell_app_name(aumid: &str) -> Option<String> {
    use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName, SIGDN_NORMALDISPLAY};
    if aumid.is_empty() {
        return None;
    }
    let key = format!("shell:{aumid}");
    if let Some(v) = CACHE.lock().unwrap().get_or_insert_with(HashMap::new).get(&key) {
        return if v.is_empty() { None } else { Some(v.clone()) };
    }
    let w = wide(&format!("shell:AppsFolder\\{aumid}"));
    let name = unsafe {
        SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(w.as_ptr()), None).ok().and_then(|it| {
            let p = it.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
            let s = p.to_string().ok();
            windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
            s
        })
    };
    // The shell falls back to the AUMID itself for unknown apps.
    let name = name.filter(|n| !n.contains('!'));
    CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, name.clone().unwrap_or_default());
    name
}

/// Number of apps the package shows in the app list (`AppListEntry` not "none"). The
/// DataLayer's "app count" behaves this way: MicrosoftWindows.Client.CBS (2 visible of 40)
/// keeps per-AUMID identities, CrossDevice and ShellExperienceHost (0 visible) group by
/// family, so their RuntimeBroker joins the app (first elevated run; inferred rule).
pub fn visible_app_count(full_name: &str) -> Option<u32> {
    if full_name.is_empty() {
        return None;
    }
    let key = format!("count:{full_name}");
    if let Some(v) = CACHE.lock().unwrap().get_or_insert_with(HashMap::new).get(&key) {
        return v.parse().ok();
    }
    let n = (|| {
        let dir = package_path(full_name)?;
        let xml = std::fs::read_to_string(format!("{dir}\\AppxManifest.xml")).ok()?;
        let mut n = 0u32;
        let mut pos = 0;
        while let Some(i) = xml[pos..].find("<Application ").map(|i| i + pos) {
            let end = xml[i..].find("</Application>").map(|e| e + i).unwrap_or(xml.len());
            let block = &xml[i..end];
            let hidden = block.find("VisualElements").is_some_and(|k| {
                let tag_end = block[k..].find('>').map(|e| e + k).unwrap_or(block.len());
                attr(&block[k..tag_end], "AppListEntry").is_some_and(|v| v.eq_ignore_ascii_case("none"))
            });
            if !hidden {
                n += 1;
            }
            pos = end.max(i + 1);
        }
        Some(n)
    })();
    CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, n.map(|v| v.to_string()).unwrap_or_default());
    n
}

/// `<Properties><PublisherDisplayName>` of the package (the Publisher column of packaged
/// processes: "Microsoft Windows", "Mozilla"; third elevated run).
pub fn package_publisher(full_name: &str) -> Option<String> {
    if full_name.is_empty() {
        return None;
    }
    let key = format!("pub:{full_name}");
    if let Some(v) = CACHE.lock().unwrap().get_or_insert_with(HashMap::new).get(&key) {
        return if v.is_empty() { None } else { Some(v.clone()) };
    }
    let name = (|| {
        let dir = package_path(full_name)?;
        let xml = std::fs::read_to_string(format!("{dir}\\AppxManifest.xml")).ok()?;
        let package_name = full_name.split('_').next().unwrap_or(full_name);
        let k = xml.find("<PublisherDisplayName>")? + "<PublisherDisplayName>".len();
        let e = xml[k..].find("</PublisherDisplayName>")? + k;
        resolve(&xml_unescape(xml[k..e].trim()), full_name, package_name)
    })();
    CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, name.clone().unwrap_or_default());
    name
}

/// `<Properties><DisplayName>` of the package.
pub fn package_display_name(full_name: &str) -> Option<String> {
    if full_name.is_empty() {
        return None;
    }
    let key = format!("pkg:{full_name}");
    if let Some(v) = CACHE.lock().unwrap().get_or_insert_with(HashMap::new).get(&key) {
        return if v.is_empty() { None } else { Some(v.clone()) };
    }
    let name = (|| {
        let dir = package_path(full_name)?;
        let xml = std::fs::read_to_string(format!("{dir}\\AppxManifest.xml")).ok()?;
        let package_name = full_name.split('_').next().unwrap_or(full_name);
        let props = xml.find("<Properties>")?;
        let k = xml[props..].find("<DisplayName>")? + props + "<DisplayName>".len();
        let e = xml[k..].find("</DisplayName>")? + k;
        resolve(&xml_unescape(xml[k..e].trim()), full_name, package_name)
    })();
    CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, name.clone().unwrap_or_default());
    name
}

/// Display name of the app an AUMID (`Family!AppId`) names, from the package `full_name`.
pub fn app_display_name(aumid: &str, full_name: &str) -> Option<String> {
    if aumid.is_empty() || full_name.is_empty() {
        return None;
    }
    if let Some(v) = CACHE.lock().unwrap().get_or_insert_with(HashMap::new).get(aumid) {
        return if v.is_empty() { None } else { Some(v.clone()) };
    }
    let name = (|| {
        let app_id = aumid.split_once('!')?.1;
        let dir = package_path(full_name)?;
        let xml = std::fs::read_to_string(format!("{dir}\\AppxManifest.xml")).ok()?;
        let package_name = full_name.split('_').next().unwrap_or(full_name);
        // the <Application ...> element with this Id
        let mut pos = 0;
        let mut found: Option<String> = None;
        while let Some(i) = xml[pos..].find("<Application ").map(|i| i + pos) {
            let end = xml[i..].find("</Application>").map(|e| e + i).unwrap_or(xml.len());
            let block = &xml[i..end];
            let head_end = block.find('>').unwrap_or(block.len());
            if attr(&block[..head_end], "Id").is_some_and(|id| id.eq_ignore_ascii_case(app_id)) {
                if let Some(v) = block.find("VisualElements").and_then(|k| {
                    let tag_end = block[k..].find('>').map(|e| e + k).unwrap_or(block.len());
                    attr(&block[k..tag_end], "DisplayName")
                }) {
                    found = resolve(&v, full_name, package_name);
                }
                break;
            }
            pos = end;
        }
        found
    })();
    CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(aumid.to_string(), name.clone().unwrap_or_default());
    name
}
