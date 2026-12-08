//! FreeTV Plugin Protocol host. No content providers or upstream-specific code.
pub mod capabilities;
mod content;
mod disk_cache;
pub mod error;
mod forms;
pub mod ipc;
mod kazumi;
pub mod library;
mod library_sync;
pub mod manager;
mod m3u;
pub mod media;
mod miru;
pub mod model;
mod native;
mod network;
pub mod network_policy;
pub mod proxy;
mod resolver_preferences;
mod runtime;
mod store;
mod tvbox;
mod webdav;
pub mod web_login;
pub mod wire;

pub use error::{PluginError, Result};
pub use manager::PluginManager;
