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

/// The Start menu app cache's property store for an AUMID: the original's
/// `ImmersiveIdentityResolver::GetPropertyStore` 0x1400d4190 creates
/// `CLSID_StartMenuCacheAndAppResolver` ({660b90c8-73a9-4b58-8cae-355b7f55341b}) as
/// `IStartMenuAppItems` ({02c5ccf3-805f-4654-a7b7-340a74335365}) and asks it for the AUMID's
/// property store (`TmGetImmersivePropertyStoreForAppUserModelID` 0x14009d828: vtable slot 4,
/// flags 0). Needs COM on the calling thread.
fn start_menu_store(aumid: &str) -> Option<windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore> {
    use windows::core::{Interface, GUID, HRESULT};
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_HANDLER, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
    const CLSID: GUID = GUID::from_u128(0x660b90c8_73a9_4b58_8cae_355b7f55341b);
    const IID_APP_ITEMS: GUID = GUID::from_u128(0x02c5ccf3_805f_4654_a7b7_340a74335365);
    type GetItem = unsafe extern "system" fn(*mut core::ffi::c_void, u32, PCWSTR, *const GUID, *mut *mut core::ffi::c_void) -> HRESULT;
    unsafe {
        let unk: windows::core::IUnknown = CoCreateInstance(&CLSID, None, CLSCTX_INPROC_SERVER | CLSCTX_INPROC_HANDLER).ok()?;
        let mut items = std::ptr::null_mut();
        unk.query(&IID_APP_ITEMS, &mut items).ok().ok()?;
        let items = windows::core::IUnknown::from_raw(items);
        let vtbl = *(items.as_raw() as *const *const usize);
        let get: GetItem = std::mem::transmute(*vtbl.add(4));
        let w = wide(aumid);
        let mut store = std::ptr::null_mut();
        get(items.as_raw(), 0, PCWSTR(w.as_ptr()), &IPropertyStore::IID, &mut store).ok().ok()?;
        Some(IPropertyStore::from_raw(store))
    }
}

/// A string property of a store (`IPropertyStore_GetString`), None when missing or empty.
fn store_string(store: &windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore, key: &windows::Win32::Foundation::PROPERTYKEY) -> Option<String> {
    unsafe {
        let v = store.GetValue(key).ok()?;
        let s = windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc(&v).ok()?;
        let r = s.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(s.0 as *const _));
        r.filter(|t| !t.is_empty())
    }
}

/// A property key by its canonical name ("System.Tile.SmallLogoPath").
fn property_key(name: &str) -> Option<windows::Win32::Foundation::PROPERTYKEY> {
    let w = wide(name);
    let mut key = windows::Win32::Foundation::PROPERTYKEY::default();
    unsafe { windows::Win32::UI::Shell::PropertiesSystem::PSGetPropertyKeyFromName(PCWSTR(w.as_ptr()), &mut key).ok()? };
    Some(key)
}

/// The name Task Manager gives an immersive app, from the Start menu's app cache
/// (`start_menu_store`): `PKEY_Tile_LongDisplayName`, then `PKEY_ItemNameDisplay`
/// (`GetFriendlyNameFromImmersivePropertyStore` 0x140025590). Unlike `shell:AppsFolder` the
/// cache also knows apps hidden from the app list (NarratorQuickStart is "Narrator" there).
/// Needs COM on the calling thread.
pub fn start_menu_app_name(aumid: &str) -> Option<String> {
    use windows::core::GUID;
    use windows::Win32::Foundation::PROPERTYKEY;
    if aumid.is_empty() {
        return None;
    }
    let key = format!("startmenu:{aumid}");
    if let Some(v) = CACHE.lock().unwrap().get_or_insert_with(HashMap::new).get(&key) {
        return if v.is_empty() { None } else { Some(v.clone()) };
    }
    const LONG_DISPLAY_NAME: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x86d40b4d_9069_443c_819a_2a54090dccec), pid: 11 };
    const ITEM_NAME_DISPLAY: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xb725f130_47ef_101a_a5f1_02608c9eebac), pid: 10 };
    let name = start_menu_store(aumid).and_then(|store| store_string(&store, &LONG_DISPLAY_NAME).or_else(|| store_string(&store, &ITEM_NAME_DISPLAY)));
    CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, name.clone().unwrap_or_default());
    name
}

