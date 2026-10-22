//! The DXCore calls of `AdapterUtilization::DXCoreGpuAdapterFactory` that the windows crate
//! (0.62) does not cover: the hardware-type attributes, `IDXCoreAdapter1::GetPropertyWithInput`
//! (physical adapter count, engine count and engine names) and the adapter states added with
//! it (memory usage, temperature). Values from the original's calls
//! (`taskmgr-exe.md` section 15, GPU).

use core::ffi::c_void;
use windows::core::{Interface, GUID};
use windows::Win32::Graphics::DXCore::{DXCoreAdapterProperty, DXCoreAdapterState, IDXCoreAdapter};

/// The attribute lists `CreateAdapters` enumerates, in its order (Taskmgr.exe 0x1402ec758,
/// 0x1402ec470, 0x1402ecbe0, 0x1402ec6a0, 0x1402ec388).
pub const HARDWARE_TYPE_GPU: GUID = GUID::from_u128(0xb69eb219_3ded_4464_979f_a00bd4687006);
pub const HARDWARE_TYPE_NPU: GUID = GUID::from_u128(0xd46140c4_add7_451b_9e56_06fe8c3b58ed);
pub const HARDWARE_TYPE_COMPUTE_ACCELERATOR: GUID = GUID::from_u128(0xe0b195da_58ef_4a22_90f1_1f28169cab8d);
pub const HARDWARE_TYPE_MEDIA_ACCELERATOR: GUID = GUID::from_u128(0x66bdb96a_050b_44c7_a4fd_d144ce0ab443);
pub const D3D12_CORE_COMPUTE: GUID = GUID::from_u128(0x248e2800_a793_4724_abaa_23a6de1be090);
pub const D3D12_GRAPHICS: GUID = GUID::from_u128(0x0c9ece4d_2f6e_4f01_8c96_e89e331b47b1);
pub const D3D11_GRAPHICS: GUID = GUID::from_u128(0x8c47866b_7583_450d_f0f0_6bada895af4b);
pub const D3D12_GENERIC_MEDIA: GUID = GUID::from_u128(0x8eb2c848_82f6_4b49_aa87_aecfcf0174c6);
pub const D3D12_GENERIC_ML: GUID = GUID::from_u128(0xb71b0d41_1088_422f_a27c_0250b7d3a988);

/// `DXCoreAdapterProperty` values past the windows crate's list.
pub const PHYSICAL_ADAPTER_COUNT: DXCoreAdapterProperty = DXCoreAdapterProperty(15);
pub const ADAPTER_ENGINE_COUNT: DXCoreAdapterProperty = DXCoreAdapterProperty(16);
pub const ADAPTER_ENGINE_NAME: DXCoreAdapterProperty = DXCoreAdapterProperty(17);

/// `DXCoreAdapterState` values past the windows crate's list.
pub const MEMORY_USAGE_BYTES: DXCoreAdapterState = DXCoreAdapterState(2);
pub const TEMPERATURE_CELSIUS: DXCoreAdapterState = DXCoreAdapterState(6);

/// `IDXCoreAdapter1` {a0783366-cfa3-43be-9d79-55b2da97c63c}: `IDXCoreAdapter` plus
/// `GetPropertyWithInput` (vtable slot 13).
const IID_ADAPTER1: GUID = GUID::from_u128(0xa0783366_cfa3_43be_9d79_55b2da97c63c);

type GetPropertyWithInput = unsafe extern "system" fn(*mut c_void, DXCoreAdapterProperty, usize, *const c_void, usize, *mut c_void) -> windows::core::HRESULT;

/// An adapter's `IDXCoreAdapter1`, for the properties that take an input.
pub struct Adapter1(windows::core::IUnknown);

impl Adapter1 {
    pub fn from(a: &IDXCoreAdapter) -> Option<Self> {
        unsafe {
            let mut p = std::ptr::null_mut();
            a.query(&IID_ADAPTER1, &mut p).ok().ok()?;
            Some(Adapter1(windows::core::IUnknown::from_raw(p)))
        }
    }

    fn get_with_input(&self, prop: DXCoreAdapterProperty, input: &[u8], out: &mut [u8]) -> bool {
        unsafe {
            let raw = self.0.as_raw();
            let vtbl = *(raw as *const *const usize);
            let f: GetPropertyWithInput = std::mem::transmute(*vtbl.add(13));
            f(raw, prop, input.len(), input.as_ptr() as *const c_void, out.len(), out.as_mut_ptr() as *mut c_void).is_ok()
        }
    }

