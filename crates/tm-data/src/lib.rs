//! Data collection for the Task Manager clone: collectors for every row of PLAN.md's data
//! source table, a sampling thread driven by the refresh rate, and immutable snapshots.

pub mod apphistory;
pub mod appname;
pub mod collector;
pub mod cpu;
pub mod cpuinfo;
pub mod disk;
pub mod diskinfo;
pub mod features;
pub mod gpu;
pub mod gpuinfo;
pub mod memory;
pub mod netadapter;
pub mod network;
pub mod procinfo;
pub mod sampler;
pub mod services;
pub mod sessions;
pub mod startup;
pub mod snapshot;
pub mod windows;

pub use collector::{Collector, Options};
pub use features::Features;
pub use sampler::Sampler;
pub use snapshot::{Process, Snapshot};
