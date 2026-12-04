//! Background loader: a priority list of wanted paths, a few workers, a byte-bounded cache.
use crate::decode::{self, Image};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::SystemTime;

pub type Loaded = Result<Arc<Image>, String>;

/// Neighbors are not prefetched past this many decoded bytes (the current image always is).
const BUDGET: usize = 384 << 20;
const WORKERS: usize = 3;

struct Entry {
    stamp: Option<SystemTime>,
    value: Loaded,
}

#[derive(Default)]
struct State {
    wanted: Vec<PathBuf>,
    done: HashMap<PathBuf, Entry>,
    busy: HashSet<PathBuf>,
    started: usize,
}

struct Shared {
    state: Mutex<State>,
    work: Condvar,
    notify: Box<dyn Fn() + Send + Sync>,
}

#[derive(Clone)]
pub struct Loader(Arc<Shared>);

fn stamp(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

impl Loader {
    /// `notify` is called from worker threads whenever a result lands.
    pub fn new(notify: impl Fn() + Send + Sync + 'static) -> Self {
        Loader(Arc::new(Shared { state: Mutex::default(), work: Condvar::new(), notify: Box::new(notify) }))
    }

    /// Replace the wanted list; the first entry is on screen. A file changed on disk is reloaded.
    pub fn want(&self, paths: Vec<PathBuf>) {
        let current_stamp = paths.first().and_then(|p| stamp(p));
        let spawn = {
            let mut s = self.0.state.lock().unwrap();
            if let Some(p) = paths.first() {
                if s.done.get(p).is_some_and(|e| e.stamp != current_stamp) {
                    s.done.remove(p);
                }
            }
            s.done.retain(|p, _| paths.contains(p));
            s.wanted = paths;
            // Threads start on demand so a one-image session stays small.
            let spawn = s.wanted.len().min(WORKERS).saturating_sub(s.started);
            s.started += spawn;
            spawn
        };
        for _ in 0..spawn {
            let me = self.clone();
            std::thread::spawn(move || me.worker());
        }
        self.0.work.notify_all();
    }

    pub fn get(&self, path: &Path) -> Option<Loaded> {
        self.0.state.lock().unwrap().done.get(path).map(|e| e.value.clone())
    }

    pub fn forget(&self, path: &Path) {
        self.0.state.lock().unwrap().done.remove(path);
    }

    fn worker(&self) {
        loop {
            let path = {
                let mut s = self.0.state.lock().unwrap();
                loop {
                    let held: usize = s.done.values().filter_map(|e| e.value.as_ref().ok()).map(|i| i.bytes()).sum();
                    let next = s
                        .wanted
                        .iter()
                        .enumerate()
                        .find(|(i, p)| (*i == 0 || held < BUDGET) && !s.done.contains_key(*p) && !s.busy.contains(*p))
                        .map(|(_, p)| p.clone());
                    if let Some(p) = next {
                        s.busy.insert(p.clone());
                        break p;
                    }
                    s = self.0.work.wait(s).unwrap();
                }
            };
            let stamp = stamp(&path);
            let result = decode::decode_file(&path, &mut |partial| {
                self.publish(&path, stamp, Ok(Arc::new(partial)), false)
            });
            self.publish(&path, stamp, result.map(Arc::new), true);
        }
    }

    fn publish(&self, path: &Path, stamp: Option<SystemTime>, value: Loaded, finished: bool) {
        {
            let mut s = self.0.state.lock().unwrap();
            if finished {
                s.busy.remove(path);
            }
            // Drop results nobody wants anymore.
            if s.wanted.iter().any(|p| p == path) {
                s.done.insert(path.to_path_buf(), Entry { stamp, value });
            }
        }
        (self.0.notify)();
        self.0.work.notify_all();
    }
}
