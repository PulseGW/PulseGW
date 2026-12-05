//! Plugin trait, factory registry, built-ins, and V2 extension stubs.

mod builtin;
mod context;
mod error;
mod ext;
mod pipeline;
mod registry;
mod trait_plugin;
mod wasm_runtime;

pub use builtin::*;
pub use context::*;
pub use error::*;
pub use ext::*;
pub use pipeline::*;
pub use registry::*;
pub use trait_plugin::*;
pub use wasm_runtime::{resolve_module_path, WasmPlugin, WasmPluginConfig, ALWAYS_REJECT_WAT};
