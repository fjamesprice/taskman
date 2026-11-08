//! GPU adapters of Performance > GPU, read the way the original reads them through DXCore
//! (`AdapterUtilization::DXCoreGpuAdapterFactory`, `GpuAdapter`, `WdcGpuMonitor`; decompiles in
//! `re\chartv\gpu.c`, findings in `taskmgr-exe.md` section 15).
//!
//! `CreateAdapters` walks the adapter lists of five attributes (GPU, NPU, compute accelerator,
//! media accelerator, D3D12 core compute), each sorted by the Hardware preference, and makes
//! one adapter per physical adapter of every LUID not seen before. `FillAdapterProperties`
//! reads the static facts (memory sizes, hardware and integrated flags, the hardware type, the
//! DirectX version through D3D12, the device's name, driver, date and location). Every refresh
//! `Update` reads each adapter's memory usage and temperature, and `ReorderEngineUI` moves named
//! engines to the front of the engine list.
//!
//! Deliberate differences, each for its cost (PLAN.md, phase 4 "Still differs"): an engine's
//! utilization is the sum of the PDH "GPU Engine" utilizations of its processes (`gpu.rs`)
//! instead of DXCore's engine running time (half a million cycles per engine and refresh); the
//! DirectX version is found in a short-lived child process, because creating D3D12 devices
//! loads the display drivers into the process for good (about 20 MB and 1 million cycles a
//! second here); the temperatures are read only while the Performance page shows, on an adapter
//! handle kept open; the device properties come from the configuration manager, not SetupAPI.

use serde::Serialize;
use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use tm_sys::dxcore::{self as dx, Adapter1, MemoryQueryInput, MemoryUsage};
use windows::core::{w, GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Devices::Properties::*;
use windows::Win32::Foundation::{DEVPROPKEY, FILETIME, SYSTEMTIME};
use windows::Win32::Globalization::{GetDateFormatW, DATE_SHORTDATE};
use windows::Win32::Graphics::DXCore::*;
use windows::Win32::System::Time::FileTimeToSystemTime;

/// One engine as the view lists it: DXCore's engine index, its name as DXCore gives it (an
/// empty one becomes "Engine"; the per-process engine column uses this one) and as
/// `GetAdapterList` gives it to the view (a name seen before on the adapter gets " 2", " 3"...).
#[derive(Clone, Debug, Default, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct GpuEngine {
    pub id: u32,
    pub raw_name: String,
    pub name: String,
    /// Utilization this refresh, 0-100.
    pub utilization: f64,
}

/// A physical adapter (`ATM_GPU_DATA` as `WdcGpuMonitor::GetAdapterList` fills it).
#[derive(Clone, Debug, Default, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct GpuAdapter {
    pub luid: u64,
    /// Physical adapter index within the LUID.
    pub phys: u32,
    /// Set for an adapter with more than one physical adapter (`GpuAdapter+0x28`): named
    /// "GPU %d (Link %d)".
    pub link: Option<u32>,
    /// "GPU n": counted per hardware type over the visible adapters in list order
    /// (`ReassignDisplayIds`).
    pub display_id: u32,
    /// `HardwareType`: 0 GPU, 1 NPU or compute accelerator, 2 media accelerator.
    pub hw_type: u32,
    /// `GpuAdapter+0x3c` = 1: an NPU, media accelerator or compute-only adapter (DirectX version
    /// "12 (FL 1.0 : Compute)", device class ComputeAccelerator).
    pub compute_only: bool,
    /// `GpuAdapter+0x23`: D3D11 or D3D12 graphics, D3D12 core compute, generic ML or generic
    /// media; the DirectX version row needs it.
    pub graphics: bool,
    pub integrated: bool,
    pub vendor_id: u32,
    pub name: String,
    pub driver_version: String,
    pub driver_date: String,
    /// "12 (FL 12.1)"; empty until known (or when D3D12 cannot use the adapter).
    pub dx_version: String,
    pub location: String,
    pub dedicated_adapter: u64,
    pub dedicated_system: u64,
    pub shared_system: u64,
    /// `FillAdapterProperties`: the dedicated memory rounded up to a step of a power of two near a
    /// tenth of it (at most 512 MB), less the dedicated memory.
    pub hw_reserved: u64,
    /// Engines in the view's order.
    pub engines: Vec<GpuEngine>,
    /// Busiest engine this refresh (`GetAggregatedEngineUtilization`, 0-100).
    pub utilization: f64,
    /// Resident bytes of the dedicated and shared segments (`AdapterMemoryUsageBytes`).
    pub dedicated_used: u64,
    pub shared_used: u64,
    /// Degrees Celsius, 0 when unknown (shown as "N/A").
    pub temperature: u32,
}

