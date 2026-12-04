use super::{decode, encode, Claim};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub struct Server {
    listener: UnixListener,
    lock: File,
}

fn runtime_dir(name: &str) -> std::io::Result<PathBuf> {
    let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let home = std::env::var_os("HOME").unwrap_or_default();
    let uid = std::fs::metadata(home).map(|m| m.uid()).unwrap_or(0);
    let dir = base.join(format!("{name}-{uid}"));
    std::fs::DirBuilder::new().mode(0o700).recursive(true).create(&dir)?;
    // Refuse a directory somebody else planted.
    if std::fs::symlink_metadata(&dir)?.uid() != uid {
        return Err(std::io::Error::other("runtime directory owned by another user"));
    }
    Ok(dir)
}

pub fn claim(name: &str, path: Option<&PathBuf>) -> std::io::Result<Claim> {
    let dir = runtime_dir(name)?;
    let sock = dir.join("sock");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let lock = OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("lock"))?;
        if lock.try_lock().is_ok() {
            let _ = std::fs::remove_file(&sock);
            let listener = UnixListener::bind(&sock)?;
            return Ok(Claim::Primary(Server { listener, lock }));
        }
        let sent = UnixStream::connect(&sock).and_then(|mut s| {
            s.set_read_timeout(Some(Duration::from_secs(3)))?;
            s.write_all(&encode(path))?;
            s.shutdown(std::net::Shutdown::Write)?;
            s.read_exact(&mut [0u8; 1])
        });
        match sent {
            Ok(()) => return Ok(Claim::Forwarded),
            Err(e) if Instant::now() > deadline => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
}

impl Server {
    pub fn serve(self, mut on_open: impl FnMut(Option<PathBuf>) + Send + 'static) {
        std::thread::spawn(move || {
            let Server { listener, lock: _lock } = self;
            for mut s in listener.incoming().flatten() {
                let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
                let mut bytes = Vec::new();
                if (&mut s).take(1 << 16).read_to_end(&mut bytes).is_ok() && !bytes.is_empty() {
                    let _ = s.write_all(&[1]);
                    on_open(decode(&bytes));
                }
            }
        });
    }
}
