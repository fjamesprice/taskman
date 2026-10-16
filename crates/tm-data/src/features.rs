//! WIL feature flags that pick Task Manager's code paths, read once at startup.
//!
//! Effective state = configured state (Enabled, or Default with the binary default on) and
//! every dependency on. Defaults and dependencies were read from the
//! `GetCurrentFeatureEnabledState` instantiations in TaskManagerDataLayer.dll:
//!
//! | Feature | Default | Requires |
//! |---|---|---|
//! | 60078052 (`ffd2ccf986e0427a8b53972dd6b69e04`) | off | |
//! | 57159351 | off | 60078052 |
//! | 59416109 | off | 57159351 |
//! | 62425389 | off | 59416109 |
//! | 62287476 | on | TestUxGate (id not read; treated as on) |
//! | 56966776 | off (Taskmgr.exe, not re-read) | |

use serde::Serialize;
use tm_sys::feature::{configured_state, ConfiguredState};

pub const NEW_CPU_PATH: u32 = 59416109;
pub const SYNTHETIC_PID1: u32 = 57159351;
pub const NPU: u32 = 56966776;
pub const AGGREGATION_PRECEDENCE: u32 = 62425389;
pub const ANCESTRY_WINDOWS: u32 = 60078052; // Feature_ffd2ccf986e0427a8b53972dd6b69e04
pub const ANCESTRY_DETACH: u32 = 62287476;

#[derive(Clone, Copy, Debug, Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct FeatureState {
    pub id: u32,
    pub configured: Configured,
    pub enabled: bool,
}

#[derive(Clone, Copy, Debug, Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct Features {
    pub new_cpu_path: FeatureState,
    pub synthetic_pid1: FeatureState,
    pub npu: FeatureState,
    pub aggregation_precedence: FeatureState,
    pub ancestry_windows: FeatureState,
    pub ancestry_detach: FeatureState,
}

/// Configured state as `RtlQueryFeatureConfiguration` reports it.
#[derive(Clone, Copy, Debug, Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Configured {
    Default,
    Disabled,
    Enabled,
    NotFound,
}

fn label(c: ConfiguredState) -> Configured {
    match c {
        ConfiguredState::Default => Configured::Default,
        ConfiguredState::Disabled => Configured::Disabled,
        ConfiguredState::Enabled => Configured::Enabled,
        ConfiguredState::NotFound => Configured::NotFound,
    }
}

fn own(c: ConfiguredState, default_on: bool) -> bool {
    match c {
        ConfiguredState::Enabled => true,
        ConfiguredState::Disabled => false,
        ConfiguredState::Default | ConfiguredState::NotFound => default_on,
    }
}

impl Features {
    pub fn read() -> Self {
        Self::from_states(|id| configured_state(id))
    }

    /// Builds the effective states from a lookup; used by tests and `--features` overrides.
    pub fn from_states(q: impl Fn(u32) -> ConfiguredState) -> Self {
        let st = |id: u32, def: bool, dep: bool| {
            let c = q(id);
            FeatureState { id, configured: label(c), enabled: own(c, def) && dep }
        };
        let ancestry_windows = st(ANCESTRY_WINDOWS, false, true);
        let synthetic_pid1 = st(SYNTHETIC_PID1, false, ancestry_windows.enabled);
        let new_cpu_path = st(NEW_CPU_PATH, false, synthetic_pid1.enabled);
        let aggregation_precedence = st(AGGREGATION_PRECEDENCE, false, new_cpu_path.enabled);
        let ancestry_detach = st(ANCESTRY_DETACH, true, true);
        let npu = st(NPU, false, true);
        Features { new_cpu_path, synthetic_pid1, npu, aggregation_precedence, ancestry_windows, ancestry_detach }
    }

    /// Applies `id=on|off` overrides (tmcli `--feature`), keeping dependency rules.
    pub fn with_overrides(overrides: &[(u32, bool)]) -> Self {
        Self::from_states(|id| match overrides.iter().find(|(i, _)| *i == id) {
            Some((_, true)) => ConfiguredState::Enabled,
            Some((_, false)) => ConfiguredState::Disabled,
            None => configured_state(id),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dependencies_chain() {
        let f = Features::from_states(|id| if id == NEW_CPU_PATH { ConfiguredState::Enabled } else { ConfiguredState::NotFound });
        // 59416109 alone is not enough: it requires 57159351, which requires 60078052.
        assert!(!f.new_cpu_path.enabled);
        let f = Features::from_states(|_| ConfiguredState::Enabled);
        assert!(f.new_cpu_path.enabled && f.synthetic_pid1.enabled && f.aggregation_precedence.enabled);
        let f = Features::from_states(|_| ConfiguredState::NotFound);
        assert!(f.ancestry_detach.enabled);
        assert!(!f.npu.enabled);
    }
}