impl GpuAdapter {
    /// `GetDedicatedVideoMemoryCap`: dedicated adapter and system memory plus the hardware
    /// reserved part; 0 for an integrated GPU that uses no dedicated memory.
    pub fn dedicated_cap(&self) -> u64 {
        if self.integrated && self.dedicated_used == 0 && self.hw_type == 0 {
            0
        } else {
            self.dedicated_adapter + self.dedicated_system + self.hw_reserved
        }
    }

    /// One key for the adapter's data (the original's `UNIQUE_DATATYPE` holds LUID and
    /// physical index).
    pub fn key(&self) -> u64 {
        self.luid ^ ((self.phys as u64) << 56)
    }
}

struct EngineState {
    id: u32,
    raw_name: String,
}

struct AdapterState {
    dx: IDXCoreAdapter,
    info: GpuAdapter,
    hardware: bool,
    engines: Vec<EngineState>,
    /// The adapter opened for its temperature, once it is asked for.
    kmt: Option<tm_sys::dxcore::KmtAdapter>,
    temperature_read: bool,
}

/// Engine utilization sums per (LUID, physical adapter, engine), from `gpu.rs`.
pub type EngineSums = HashMap<(u64, u32, u32), f64>;

pub struct GpuMonitor {
    factory: IDXCoreAdapterFactory,
    lists: Vec<Option<(IDXCoreAdapterList, u32)>>,
    stale: Arc<AtomicBool>,
    adapters: Vec<AdapterState>,
    /// `GetAdapterList`'s list: (LUID, physical index) in display order.
    order: Vec<(u64, u32)>,
    /// Feature 60690776: "Neural" joins the engines moved to the front.
    neural_first: bool,
    /// Feature 56966776: NPUs and media accelerators are named by their hardware type.
    npu_feature: bool,
    /// The child process finding the DirectX versions, and the adapters waiting for it (it
    /// starts at the second refresh, after the window's start-up).
    probe: Option<std::process::Child>,
    pending: Vec<u64>,
    samples: u64,
}

unsafe impl Send for GpuMonitor {}

const ATTRIBUTES: [GUID; 5] = [dx::HARDWARE_TYPE_GPU, dx::HARDWARE_TYPE_NPU, dx::HARDWARE_TYPE_COMPUTE_ACCELERATOR, dx::HARDWARE_TYPE_MEDIA_ACCELERATOR, dx::D3D12_CORE_COMPUTE];

/// Whether the temperatures are read each refresh: the shell turns it off while no page shows
/// them (the Performance page is the only one). With a display driver loaded in the process, as
/// it is for the window's rendering, the driver takes 4-5 million cycles a refresh for the RTX's
/// temperature; each adapter's is still read once at the start.
static TEMPERATURES_WANTED: AtomicBool = AtomicBool::new(true);

pub fn set_temperatures_wanted(on: bool) {
    TEMPERATURES_WANTED.store(on, Ordering::Relaxed);
}

/// The executable that answers `--dx-versions` (taskman.exe sets itself); without one the
/// versions are found in this process.
static DX_PROBE_EXE: OnceLock<PathBuf> = OnceLock::new();

pub fn set_dx_probe_exe(exe: PathBuf) {
    let _ = DX_PROBE_EXE.set(exe);
}

/// `--dx-versions <luid>...`: prints "<luid> <version>" per adapter and returns the exit code.
pub fn dx_versions_main(luids: &[String]) -> i32 {
    for l in luids {
        if let Ok(luid) = u64::from_str_radix(l, 16) {
            println!("{luid:x} {}", d3d12_version(luid).unwrap_or_default());
        }
    }
    0
}

unsafe extern "system" fn on_stale(_kind: DXCoreNotificationType, _object: windows::core::Ref<windows::core::IUnknown>, ctx: *const core::ffi::c_void) {
    if !ctx.is_null() {
        (*(ctx as *const AtomicBool)).store(true, Ordering::Release);
    }
}

