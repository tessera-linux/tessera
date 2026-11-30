//! A disk cache of byte strings keyed by BLAKE3 hash.
//!
//! Layout: `<dir>/<first two hex digits>/<64 hex digits>`. A write goes to a temporary file in the same
//! folder and is renamed into place, so a reader never sees half a file and two writers of the same key
//! do no harm.
//!
//! The cache does not check what it reads: if a file is damaged the caller gets the damaged bytes. Keys
//! are content hashes, so callers that store derived data must put the inputs of the derivation (such as
//! the translator's fingerprint) into the key.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// A 32-byte key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key(pub [u8; 32]);

impl Key {
    /// The BLAKE3 hash of `bytes`.
    pub fn of(bytes: &[u8]) -> Key {
        Key(*blake3::hash(bytes).as_bytes())
    }

    /// The key as 64 lower-case hex digits.
    pub fn hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// What went wrong with the cache folder.
#[derive(Debug, thiserror::Error)]
pub enum CacheError {
    /// A file operation failed.
    #[error("cache {path}: {source}")]
    Io {
        /// The path involved.
        path: PathBuf,
        /// The error.
        source: io::Error,
    },
}

/// A cache in one folder.
#[derive(Clone, Debug)]
pub struct Cache {
    dir: PathBuf,
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

impl Cache {
    /// A cache in `dir`. The folder is created when the first entry is written.
    pub fn new(dir: impl Into<PathBuf>) -> Cache {
        Cache { dir: dir.into() }
    }

    /// The folder.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, key: &Key) -> PathBuf {
        let hex = key.hex();
        self.dir.join(&hex[..2]).join(hex)
    }

    /// The stored bytes, or `None` if the key is not there.
    pub fn get(&self, key: &Key) -> Result<Option<Vec<u8>>, CacheError> {
        let path = self.path(key);
        match fs::read(&path) {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(CacheError::Io { path, source }),
        }
    }

    /// True if the key is stored.
    pub fn contains(&self, key: &Key) -> bool {
        self.path(key).is_file()
    }

    /// Stores `bytes` under `key`, replacing what was there.
    pub fn put(&self, key: &Key, bytes: &[u8]) -> Result<(), CacheError> {
        let path = self.path(key);
        let folder = path.parent().expect("a cache path has a parent").to_path_buf();
        let io_err = |p: &Path| {
            let p = p.to_path_buf();
            move |source| CacheError::Io { path: p, source }
        };
        fs::create_dir_all(&folder).map_err(io_err(&folder))?;
        let tmp = folder.join(format!(".tmp-{}-{}", std::process::id(), TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)));
        let write = || -> io::Result<()> {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(bytes)?;
            f.flush()?;
            fs::rename(&tmp, &path)
        };
        write().map_err(|source| {
            let _ = fs::remove_file(&tmp);
            CacheError::Io { path: path.clone(), source }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_arbitrary_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::new(dir.path().join("shaders"));
        let mut blob = Vec::new();
        for i in 0..70_000u32 {
            blob.push((i.wrapping_mul(2654435761) >> 13) as u8);
        }
        let key = Key::of(&blob);
        assert_eq!(cache.get(&key).unwrap(), None);
        assert!(!cache.contains(&key));
        cache.put(&key, &blob).unwrap();
        assert!(cache.contains(&key));
        assert_eq!(cache.get(&key).unwrap().as_deref(), Some(&blob[..]));
        // Empty values and replacement work.
        let k2 = Key::of(b"second");
        cache.put(&k2, b"").unwrap();
        assert_eq!(cache.get(&k2).unwrap().as_deref(), Some(&b""[..]));
        cache.put(&k2, b"x").unwrap();
        assert_eq!(cache.get(&k2).unwrap().as_deref(), Some(&b"x"[..]));
        // A second handle on the same folder sees the entries; no temporary file is left behind.
        let again = Cache::new(cache.dir());
        assert_eq!(again.get(&key).unwrap().unwrap().len(), blob.len());
        let leftovers = walk(cache.dir()).into_iter().filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(".tmp")).count();
        assert_eq!(leftovers, 0);
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p);
            }
        }
        out
    }

    #[test]
    fn key_layout() {
        let k = Key::of(b"abc");
        assert_eq!(k.hex().len(), 64);
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::new(dir.path());
        cache.put(&k, b"v").unwrap();
        assert!(dir.path().join(&k.hex()[..2]).join(k.hex()).is_file());
    }

    #[test]
    fn translation_key_depends_on_container() {
        assert_ne!(crate::translation_key(b"a"), crate::translation_key(b"b"));
        assert_eq!(crate::translation_key(b"a"), crate::translation_key(b"a"));
    }
}
