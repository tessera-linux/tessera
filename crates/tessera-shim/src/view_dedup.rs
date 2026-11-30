//! Gives an identical view definition the table index it already has.
//!
//! The title makes about 24,000 view definitions a present in the world. A definition is an immutable tuple
//! (kind, resource, counter, has_desc, description words): the native side stores it at `index` and nothing
//! changes it afterwards (`tessera-render` `Objects::define_view`, `Objects::view`). So a second definition with
//! the same content can reuse the first one's index and send no record. `TESSERA_VIEW_DEDUP=0` turns this off.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use tessera_proto::object::ObjectId;

/// Most entries kept. Past this, a definition that is not already known gets a fresh index and is not remembered.
// shortcut: the number is a guess (about 65 MiB at the largest description size). Past it the table grows as it did
// before this module, one entry per definition.
pub(crate) const MAX_ENTRIES: usize = 1 << 18;

/// The map's keys are already hashes.
#[derive(Default)]
pub(crate) struct Passthrough(u64);

impl Hasher for Passthrough {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, _: &[u8]) {
        unreachable!("only u64 keys");
    }
    fn write_u64(&mut self, v: u64) {
        self.0 = v;
    }
}

struct Entry {
    kind: u32,
    resource: ObjectId,
    counter: ObjectId,
    has_desc: u32,
    words: Box<[u32]>,
    index: u32,
}

impl Entry {
    fn is(&self, kind: u32, resource: ObjectId, counter: ObjectId, has_desc: u32, words: &[u32]) -> bool {
        self.kind == kind
            && self.resource == resource
            && self.counter == counter
            && self.has_desc == has_desc
            && *self.words == *words
    }
}

fn hash(kind: u32, resource: ObjectId, counter: ObjectId, has_desc: u32, words: &[u32]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mut mix = |v: u32| {
        h = (h ^ u64::from(v)).wrapping_mul(0x0000_0100_0000_01b3);
        h ^= h >> 29;
    };
    for v in [kind, resource.0, counter.0, has_desc, words.len() as u32] {
        mix(v);
    }
    for &w in words {
        mix(w);
    }
    h
}

pub(crate) struct ViewDedup {
    enabled: bool,
    cap: usize,
    by_hash: HashMap<u64, Vec<Entry>, BuildHasherDefault<Passthrough>>,
    /// Hashes of the entries each resource is named in, so that releasing the resource can drop them.
    by_resource: HashMap<ObjectId, Vec<u64>>,
    entries: usize,
    /// Definitions asked for.
    pub seen: u64,
    /// Definitions answered with an index already given.
    pub hits: u64,
    /// Definitions that were not known and could not be remembered because the map was full.
    pub fallbacks: u64,
}

impl Default for ViewDedup {
    fn default() -> Self {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let on = *ENABLED.get_or_init(|| !std::env::var("TESSERA_VIEW_DEDUP").is_ok_and(|v| v.trim() == "0"));
        Self::new(on, MAX_ENTRIES)
    }
}

impl ViewDedup {
    pub(crate) fn new(enabled: bool, cap: usize) -> Self {
        Self {
            enabled,
            cap,
            by_hash: HashMap::default(),
            by_resource: HashMap::new(),
            entries: 0,
            seen: 0,
            hits: 0,
            fallbacks: 0,
        }
    }

    /// Entries held.
    pub(crate) fn entries(&self) -> usize {
        self.entries
    }

    /// The index of an identical earlier definition. Does one hash over the words, one map probe and one slice
    /// compare; allocates nothing.
    pub(crate) fn lookup(
        &mut self,
        kind: u32,
        resource: ObjectId,
        counter: ObjectId,
        has_desc: u32,
        words: &[u32],
    ) -> Option<u32> {
        self.seen += 1;
        if !self.enabled {
            return None;
        }
        let h = hash(kind, resource, counter, has_desc, words);
        let found = self.by_hash.get(&h)?.iter().find(|e| e.is(kind, resource, counter, has_desc, words))?;
        self.hits += 1;
        Some(found.index)
    }

    /// Remembers that this definition has `index`. A miss costs this call: a boxed copy of the words, and the
    /// bucket's vector when the hash is new.
    pub(crate) fn remember(
        &mut self,
        kind: u32,
        resource: ObjectId,
        counter: ObjectId,
        has_desc: u32,
        words: &[u32],
        index: u32,
    ) {
        if !self.enabled {
            return;
        }
        if self.entries >= self.cap {
            self.fallbacks += 1;
            return;
        }
        let h = hash(kind, resource, counter, has_desc, words);
        self.by_hash.entry(h).or_default().push(Entry { kind, resource, counter, has_desc, words: words.into(), index });
        self.entries += 1;
        if !resource.is_null() {
            self.by_resource.entry(resource).or_default().push(h);
        }
    }

    /// Drops the entries that name `resource`. Object ids are never given twice (`object.rs` `next_id` counts up and
    /// stops at the 24-bit limit), so a later definition cannot match them; this only returns memory.
    pub(crate) fn forget(&mut self, resource: ObjectId) {
        let Some(hashes) = self.by_resource.remove(&resource) else { return };
        for h in hashes {
            if let Some(bucket) = self.by_hash.get_mut(&h) {
                let before = bucket.len();
                bucket.retain(|e| e.resource != resource);
                self.entries -= before - bucket.len();
                if bucket.is_empty() {
                    self.by_hash.remove(&h);
                }
            }
        }
    }
}