impl Drop for GpuMonitor {
    fn drop(&mut self) {
        for (_, cookie) in self.lists.iter().flatten() {
            unsafe {
                let _ = self.factory.UnregisterEventNotification(*cookie);
            }
        }
        if let Some(c) = self.probe.as_mut() {
            let _ = c.kill();
        }
    }
}

impl GpuMonitor {
    /// `DXCoreGpuAdapterFactory::Init`: the factory, and the adapters (`CreateAdapters`).
    pub fn new(npu_feature: bool) -> Option<Self> {
        let factory: IDXCoreAdapterFactory = unsafe { DXCoreCreateAdapterFactory().ok()? };
        let neural_first = tm_sys::feature::configured_state(60690776) == tm_sys::feature::ConfiguredState::Enabled;
        let mut m = GpuMonitor {
            factory,
            lists: (0..ATTRIBUTES.len()).map(|_| None).collect(),
            stale: Arc::new(AtomicBool::new(false)),
            adapters: Vec::new(),
            order: Vec::new(),
            neural_first,
            npu_feature,
            probe: None,
            pending: Vec::new(),
            samples: 0,
        };
        m.create_adapters(false);
        Some(m)
    }

    /// `CreateAdapters(refresh)`: for each attribute (only the stale lists when refreshing) a
    /// new adapter list, sorted by the Hardware preference and registered for staleness; every
    /// adapter of a LUID not seen yet becomes one adapter per physical adapter.
    fn create_adapters(&mut self, refresh: bool) {
        let first_new = self.adapters.len();
        for (k, attr) in ATTRIBUTES.iter().enumerate() {
            if refresh {
                match &self.lists[k] {
                    Some((l, cookie)) if unsafe { l.IsStale() } => unsafe {
                        let _ = self.factory.UnregisterEventNotification(*cookie);
                    },
                    Some(_) => continue,
                    None => {}
                }
            }
            self.lists[k] = None;
            let Ok(list) = (unsafe { self.factory.CreateAdapterList::<IDXCoreAdapterList>(&[*attr]) }) else { continue };
            unsafe {
                let _ = list.Sort(&[Hardware]);
            }
            let cookie = unsafe { self.factory.RegisterEventNotification(&list, AdapterListStale, Some(on_stale), Some(Arc::as_ptr(&self.stale) as *const _)).unwrap_or(0) };
            for i in 0..unsafe { list.GetAdapterCount() } {
                let Ok(a) = (unsafe { list.GetAdapter::<IDXCoreAdapter>(i) }) else { continue };
                let Some(luid) = dx::get_property::<u64>(&a, InstanceLuid) else { continue };
                if self.adapters.iter().any(|s| s.info.luid == luid) {
                    continue;
                }
                let Some(phys_count) = dx::get_property::<u32>(&a, dx::PHYSICAL_ADAPTER_COUNT) else { continue };
                let a1 = Adapter1::from(&a);
                for phys in 0..phys_count {
                    let Some(count) = a1.as_ref().and_then(|x| x.engine_count(phys)) else { continue };
                    let engines = (0..count)
                        .filter_map(|e| {
                            let name = a1.as_ref()?.engine_name(phys, e)?;
                            Some(EngineState { id: e, raw_name: if name.is_empty() { "Engine".into() } else { name } })
                        })
                        .collect();
                    let mut info = fill_adapter_properties(&a, luid, phys);
                    info.link = (phys_count > 1).then_some(phys);
                    let hardware = dx::get_property::<u8>(&a, IsHardware).unwrap_or(0) != 0;
                    self.adapters.push(AdapterState { dx: a.clone(), info, hardware, engines, kmt: None, temperature_read: false });
                }
            }
            self.lists[k] = Some((list, cookie));
        }
        self.reassign_display_ids();
        self.find_dx_versions(first_new);
    }

    /// The DirectX versions of the new adapters (`FillAdapterProperties`'s D3D12 part).
    fn find_dx_versions(&mut self, first: usize) {
        let luids: Vec<u64> = self.adapters[first..].iter().filter(|s| !s.info.compute_only && s.hardware).map(|s| s.info.luid).collect();
        if luids.is_empty() {
            return;
        }
        if DX_PROBE_EXE.get().is_some() {
            self.pending.extend(luids);
        } else {
            for s in self.adapters[first..].iter_mut().filter(|s| luids.contains(&s.info.luid)) {
                s.info.dx_version = d3d12_version(s.info.luid).unwrap_or_default();
            }
        }
    }

