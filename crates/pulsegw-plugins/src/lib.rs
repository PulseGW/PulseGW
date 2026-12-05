//! Plugin trait, factory registry, built-ins, and V2 extension runtimes.

mod builtin;
mod catalog;
mod context;
mod error;
mod ext;
mod lua_runtime;
mod pipeline;
mod registry;
mod trait_plugin;
mod wasm_runtime;

pub use builtin::*;
pub use catalog::{builtin_plugin_catalog, builtin_plugin_names, FieldType, PluginField, PluginSchema};
pub use context::*;
pub use error::*;
pub use ext::*;
pub use lua_runtime::{resolve_script_path, LuaPluginConfig, LuaRuntimePlugin};
pub use pipeline::*;
pub use registry::*;
pub use trait_plugin::*;
pub use wasm_runtime::{resolve_module_path, WasmPlugin, WasmPluginConfig, ALWAYS_REJECT_WAT};