    /// `AdapterEngineCount` of a physical adapter.
    pub fn engine_count(&self, phys: u32) -> Option<u32> {
        let mut out = [0u8; 4];
        self.get_with_input(ADAPTER_ENGINE_COUNT, &phys.to_le_bytes(), &mut out).then(|| u32::from_le_bytes(out))
    }

    /// `AdapterEngineName` as `CreateAdapters` asks for it: a 32-character buffer
    /// (`DXCoreAdapterEngineNameInput`: physical adapter, engine, buffer size, buffer).
    pub fn engine_name(&self, phys: u32, engine: u32) -> Option<String> {
        let mut name = [0u16; 32];
        #[repr(C)]
        struct Input {
            phys: u32,
            engine: u32,
            size: usize,
            buf: *mut u16,
        }
        let input = Input { phys, engine, size: 0x20, buf: name.as_mut_ptr() };
        let bytes = unsafe { std::slice::from_raw_parts(&input as *const Input as *const u8, std::mem::size_of::<Input>()) };
        let mut out = [0u8; 4];
        if !self.get_with_input(ADAPTER_ENGINE_NAME, bytes, &mut out) {
            return None;
        }
        let n = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        Some(String::from_utf16_lossy(&name[..n]))
    }
}

pub fn query_state<I, O: Default>(a: &IDXCoreAdapter, state: DXCoreAdapterState, input: &I) -> Option<O> {
    let mut out = O::default();
    unsafe {
        a.QueryState(state, std::mem::size_of::<I>(), Some(input as *const I as *const c_void), std::mem::size_of::<O>(), &mut out as *mut O as *mut c_void).ok()?;
    }
    Some(out)
}

pub fn get_property<O: Default>(a: &IDXCoreAdapter, prop: DXCoreAdapterProperty) -> Option<O> {
    let mut out = O::default();
    unsafe {
        a.GetProperty(prop, std::mem::size_of::<O>(), &mut out as *mut O as *mut c_void).ok()?;
    }
    Some(out)
}

/// `DXCoreAdapterMemoryUsage` for `MEMORY_USAGE_BYTES` (input physical adapter, memory type
/// 0 dedicated, 1 shared).
#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub struct MemoryUsage {
    pub committed: u64,
    pub resident: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct MemoryQueryInput {
    pub phys: u32,
    pub memory_type: u32,
}

/// An adapter opened through the kernel thunks, for `KMTQAITYPE_ADAPTERPERFDATA`.
pub struct KmtAdapter(u32);

impl KmtAdapter {
    pub fn open(luid: u64) -> Option<Self> {
        use windows::Wdk::Graphics::Direct3D::*;
        use windows::Win32::Foundation::LUID;
        let mut o = D3DKMT_OPENADAPTERFROMLUID { AdapterLuid: LUID { LowPart: luid as u32, HighPart: (luid >> 32) as i32 }, hAdapter: 0 };
        unsafe { D3DKMTOpenAdapterFromLuid(&mut o).is_ok().then_some(KmtAdapter(o.hAdapter)) }
    }

    /// D3DKMT_ADAPTER_PERFDATA.Temperature: tenths of a degree Celsius.
    pub fn temperature(&self, phys: u32) -> Option<u32> {
        use windows::Wdk::Graphics::Direct3D::*;
        let mut d = D3DKMT_ADAPTER_PERFDATA { PhysicalAdapterIndex: phys, ..Default::default() };
        let mut q = D3DKMT_QUERYADAPTERINFO { hAdapter: self.0, Type: KMTQAITYPE_ADAPTERPERFDATA, pPrivateDriverData: &mut d as *mut _ as *mut core::ffi::c_void, PrivateDriverDataSize: std::mem::size_of::<D3DKMT_ADAPTER_PERFDATA>() as u32 };
        unsafe { D3DKMTQueryAdapterInfo(&mut q).is_ok().then_some(d.Temperature) }
    }
}

impl Drop for KmtAdapter {
    fn drop(&mut self) {
        use windows::Wdk::Graphics::Direct3D::*;
        let c = D3DKMT_CLOSEADAPTER { hAdapter: self.0 };
        unsafe {
            let _ = D3DKMTCloseAdapter(&c);
        }
    }
}