    /// Starts the child for the adapters waiting for their DirectX version.
    fn start_probe(&mut self) {
        let Some(exe) = DX_PROBE_EXE.get() else { return };
        if self.probe.is_some() || self.pending.is_empty() {
            return;
        }
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        self.probe = std::process::Command::new(exe)
            .arg("--dx-versions")
            .args(self.pending.drain(..).map(|l| format!("{l:x}")))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .ok();
    }

    /// The child's answer, once it has exited.
    fn collect_dx_versions(&mut self) {
        let Some(c) = self.probe.as_mut() else { return };
        if !matches!(c.try_wait(), Ok(Some(_))) {
            return;
        }
        let mut out = String::new();
        if let Some(mut so) = c.stdout.take() {
            let _ = so.read_to_string(&mut out);
        }
        self.probe = None;
        for line in out.lines() {
            let Some((l, v)) = line.split_once(' ') else { continue };
            let Ok(luid) = u64::from_str_radix(l, 16) else { continue };
            for s in self.adapters.iter_mut().filter(|s| s.info.luid == luid) {
                s.info.dx_version = v.to_string();
            }
        }
    }

    /// `ReassignDisplayIds`: per hardware type, the visible adapters numbered in list order.
    fn reassign_display_ids(&mut self) {
        let mut next = [0u32; 3];
        for s in self.adapters.iter_mut().filter(|s| s.hardware) {
            let t = (s.info.hw_type as usize).min(2);
            s.info.display_id = next[t];
            next[t] += 1;
        }
    }

    /// The per-process engine column's text for a PDH engine instance ("GPU 0 - 3D",
    /// `GetAdapterEngineNameForProcess`: the display name and DXCore's engine name). With
    /// feature 56966776 the display name is the hardware type's ("NPU 0 - Compute"); an adapter
    /// with several physical adapters is "GPU %d (Link %d)" whatever its type.
    pub fn engine_label(&self, luid: u64, phys: u32, eng: u32) -> Option<String> {
        let s = self.adapters.iter().find(|s| s.info.luid == luid && s.info.phys == phys)?;
        let e = s.engines.iter().find(|e| e.id == eng)?;
        let gpu = match s.info.link {
            Some(l) => format!("GPU {} (Link {l})", s.info.display_id),
            None => format!("{} {}", if self.npu_feature { type_prefix(s.info.hw_type) } else { "GPU" }, s.info.display_id),
        };
        Some(format!("{gpu} - {}", e.raw_name))
    }

    /// An adapter's hardware type by LUID (`GpuAdapter+0x24`).
    pub fn hw_type(&self, luid: u64) -> Option<u32> {
        self.adapters.iter().find(|s| s.info.luid == luid).map(|s| s.info.hw_type)
    }

    /// One refresh (`DXCoreGpuAdapterFactory::Update`, `ReorderEngineUI`, `WdcGpuMonitor::Query`
    /// and `GetAdapterList`): the visible adapters in display order.
    pub fn sample(&mut self, sums: &EngineSums) -> Vec<GpuAdapter> {
        if self.stale.swap(false, Ordering::AcqRel) {
            self.create_adapters(true);
        }
        self.samples += 1;
        self.collect_dx_versions();
        if self.samples >= 2 {
            self.start_probe();
        }
        // AdapterNoLongerValid (`RemoveAdapter`): the adapter leaves the list.
        let before = self.adapters.len();
        self.adapters.retain(|s| unsafe { s.dx.IsValid() });
        if self.adapters.len() != before {
            self.reassign_display_ids();
        }
        for s in self.adapters.iter_mut() {
            if !update_adapter(s) {
                // A failed memory query ends the refresh for every adapter after it.
                break;
            }
        }
        for s in self.adapters.iter_mut() {
            reorder_engines(&mut s.engines, self.neural_first);
            // WdcGpuMonitor::UpdateHistory: each engine's utilization and the busiest engine.
            let list: Vec<(u32, String, f64)> = s.engines.iter().map(|e| (e.id, e.raw_name.clone(), sums.get(&(s.info.luid, s.info.phys, e.id)).copied().unwrap_or(0.0).clamp(0.0, 100.0))).collect();
            s.info.utilization = list.iter().map(|e| e.2).fold(0.0, f64::max);
            s.info.engines = engine_names(list);
        }
        // GetAdapterList: an adapter joins the list in front of the first one with a display id
        // not smaller than its own, and keeps its place after that.
        let visible: Vec<(u64, u32, u32)> = self.adapters.iter().filter(|s| s.hardware).map(|s| (s.info.luid, s.info.phys, s.info.display_id)).collect();
        self.order.retain(|k| visible.iter().any(|v| (v.0, v.1) == *k));
        for (luid, phys, id) in &visible {
            if self.order.contains(&(*luid, *phys)) {
                continue;
            }
            let at = self.order.iter().position(|k| visible.iter().find(|v| (v.0, v.1) == *k).map(|v| v.2 >= *id).unwrap_or(false)).unwrap_or(self.order.len());
            self.order.insert(at, (*luid, *phys));
        }
        self.order.iter().filter_map(|k| self.adapters.iter().find(|s| (s.info.luid, s.info.phys) == *k)).map(|s| s.info.clone()).collect()
    }
}

