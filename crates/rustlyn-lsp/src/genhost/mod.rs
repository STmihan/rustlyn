//! Out-of-process Roslyn Source Generator host (`rustlyn-genhost`) discovery
//! and supervision.

pub mod discover;
pub mod supervisor;

pub use discover::{AssemblySpec, compute_assembly_stamp, discover_assemblies};
pub use supervisor::{
    DEFAULT_IDLE_TIMEOUT, GenHostClient, GenHostHandle, GenHostLaunch, GenHostResponse,
    STAMP_FILE_NAME, discover_genhost_binary,
};
