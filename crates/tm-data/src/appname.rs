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

/// The name Task Manager gives an immersive app, from the Start menu's app cache: the
/// original's `ImmersiveIdentityResolver::GetPropertyStore` 0x1400d4190 creates
/// `CLSID_StartMenuCacheAndAppResolver` ({660b90c8-73a9-4b58-8cae-355b7f55341b}) as
/// `IStartMenuAppItems` ({02c5ccf3-805f-4654-a7b7-340a74335365}), asks it for the AUMID's
/// property store (`TmGetImmersivePropertyStoreForAppUserModelID` 0x14009d828: vtable slot 4,
/// flags 0) and reads `PKEY_Tile_LongDisplayName`, then `PKEY_ItemNameDisplay`
/// (`GetFriendlyNameFromImmersivePropertyStore` 0x140025590). Unlike `shell:AppsFolder` the
/// cache also knows apps hidden from the app list (NarratorQuickStart is "Narrator" there).
/// Needs COM on the calling thread.
pub fn start_menu_app_name(aumid: &str) -> Option<String> {
    use windows::core::{Interface, GUID, HRESULT};
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_HANDLER, CLSCTX_INPROC_SERVER};
    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
    if aumid.is_empty() {
        return None;
    }
    let key = format!("startmenu:{aumid}");
    if let Some(v) = CACHE.lock().unwrap().get_or_insert_with(HashMap::new).get(&key) {
        return if v.is_empty() { None } else { Some(v.clone()) };
    }
    const CLSID: GUID = GUID::from_u128(0x660b90c8_73a9_4b58_8cae_355b7f55341b);
    const IID_APP_ITEMS: GUID = GUID::from_u128(0x02c5ccf3_805f_4654_a7b7_340a74335365);
    const LONG_DISPLAY_NAME: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x86d40b4d_9069_443c_819a_2a54090dccec), pid: 11 };
    const ITEM_NAME_DISPLAY: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xb725f130_47ef_101a_a5f1_02608c9eebac), pid: 10 };
    type GetItem = unsafe extern "system" fn(*mut core::ffi::c_void, u32, PCWSTR, *const GUID, *mut *mut core::ffi::c_void) -> HRESULT;
    let name = unsafe {
        (|| -> Option<String> {
            let unk: windows::core::IUnknown = CoCreateInstance(&CLSID, None, CLSCTX_INPROC_SERVER | CLSCTX_INPROC_HANDLER).ok()?;
            let mut items = std::ptr::null_mut();
            unk.query(&IID_APP_ITEMS, &mut items).ok().ok()?;
            let items = windows::core::IUnknown::from_raw(items);
            let vtbl = *(items.as_raw() as *const *const usize);
            let get: GetItem = std::mem::transmute(*vtbl.add(4));
            let w = wide(aumid);
            let mut store = std::ptr::null_mut();
            get(items.as_raw(), 0, PCWSTR(w.as_ptr()), &IPropertyStore::IID, &mut store).ok().ok()?;
            let store = IPropertyStore::from_raw(store);
            let read = |k: &PROPERTYKEY| -> Option<String> {
                let v = store.GetValue(k).ok()?;
                let s = windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc(&v).ok()?;
                let r = s.to_string().ok();
                windows::Win32::System::Com::CoTaskMemFree(Some(s.0 as *const _));
                r.filter(|t| !t.is_empty())
            };
            read(&LONG_DISPLAY_NAME).or_else(|| read(&ITEM_NAME_DISPLAY))
        })()
    };
    CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, name.clone().unwrap_or_default());
    name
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

#[cfg(test)]
mod tests {
    /// Prints each source's name for the AUMIDs in `AUMIDS` (semicolon-separated), for checking
    /// names against Task Manager: `AUMIDS=... cargo test -p tm-data print_app_names -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn print_app_names() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        for a in std::env::var("AUMIDS").unwrap_or_default().split(';').filter(|a| !a.is_empty()) {
            println!("{a}: start menu {:?}, AppsFolder {:?}", super::start_menu_app_name(a), super::shell_app_name(a));
        }
    }
}