/// `DXCoreGpuAdapterFactory::Update` for one adapter: memory usage and temperature. False when
/// the memory query failed, which makes the original stop the refresh. The temperature is
/// DXCore's AdapterTemperatureCelsius read where DXCore reads it, `KMTQAITYPE_ADAPTERPERFDATA`,
/// on an adapter handle kept open: DXCore opens the adapter for every query, about 0.7 million
/// cycles a refresh on the RTX against 0.01 (same values: DXCore's float is the tenths / 10).
fn update_adapter(s: &mut AdapterState) -> bool {
    let a = &s.dx;
    let phys = s.info.phys;
    unsafe {
        if a.IsQueryStateSupported(dx::MEMORY_USAGE_BYTES) {
            let ded: Option<MemoryUsage> = dx::query_state(a, dx::MEMORY_USAGE_BYTES, &MemoryQueryInput { phys, memory_type: 0 });
            let Some(ded) = ded else { return false };
            s.info.dedicated_used = ded.resident;
            let shared: Option<MemoryUsage> = dx::query_state(a, dx::MEMORY_USAGE_BYTES, &MemoryQueryInput { phys, memory_type: 1 });
            let Some(shared) = shared else { return false };
            s.info.shared_used = shared.resident;
        }
        if !TEMPERATURES_WANTED.load(Ordering::Relaxed) && s.temperature_read {
            return true;
        }
        s.temperature_read = true;
        let mut temp = 0u32;
        if a.IsQueryStateSupported(dx::TEMPERATURE_CELSIUS) {
            if s.kmt.is_none() {
                s.kmt = tm_sys::dxcore::KmtAdapter::open(s.info.luid);
            }
            // (int)(float) of the degrees: the tenths / 10.
            temp = s.kmt.as_ref().and_then(|k| k.temperature(phys)).map(|t| t / 10).unwrap_or(0);
        }
        // GetAdapterList: AMD adapters report hundredths.
        if temp > 999 && s.info.vendor_id == 0x1002 {
            temp /= 100;
        }
        s.info.temperature = temp;
    }
    true
}

/// "GPU %d" (41007), "NPU %d" (45002), "Media %d" (45013) without the number: the map at
/// 0x14053c6d0 (and its copy in `GetAdapterEngineNameForProcess`), by hardware type.
fn type_prefix(hw_type: u32) -> &'static str {
    match hw_type {
        1 => "NPU",
        2 => "Media",
        _ => "GPU",
    }
}

/// The engine names `ReorderEngineUI` moves to the front, in the order it moves them (each to
/// the front, so the last ends up first): indices into the name table at 0x1402d1c00, or with
/// feature 60690776 into the one at 0x1402d1c40, which adds "Neural".
const NAMES: [&str; 10] = ["3D", "Video Decode", "Video Encode", "Copy", "Video Processing", "Scene Assembly", "Legacy Overlay", "Crypto", "Neural", "VideoDecode"];

fn reorder_engines(engines: &mut Vec<EngineState>, neural_first: bool) {
    let order: &[usize] = if neural_first { &[1, 8, 2, 3, 0] } else { &[1, 2, 3, 0] };
    for &k in order {
        // The original takes the engine of that name with the longest running time; DXCore
        // numbers repeated names ("Copy 1"), so the first one found is the only one.
        if let Some(b) = engines.iter().position(|e| e.raw_name == NAMES[k]) {
            let e = engines.remove(b);
            engines.insert(0, e);
        }
    }
}

