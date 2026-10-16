//! WIL feature configuration (`RtlQueryFeatureConfiguration`).
//!
//! A WIL feature is on when its configured state is Enabled, or Default with the binary's
//! default being on, and every feature it depends on is on. The dependency lists and
//! defaults below were read from `GetCurrentFeatureEnabledState` in
//! `TaskManagerDataLayer.dll` (ev_31ccb4612007c343fe4750fc35e52fb36b6066012a2837fb4885db2995661c51,
//! ev_98518befa84ba1da66f9c9ec82c0e793098440d0a0ba82596eb6ff496af34529).

use crate::nt::{self, nt_success, NtStatus};

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct RtlFeatureConfiguration {
    pub feature_id: u32,
    /// Priority:4, EnabledState:2, IsWexpConfiguration:1, HasSubscriptions:1, Variant:6,
    /// VariantPayloadKind:2.
    pub flags: u32,
    pub variant_payload: u32,
}

impl RtlFeatureConfiguration {
    pub fn priority(&self) -> u32 {
        self.flags & 0xF
    }
    /// 0 Default, 1 Disabled, 2 Enabled.
    pub fn enabled_state(&self) -> u32 {
        (self.flags >> 4) & 3
    }
}

pub const CONFIG_BOOT: u32 = 0;
pub const CONFIG_RUNTIME: u32 = 1;

/// Configured state of one feature id, or the NTSTATUS (for example `STATUS_NOT_FOUND`).
pub fn query(feature_id: u32, kind: u32) -> Result<RtlFeatureConfiguration, NtStatus> {
    let mut cfg = RtlFeatureConfiguration::default();
    let mut stamp = 0u64;
    let st = unsafe { nt::RtlQueryFeatureConfiguration(feature_id, kind, &mut stamp, &mut cfg) };
    if nt_success(st) {
        Ok(cfg)
    } else {
        Err(st)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfiguredState {
    Default,
    Disabled,
    Enabled,
    NotFound,
}

pub fn configured_state(feature_id: u32) -> ConfiguredState {
    match query(feature_id, CONFIG_RUNTIME) {
        Ok(c) => match c.enabled_state() {
            1 => ConfiguredState::Disabled,
            2 => ConfiguredState::Enabled,
            _ => ConfiguredState::Default,
        },
        Err(_) => ConfiguredState::NotFound,
    }
}

const _: () = assert!(core::mem::size_of::<RtlFeatureConfiguration>() == 12);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitfields() {
        let c = RtlFeatureConfiguration { feature_id: 1, flags: 0x19, variant_payload: 0 };
        assert_eq!(c.priority(), 9);
        assert_eq!(c.enabled_state(), 1);
    }

    #[test]
    fn live_query_does_not_crash() {
        // 59416109 is configured on the reference machine; elsewhere it may be absent.
        let _ = configured_state(59416109);
        assert_eq!(configured_state(1), ConfiguredState::NotFound);
    }
}
