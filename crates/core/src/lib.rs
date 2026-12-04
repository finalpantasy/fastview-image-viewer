//! Shared core: decoding, caching, folder navigation, single instance.
pub mod cache;
mod codecs;
pub mod color;
pub mod decode;
pub mod draw;
pub mod edit;
pub mod instance;
pub mod nav;
#[cfg(target_os = "macos")]
mod os_macos;
#[cfg(windows)]
mod os_windows;