/// `GetAdapterList`'s engine names: a name seen before on the adapter gets " " and its count.
fn engine_names(list: Vec<(u32, String, f64)>) -> Vec<GpuEngine> {
    let mut seen: Vec<(String, u32)> = Vec::new();
    list.into_iter()
        .map(|(id, raw, utilization)| {
            let name = match seen.iter_mut().find(|(n, _)| *n == raw) {
                Some((_, c)) => {
                    *c += 1;
                    format!("{raw} {c}")
                }
                None => {
                    seen.push((raw.clone(), 1));
                    raw.clone()
                }
            };
            GpuEngine { id, raw_name: raw, name, utilization }
        })
        .collect()
}

/// `GpuAdapter::FillAdapterProperties` with the LUID and physical index already known.
fn fill_adapter_properties(a: &IDXCoreAdapter, luid: u64, phys: u32) -> GpuAdapter {
    let has = |g: &GUID| unsafe { a.IsAttributeSupported(g) };
    let mut g = GpuAdapter {
        luid,
        phys,
        dedicated_adapter: dx::get_property(a, DedicatedAdapterMemory).unwrap_or(0),
        dedicated_system: dx::get_property(a, DedicatedSystemMemory).unwrap_or(0),
        shared_system: dx::get_property(a, SharedSystemMemory).unwrap_or(0),
        integrated: dx::get_property::<u8>(a, IsIntegrated).unwrap_or(0) != 0,
        // DXGI_ADAPTER_DESC.VendorId in the original; DXCore's hardware id carries the same.
        vendor_id: dx::get_property::<[u32; 4]>(a, HardwareID).map(|h| h[0]).unwrap_or(0),
        ..Default::default()
    };
    g.compute_only = has(&dx::HARDWARE_TYPE_NPU)
        || has(&dx::HARDWARE_TYPE_MEDIA_ACCELERATOR)
        || (has(&dx::D3D12_CORE_COMPUTE) && !has(&dx::D3D12_GRAPHICS))
        || (has(&dx::D3D12_GENERIC_ML) && !has(&dx::D3D12_GRAPHICS));
    g.graphics = [dx::D3D11_GRAPHICS, dx::D3D12_GRAPHICS, dx::D3D12_CORE_COMPUTE, dx::D3D12_GENERIC_ML, dx::D3D12_GENERIC_MEDIA].iter().any(has);
    g.hw_type = if has(&dx::HARDWARE_TYPE_NPU) || has(&dx::HARDWARE_TYPE_COMPUTE_ACCELERATOR) {
        1
    } else if has(&dx::HARDWARE_TYPE_MEDIA_ACCELERATOR) {
        2
    } else {
        0
    };
    // Hardware reserved memory, computed while the dedicated usage is still 0.
    g.hw_reserved = hw_reserved(g.dedicated_cap());
    if g.compute_only {
        // "%s (FL %s)" with "12" and string 41064 (tm-data has no string table: its text).
        g.dx_version = "12 (FL 1.0 : Compute)".into();
    }
    device_properties(&mut g);
    g
}

/// The cap rounded up to a multiple of the power of two at or above a tenth of it (at most
/// 512 MB), less the cap.
fn hw_reserved(cap: u64) -> u64 {
    let tenth = cap / 10;
    if tenth == 0 {
        return 0;
    }
    let step = tenth.next_power_of_two().min(0x2000_0000);
    cap.div_ceil(step) * step - cap
}