/// The image file Task Manager shows as an immersive app's icon (`TmGetLocalizedLogoPath`
/// 0x140027798): `PKEY_Tile_SmallLogoPath` from the Start menu cache's store. A "file://"
/// value is the file itself; anything else, less an "ms-appx:///" prefix
/// (`FindNonMRTSubstring`), is a file resource of the package, resolved by the MRT resource
/// manager (`InitializeMRTResourceManager`: the package full name, else the install path's
/// resources.pri; `MrtProcessMRTFilePath`: the main map's file path for a clone of the
/// default context with the thread's UI language and contrast "standard" whatever the theme,
/// at the default context's scale), else joined to the install path. Needs COM on the
/// calling thread.
pub fn start_menu_logo_path(aumid: &str) -> Option<String> {
    use windows::core::{Interface, GUID, HRESULT, PWSTR};
    use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_HANDLER, CLSCTX_INPROC_SERVER};
    type Obj = *mut core::ffi::c_void;
    type InitStr = unsafe extern "system" fn(Obj, PCWSTR) -> HRESULT;
    type GetObj = unsafe extern "system" fn(Obj, *const GUID, *mut Obj) -> HRESULT;
    type CloneCtx = unsafe extern "system" fn(Obj, *mut Obj) -> HRESULT;
    type SetInt = unsafe extern "system" fn(Obj, i32) -> HRESULT;
    type GetPath = unsafe extern "system" fn(Obj, Obj, PCWSTR, *mut PWSTR) -> HRESULT;
    // CLSID_MrtResourceManager and the IMrtResourceManager, IResourceMap and IResourceContext
    // IIDs Task Manager uses; the vtable offsets are those of its calls
    const CLSID_MRT: GUID = GUID::from_u128(0xdbce7e40_7345_439d_b12c_114a11819a09);
    const IID_MANAGER: GUID = GUID::from_u128(0x130a2f65_2be7_4309_9a58_a9052ff2b61c);
    const IID_MAP: GUID = GUID::from_u128(0x6e21e72b_b9b0_42ae_a686_983cf784edcd);
    const IID_CONTEXT: GUID = GUID::from_u128(0xe3c22b30_8502_4b2f_9133_559674587e51);
    if aumid.is_empty() {
        return None;
    }
    let key = format!("logo:{aumid}");
    if let Some(v) = CACHE.lock().unwrap().get_or_insert_with(HashMap::new).get(&key) {
        return if v.is_empty() { None } else { Some(v.clone()) };
    }
    let path = (|| -> Option<String> {
        let store = start_menu_store(aumid)?;
        let logo = store_string(&store, &property_key("System.Tile.SmallLogoPath")?)?;
        if logo.len() > 7 && logo[..7].eq_ignore_ascii_case("file://") {
            return Some(logo[7..].to_string());
        }
        let name = if logo.len() >= 11 && logo[..11].eq_ignore_ascii_case("ms-appx:///") { &logo[11..] } else { &logo[..] };
        let full_name = property_key("System.AppUserModel.PackageFullName").and_then(|k| store_string(&store, &k));
        let install = property_key("System.AppUserModel.PackageInstallPath").and_then(|k| store_string(&store, &k));
        let vt = |o: Obj, off: usize| unsafe { *(*(o as *const *const usize)).add(off / 8) };
        let resolved = unsafe {
            (|| -> Option<String> {
                let unk: windows::core::IUnknown = CoCreateInstance(&CLSID_MRT, None, CLSCTX_INPROC_SERVER | CLSCTX_INPROC_HANDLER).ok()?;
                let mut m = std::ptr::null_mut();
                unk.query(&IID_MANAGER, &mut m).ok().ok()?;
                let mgr = windows::core::IUnknown::from_raw(m);
                let mo = mgr.as_raw();
                match (&full_name, &install) {
                    (Some(f), _) => std::mem::transmute::<usize, InitStr>(vt(mo, 0x28))(mo, PCWSTR(wide(f).as_ptr())).ok().ok()?,
                    (None, Some(dir)) => {
                        let pri = format!("{}\\resources.pri", dir.trim_end_matches('\\'));
                        std::mem::transmute::<usize, InitStr>(vt(mo, 0x30))(mo, PCWSTR(wide(&pri).as_ptr())).ok().ok()?
                    }
                    _ => return None,
                }
                let mut c = std::ptr::null_mut();
                std::mem::transmute::<usize, GetObj>(vt(mo, 0x48))(mo, &IID_CONTEXT, &mut c).ok().ok()?;
                let default = windows::core::IUnknown::from_raw(c);
                let mut mp = std::ptr::null_mut();
                std::mem::transmute::<usize, GetObj>(vt(mo, 0x38))(mo, &IID_MAP, &mut mp).ok().ok()?;
                let map = windows::core::IUnknown::from_raw(mp);
                let mut c2 = std::ptr::null_mut();
                std::mem::transmute::<usize, CloneCtx>(vt(default.as_raw(), 0xb0))(default.as_raw(), &mut c2).ok().ok()?;
                let ctx = windows::core::IUnknown::from_raw(c2);
                if let Some(lang) = ui_language() {
                    std::mem::transmute::<usize, InitStr>(vt(ctx.as_raw(), 0x58))(ctx.as_raw(), PCWSTR(wide(&lang).as_ptr())).ok().ok()?;
                }
                // TILE_THEME_SELECTOR 0 -> contrast 0
                std::mem::transmute::<usize, SetInt>(vt(ctx.as_raw(), 0x80))(ctx.as_raw(), 0).ok().ok()?;
                let mut out = PWSTR::null();
                std::mem::transmute::<usize, GetPath>(vt(map.as_raw(), 0x40))(map.as_raw(), ctx.as_raw(), PCWSTR(wide(name).as_ptr()), &mut out).ok().ok()?;
                let r = out.to_string().ok();
                CoTaskMemFree(Some(out.0 as *const _));
                r.map(|p| p.trim_end_matches('\\').to_string())
            })()
        };
        resolved.or_else(|| install.map(|dir| format!("{}\\{}", dir.trim_end_matches('\\'), name)))
    })();
    CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, path.clone().unwrap_or_default());
    path
}

/// The thread's first preferred UI language (`MrtGetThreadPreferredUILanguageName`).
fn ui_language() -> Option<String> {
    use windows::Win32::Globalization::{GetThreadPreferredUILanguages, MUI_LANGUAGE_NAME};
    let (mut n, mut len) = (0u32, 0u32);
    unsafe {
        GetThreadPreferredUILanguages(MUI_LANGUAGE_NAME, &mut n, None, &mut len).ok()?;
        let mut buf = vec![0u16; len as usize];
        GetThreadPreferredUILanguages(MUI_LANGUAGE_NAME, &mut n, Some(windows::core::PWSTR(buf.as_mut_ptr())), &mut len).ok()?;
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        (end > 0).then(|| String::from_utf16_lossy(&buf[..end]))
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
            println!("{a}: start menu {:?}, AppsFolder {:?}, logo {:?}", super::start_menu_app_name(a), super::shell_app_name(a), super::start_menu_logo_path(a));
        }
    }
}
