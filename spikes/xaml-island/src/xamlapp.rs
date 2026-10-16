//! Custom `Windows.UI.Xaml.Application` that also implements `IXamlMetadataProvider`.
//!
//! WinRT composition (aggregation): we create an outer COM object and pass it as `baseInterface`
//! to `IApplicationFactory::CreateInstance`. The framework returns the non-delegating inner
//! object; the outer forwards every QueryInterface it doesn't answer itself to that inner object.
//! windows-rs `#[implement]` has no aggregation support (its QueryInterface returns
//! E_NOINTERFACE for unknown IIDs), so the outer is written by hand: a single vtable that is
//! `IXamlMetadataProvider` (which starts with IInspectable, which starts with IUnknown).

use crate::bindings::Microsoft::UI::Xaml::XamlTypeInfo::XamlControlsXamlMetaDataProvider;
use crate::bindings::Windows::UI::Xaml::Application;
use crate::bindings::Windows::UI::Xaml::IApplicationFactory;
use crate::bindings::Windows::UI::Xaml::Interop::TypeName;
use crate::bindings::Windows::UI::Xaml::Markup::{
    IXamlMetadataProvider, IXamlMetadataProvider_Vtbl, XmlnsDefinition,
};
use crate::log;
use core::ffi::c_void;
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicU32, Ordering};
use windows_core::{
    IInspectable, IInspectable_Vtbl, IUnknown, IUnknown_Vtbl, Interface, GUID, HRESULT, HSTRING,
};

const E_NOINTERFACE: HRESULT = HRESULT(0x80004002u32 as i32);
const S_OK: HRESULT = HRESULT(0);

#[repr(C)]
struct Outer {
    vtbl: *const IXamlMetadataProvider_Vtbl,
    refs: AtomicU32,
    /// Non-delegating IInspectable of the base Application. Owned reference.
    inner: *mut c_void,
    provider: IXamlMetadataProvider,
    log_lookups: bool,
}

static VTBL: IXamlMetadataProvider_Vtbl = IXamlMetadataProvider_Vtbl {
    base__: IInspectable_Vtbl {
        base: IUnknown_Vtbl {
            QueryInterface: query_interface,
            AddRef: add_ref,
            Release: release,
        },
        GetIids: get_iids,
        GetRuntimeClassName: get_runtime_class_name,
        GetTrustLevel: get_trust_level,
    },
    GetXamlType: get_xaml_type,
    GetXamlTypeByFullName: get_xaml_type_by_full_name,
    GetXmlnsDefinitions: get_xmlns_definitions,
};

unsafe extern "system" fn query_interface(
    this: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    unsafe {
        let outer = &*(this as *const Outer);
        let iid = *iid;
        if iid == IUnknown::IID || iid == IInspectable::IID || iid == IXamlMetadataProvider::IID {
            add_ref(this);
            *out = this;
            return S_OK;
        }
        if outer.inner.is_null() {
            *out = std::ptr::null_mut();
            return E_NOINTERFACE;
        }
        let inner_vtbl = *(outer.inner as *const *const IUnknown_Vtbl);
        ((*inner_vtbl).QueryInterface)(outer.inner, &iid, out)
    }
}

unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
    unsafe { (*(this as *const Outer)).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn release(this: *mut c_void) -> u32 {
    unsafe {
        let n = (*(this as *const Outer)).refs.fetch_sub(1, Ordering::Release) - 1;
        if n == 0 {
            let outer = Box::from_raw(this as *mut Outer);
            if !outer.inner.is_null() {
                let inner_vtbl = *(outer.inner as *const *const IUnknown_Vtbl);
                ((*inner_vtbl).Release)(outer.inner);
            }
        }
        n
    }
}

unsafe extern "system" fn get_iids(
    _this: *mut c_void,
    count: *mut u32,
    values: *mut *mut GUID,
) -> HRESULT {
    unsafe {
        *count = 0;
        *values = std::ptr::null_mut();
    }
    S_OK
}

unsafe extern "system" fn get_runtime_class_name(
    _this: *mut c_void,
    value: *mut *mut c_void,
) -> HRESULT {
    let name = HSTRING::from("TaskmanSpike.XamlApp");
    unsafe { *value = std::mem::transmute::<HSTRING, *mut c_void>(name) };
    S_OK
}

unsafe extern "system" fn get_trust_level(_this: *mut c_void, value: *mut i32) -> HRESULT {
    unsafe { *value = 0 }; // BaseTrust
    S_OK
}

unsafe extern "system" fn get_xaml_type(
    this: *mut c_void,
    type_name: MaybeUninit<TypeName>,
    result: *mut *mut c_void,
) -> HRESULT {
    unsafe {
        let outer = &*(this as *const Outer);
        let p = &outer.provider;
        let name = if outer.log_lookups {
            (*type_name.as_ptr()).Name.to_string()
        } else {
            String::new()
        };
        let hr = (p.vtable().GetXamlType)(p.as_raw(), type_name, result);
        if outer.log_lookups {
            log!(
                "GetXamlType({}) -> {:?} found={}",
                name,
                hr,
                !(*result).is_null()
            );
        }
        hr
    }
}

unsafe extern "system" fn get_xaml_type_by_full_name(
    this: *mut c_void,
    full_name: *mut c_void,
    result: *mut *mut c_void,
) -> HRESULT {
    unsafe {
        let outer = &*(this as *const Outer);
        let p = &outer.provider;
        let hr = (p.vtable().GetXamlTypeByFullName)(p.as_raw(), full_name, result);
        if outer.log_lookups {
            let name: &HSTRING = std::mem::transmute(&full_name);
            log!(
                "GetXamlTypeByFullName({}) -> {:?} found={}",
                name,
                hr,
                !(*result).is_null()
            );
        }
        hr
    }
}

unsafe extern "system" fn get_xmlns_definitions(
    this: *mut c_void,
    size: *mut u32,
    result: *mut *mut MaybeUninit<XmlnsDefinition>,
) -> HRESULT {
    unsafe {
        let outer = &*(this as *const Outer);
        let p = &outer.provider;
        (p.vtable().GetXmlnsDefinitions)(p.as_raw(), size, result)
    }
}

/// Creates the aggregated Application. The returned value is the delegating `Application`
/// interface on the inner object; it keeps the outer alive.
pub fn create_app(log_lookups: bool) -> windows_core::Result<Application> {
    let provider: IXamlMetadataProvider = XamlControlsXamlMetaDataProvider::new()?.cast()?;
    log!("XamlControlsXamlMetaDataProvider activated");

    let factory = windows_core::factory::<Application, IApplicationFactory>()?;
    let outer = Box::into_raw(Box::new(Outer {
        vtbl: &VTBL,
        refs: AtomicU32::new(1),
        inner: std::ptr::null_mut(),
        provider,
        log_lookups,
    }));

    let mut inner: *mut c_void = std::ptr::null_mut();
    let mut instance: *mut c_void = std::ptr::null_mut();
    unsafe {
        let hr = (factory.vtable().CreateInstance)(
            factory.as_raw(),
            outer as *mut c_void,
            &mut inner,
            &mut instance,
        );
        if hr.is_err() {
            drop(Box::from_raw(outer));
            return Err(hr.into());
        }
        (*outer).inner = inner;
        // `instance` holds a reference on the outer (delegating AddRef); the outer's own
        // initial reference is intentionally kept for the life of the process.
        Ok(Application::from_raw(instance))
    }
}