/// The DirectX version as `FillAdapterProperties` finds it: "12" when a D3D12 device can be made
/// at feature level 11_0, then the highest feature level D3D12 accepts: "12 (FL 12.1)". d3d12.dll
/// is loaded here rather than imported, so that the main process never maps it.
fn d3d12_version(luid: u64) -> Option<String> {
    use windows::core::{Interface, HRESULT};
    use windows::Win32::Foundation::LUID;
    use windows::Win32::Graphics::Direct3D::*;
    use windows::Win32::Graphics::Direct3D12::ID3D12Device;
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, IDXGIAdapter, IDXGIFactory4, DXGI_CREATE_FACTORY_FLAGS};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    type CreateDevice = unsafe extern "system" fn(*mut core::ffi::c_void, D3D_FEATURE_LEVEL, *const GUID, *mut *mut core::ffi::c_void) -> HRESULT;
    const LEVELS: [(D3D_FEATURE_LEVEL, &str); 10] = [
        (D3D_FEATURE_LEVEL_12_2, "12.2"),
        (D3D_FEATURE_LEVEL_12_1, "12.1"),
        (D3D_FEATURE_LEVEL_12_0, "12.0"),
        (D3D_FEATURE_LEVEL_11_1, "11.1"),
        (D3D_FEATURE_LEVEL_11_0, "11.0"),
        (D3D_FEATURE_LEVEL_10_1, "10.1"),
        (D3D_FEATURE_LEVEL_10_0, "10.0"),
        (D3D_FEATURE_LEVEL_9_3, "9.3"),
        (D3D_FEATURE_LEVEL_9_2, "9.2"),
        (D3D_FEATURE_LEVEL_9_1, "9.1"),
    ];
    unsafe {
        let lib = LoadLibraryW(w!("d3d12.dll")).ok()?;
        let create: CreateDevice = std::mem::transmute(GetProcAddress(lib, windows::core::s!("D3D12CreateDevice"))?);
        let f = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        let adapter = f.EnumAdapterByLuid::<IDXGIAdapter>(LUID { LowPart: luid as u32, HighPart: (luid >> 32) as i32 }).ok()?;
        let mut major: Option<&str> = None;
        let mut dev = std::ptr::null_mut();
        if create(adapter.as_raw(), D3D_FEATURE_LEVEL_11_0, &ID3D12Device::IID, &mut dev).is_ok() && !dev.is_null() {
            major = Some("12");
            drop(ID3D12Device::from_raw(dev));
        }
        for (fl, s) in LEVELS {
            if create(adapter.as_raw(), fl, &ID3D12Device::IID, std::ptr::null_mut()).is_ok() {
                return Some(format!("{} (FL {s})", major.unwrap_or("11")));
            }
        }
        None
    }
}

