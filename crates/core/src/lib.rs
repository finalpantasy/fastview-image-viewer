//! Shared core: decoding, caching, folder navigation, single instance.
pub mod cache;
pub mod decode;
pub mod instance;
pub mod nav;
#[cfg(target_os = "macos")]
mod os_macos;
#[cfg(windows)]
mod os_windows;
