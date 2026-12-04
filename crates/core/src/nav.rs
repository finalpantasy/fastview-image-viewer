//! Folder listing in natural, case-insensitive order.
use crate::decode::is_supported_path;
use std::path::{Path, PathBuf};

pub struct Folder {
    pub files: Vec<PathBuf>,
    pub index: usize,
}

impl Folder {
    /// A single-entry list, used before (or instead of) a directory scan.
    pub fn single(path: PathBuf) -> Self {
        Folder { files: vec![path], index: 0 }
    }

    /// List the images next to `current`. A directory path lists its contents.
    pub fn scan(current: &Path) -> Self {
        let is_dir = current.is_dir();
        let dir = if is_dir { current } else { current.parent().unwrap_or(Path::new(".")) };
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| !t.is_dir()))
            .map(|e| e.path())
            .filter(|p| is_supported_path(p))
            .collect();
        if !is_dir && current.is_file() && !files.iter().any(|p| p.file_name() == current.file_name()) {
            files.push(current.to_path_buf());
        }
        files.sort_by_cached_key(|p| natural_key(p));
        let index = files.iter().position(|p| p.file_name() == current.file_name()).unwrap_or(0);
        if files.is_empty() {
            files.push(current.to_path_buf());
        }
        Folder { files, index }
    }

    pub fn current(&self) -> Option<&PathBuf> {
        self.files.get(self.index)
    }

    /// Wrapping neighbor at `offset`.
    pub fn at(&self, offset: isize) -> Option<&PathBuf> {
        let n = self.files.len() as isize;
        (n > 0).then(|| &self.files[(self.index as isize + offset).rem_euclid(n) as usize])
    }

    pub fn step(&mut self, offset: isize) {
        let n = self.files.len() as isize;
        if n > 0 {
            self.index = (self.index as isize + offset).rem_euclid(n) as usize;
        }
    }

    pub fn remove_current(&mut self) {
        if self.index < self.files.len() {
            self.files.remove(self.index);
            if self.index >= self.files.len() {
                self.index = 0;
            }
        }
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    Number(usize, String),
    Text(char),
}

fn natural_key(p: &Path) -> Vec<Part> {
    let name = p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    let mut out = Vec::new();
    let mut chars = name.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_ascii_digit() {
            let mut n = c.to_string();
            while let Some(d) = chars.next_if(|d| d.is_ascii_digit()) {
                n.push(d);
            }
            let n = n.trim_start_matches('0').to_string();
            out.push(Part::Number(n.len(), n));
        } else {
            out.push(Part::Text(c));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_sort_by_value() {
        assert!(natural_key(Path::new("img2.png")) < natural_key(Path::new("IMG10.png")));
    }

    #[test]
    fn wraps_both_ways() {
        let mut f = Folder { files: vec!["a".into(), "b".into(), "c".into()], index: 0 };
        f.step(-1);
        assert_eq!(f.index, 2);
        assert_eq!(f.at(1).unwrap(), Path::new("a"));
        f.remove_current();
        assert_eq!((f.index, f.files.len()), (0, 2));
    }
}