/// The adapter's device among the present devices of its class (Display, or
/// ComputeAccelerator for compute-only adapters) with the same DEVPKEY_Gpu_Luid and
/// DEVPKEY_Gpu_PhysicalAdapterIndex: its name, driver version, driver date (the user locale's
/// short date) and location. The original enumerates the class with SetupAPI
/// (`SetupDiGetClassDevsW(PRESENT | PROFILE)`); the configuration manager gives the same devices
/// and properties without loading SetupAPI (about 150 KB of private memory here).
fn device_properties(g: &mut GpuAdapter) {
    const GPU_LUID: DEVPROPKEY = DEVPROPKEY { fmtid: GUID::from_u128(0x60b193cb_5276_4d0f_96fc_f173abad3ec6), pid: 2 };
    const GPU_PHYS: DEVPROPKEY = DEVPROPKEY { fmtid: GUID::from_u128(0x60b193cb_5276_4d0f_96fc_f173abad3ec6), pid: 3 };
    let class = if g.compute_only { w!("{f01a9d53-3ff6-48d2-9f97-c8a7004be10c}") } else { w!("{4d36e968-e325-11ce-bfc1-08002be10318}") };
    let flags = CM_GETIDLIST_FILTER_CLASS | CM_GETIDLIST_FILTER_PRESENT;
    unsafe {
        let mut len = 0u32;
        if CM_Get_Device_ID_List_SizeW(&mut len, class, flags) != CR_SUCCESS || len < 2 {
            return;
        }
        let mut ids = vec![0u16; len as usize];
        if CM_Get_Device_ID_ListW(class, &mut ids, flags) != CR_SUCCESS {
            return;
        }
        let prop = |node: u32, key: &DEVPROPKEY| -> Option<Vec<u8>> {
            let mut t = DEVPROPTYPE::default();
            let mut size = 0u32;
            let _ = CM_Get_DevNode_PropertyW(node, key, &mut t, None, &mut size, 0);
            if size == 0 {
                return None;
            }
            let mut buf = vec![0u8; size as usize];
            (CM_Get_DevNode_PropertyW(node, key, &mut t, Some(buf.as_mut_ptr()), &mut size, 0) == CR_SUCCESS).then_some(buf)
        };
        let text = |b: Vec<u8>| {
            let w: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
            String::from_utf16_lossy(&w)
        };
        for id in ids.split(|&c| c == 0).filter(|i| !i.is_empty()) {
            let mut z = id.to_vec();
            z.push(0);
            let mut node = 0u32;
            if CM_Locate_DevNodeW(&mut node, PCWSTR(z.as_ptr()), CM_LOCATE_DEVNODE_NORMAL) != CR_SUCCESS {
                continue;
            }
            let Some(l) = prop(node, &GPU_LUID).filter(|b| b.len() >= 8) else { continue };
            if u64::from_le_bytes(l[..8].try_into().unwrap()) != g.luid {
                continue;
            }
            let Some(p) = prop(node, &GPU_PHYS).filter(|b| b.len() >= 4) else { continue };
            if u32::from_le_bytes(p[..4].try_into().unwrap()) != g.phys {
                continue;
            }
            if let Some(b) = prop(node, &DEVPKEY_NAME) {
                g.name = text(b);
            }
            if let Some(b) = prop(node, &DEVPKEY_Device_DriverVersion) {
                g.driver_version = text(b);
            }
            if let Some(b) = prop(node, &DEVPKEY_Device_DriverDate).filter(|b| b.len() >= 8) {
                let ft = FILETIME { dwLowDateTime: u32::from_le_bytes(b[..4].try_into().unwrap()), dwHighDateTime: u32::from_le_bytes(b[4..8].try_into().unwrap()) };
                let mut st = SYSTEMTIME::default();
                if FileTimeToSystemTime(&ft, &mut st).is_ok() {
                    let mut buf = [0u16; 64];
                    let n = GetDateFormatW(0x400, DATE_SHORTDATE.0, Some(&st), PCWSTR::null(), Some(&mut buf));
                    if n > 0 {
                        g.driver_date = String::from_utf16_lossy(&buf[..n as usize - 1]);
                    }
                }
            }
            if let Some(b) = prop(node, &DEVPKEY_Device_LocationInfo) {
                g.location = text(b);
            }
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardware_reserved() {
        // The real app: "334 MB" and a 16.0 GB dedicated memory chart for 16829644800 bytes.
        let g = GpuAdapter { dedicated_adapter: 16829644800, hw_reserved: hw_reserved(16829644800), ..Default::default() };
        assert_eq!(g.hw_reserved, 350224384);
        assert_eq!(g.dedicated_cap(), 16 << 30);
        assert_eq!(hw_reserved(0), 0);
    }

    #[test]
    fn engine_order() {
        let mk = |names: &[&str]| names.iter().enumerate().map(|(i, n)| EngineState { id: i as u32, raw_name: n.to_string() }).collect::<Vec<_>>();
        let names = |v: &[EngineState]| v.iter().take(4).map(|e| e.raw_name.clone()).collect::<Vec<_>>();
        let mut nv = mk(&["3D", "Video Decode", "Copy", "Copy 1", "Security", "Video Encode", "OFA_0"]);
        reorder_engines(&mut nv, true);
        assert_eq!(names(&nv), ["3D", "Copy", "Video Encode", "Video Decode"]);
        let mut intel = mk(&["3D", "Video Decode", "Copy", "Video Processing", "Video Decode 1"]);
        reorder_engines(&mut intel, false);
        assert_eq!(names(&intel), ["3D", "Copy", "Video Decode", "Video Processing"]);
        let e = engine_names(vec![(0, "Engine".into(), 0.0), (1, "Engine".into(), 0.0), (2, "Engine".into(), 0.0)]);
        assert_eq!(e.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["Engine", "Engine 2", "Engine 3"]);
    }

    #[test]
    #[ignore]
    fn probe() {
        let t0 = std::time::Instant::now();
        let mut m = GpuMonitor::new(false).unwrap();
        println!("init {:?}", t0.elapsed());
        let v = m.sample(&EngineSums::new());
        for g in &v {
            println!("{} {} {:?} {} {} {:?} {} vendor {:x} cap {} hwres {} used {}/{} temp {}", g.display_id, g.name, g.link, g.driver_version, g.driver_date, g.dx_version, g.location, g.vendor_id, g.dedicated_cap(), g.hw_reserved, g.dedicated_used, g.shared_used, g.temperature);
            println!("  {:?}", g.engines.iter().map(|e| (e.id, e.name.as_str())).collect::<Vec<_>>());
        }
    }
}
