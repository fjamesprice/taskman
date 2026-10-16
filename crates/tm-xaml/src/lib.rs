//! Windows.UI.Xaml, Microsoft.UI.Xaml (WinUI 2.8) and IDesktopWindowXamlSourceNative bindings,
//! generated at build time (see build.rs). Types from other namespaces are the `windows`
//! crate's own, so values pass between the two without conversion.
#![allow(non_snake_case, non_upper_case_globals, non_camel_case_types, dead_code, clippy::all)]

include!(concat!(env!("OUT_DIR"), "/bindings.rs"));
