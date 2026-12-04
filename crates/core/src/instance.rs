//! Single instance: the first process listens; later ones hand over their path and exit.
//! Windows: a named pipe. Unix: a Unix socket guarded by a lock file.
use std::ffi::OsString;
use std::path::PathBuf;

pub enum Claim {
    /// We are the only instance. Call `serve` to receive paths from later launches.
    Primary(Server),
    /// A running instance accepted our path.
    Forwarded,
}

/// Wire format: a version byte, then the path's OS bytes (empty = just raise the window).
fn encode(path: Option<&PathBuf>) -> Vec<u8> {
    let mut out = vec![1u8];
    if let Some(p) = path {
        out.extend_from_slice(p.as_os_str().as_encoded_bytes());
    }
    out
}

fn decode(message: &[u8]) -> Option<PathBuf> {
    let bytes = message.get(1..).filter(|b| !b.is_empty())?.to_vec();
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Some(PathBuf::from(OsString::from_vec(bytes)))
    }
    #[cfg(windows)]
    {
        // SAFETY: the bytes come from as_encoded_bytes of this program on this platform; the pipe
        // only accepts local clients running as the same user.
        Some(PathBuf::from(unsafe { OsString::from_encoded_bytes_unchecked(bytes) }))
    }
}

pub use imp::{claim, Server};

#[cfg(windows)]
#[path = "instance_windows.rs"]
mod imp;
#[cfg(unix)]
#[path = "instance_unix.rs"]
mod imp;
