#[cfg(windows)]
#[path = "platform_windows.rs"]
mod imp;
#[cfg(unix)]
#[path = "platform_unix.rs"]
mod imp;
pub use imp::*;
