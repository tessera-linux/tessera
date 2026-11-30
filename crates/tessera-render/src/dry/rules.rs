//! Dry-run measurement of the texture reach rules (`docs/research/12` section 4): for each rule, which
//! distinct textures the tables bound to executed draws reach, and what they take on the host.

use super::Dry;
use crate::dry_desc::classify;
use crate::reach::window;
use std::collections::{HashMap, HashSet};
use tessera_proto::ObjectId;

/// What a texture slot names, from the descriptor classifier.
#[derive(Clone, Copy, Debug)]
pub(super) struct Tex {
    pub key: (u64, u32, u64, u32, u32, u32),
    /// Console bytes read to convert it (0 for a render or depth target).
    pub console: u64,
    /// Host bytes after conversion, or the render target's bytes.
    pub host: u64,
    /// A render or depth target (an image is made, nothing is uploaded).
    pub target: bool,
}

/// One reach rule.
pub(super) struct Rule {
    pub name: &'static str,
    /// Slots added to the declared extent.
    pub margin: Option<u32>,
    /// A fixed window instead of the declared extent.
    pub fixed: Option<u32>,
    /// The whole heap whenever any table is bound.
    pub whole: bool,
    bits: Vec<u64>,
    pub tex: HashMap<(u64, u32, u64, u32, u32, u32), Tex>,
    pub slots: u64,
}

impl Rule {
    fn new(name: &'static str, margin: Option<u32>, fixed: Option<u32>, whole: bool, heap_slots: u32) -> Rule {
        Rule { name, margin, fixed, whole, bits: vec![0; (heap_slots as usize).div_ceil(64) + 1], tex: HashMap::new(), slots: 0 }
    }
    fn has(&self, s: u32) -> bool {
        self.bits[(s / 64) as usize] >> (s % 64) & 1 != 0
    }
    fn set(&mut self, s: u32) -> bool {
        let (w, b) = ((s / 64) as usize, s % 64);
        let was = self.bits[w] >> b & 1 != 0;
        self.bits[w] |= 1 << b;
        !was
    }
}

pub(super) struct Rules {
    pub rules: Vec<Rule>,
    /// Windows named by draws of the execute being walked: (heap, first slot, declared extent).
    pub windows: HashSet<(ObjectId, u32, u32)>,
    pub wide_draws: u64,
    pub table_draws: u64,
    pub cache: HashMap<[u32; 3], Option<Tex>>,
    pub extent_hist: HashMap<u32, u64>,
}

impl Rules {
    pub fn new(heap_slots: u32) -> Rules {
        Rules {
            rules: vec![
                Rule::new("declared extent", Some(0), None, false, heap_slots),
                Rule::new("declared extent + 64", Some(64), None, false, heap_slots),
                Rule::new("fixed window 256", None, Some(256), false, heap_slots),
                Rule::new("fixed window 4096", None, Some(4096), false, heap_slots),
                Rule::new("whole heap (before this round)", None, None, true, heap_slots),
            ],
            windows: HashSet::new(),
            wide_draws: 0,
            table_draws: 0,
            cache: HashMap::new(),
            extent_hist: HashMap::new(),
        }
    }
}

impl Dry {
    pub(super) fn tex_of(&mut self, words: [u32; 3]) -> Option<Tex> {
        if let Some(t) = self.rules.cache.get(&words) {
            return *t;
        }
        let v = classify(&self.objs, &self.mem, words, false);
        let t = v.texture.map(|t| Tex { key: t.key, console: t.bytes, host: t.host_bytes, target: t.is_target });
        self.rules.cache.insert(words, t);
        t
    }

    fn rule_eval(&mut self, ri: usize, slot: u32, shadow: &[[u32; 3]]) {
        let Some(&words) = shadow.get(slot as usize) else { return };
        if words == [0; 3] {
            return;
        }
        if let Some(t) = self.tex_of(words) {
            self.rules.rules[ri].tex.entry(t.key).or_insert(t);
        }
    }

    /// Applies the windows named since the last sync, and the slots changed by this sync that lie in a window, for one heap.
    pub(super) fn eval_rules(&mut self, heap: ObjectId, shadow: &[[u32; 3]], changed: &[u32]) {
        let heap_slots = shadow.len() as u32;
        let windows: Vec<(u32, u32)> = self.rules.windows.iter().filter(|(h, _, _)| *h == heap).map(|&(_, f, e)| (f, e)).collect();
        for ri in 0..self.rules.rules.len() {
            // Slots already inside a window whose descriptor changed now.
            for &s in changed {
                if self.rules.rules[ri].has(s) {
                    self.rule_eval(ri, s, shadow);
                }
            }
            for &(first, ext) in &windows {
                let r = &self.rules.rules[ri];
                let (f, len) = if r.whole {
                    (0, heap_slots)
                } else if let Some(w) = r.fixed {
                    window(first, w, 0, heap_slots)
                } else {
                    window(first, ext, r.margin.unwrap_or(0), heap_slots)
                };
                for s in f..f + len {
                    if self.rules.rules[ri].set(s) {
                        self.rules.rules[ri].slots += 1;
                        self.rule_eval(ri, s, shadow);
                    }
                }
            }
        }
        self.rules.windows.retain(|(h, _, _)| *h != heap);
    }

    pub(super) fn rules_summary(&mut self) {
        self.line(String::new());
        self.line("== texture reach rules (frame 1 and beyond as walked; distinct textures reached through texture views) ==".into());
        self.line(format!("draws and dispatches with at least one view-heap table: {}; of them with a shader that names the whole resource heap: {}", self.rules.table_draws, self.rules.wide_draws));
        let mut ext: Vec<(u32, u64)> = self.rules.extent_hist.iter().map(|(k, v)| (*k, *v)).collect();
        ext.sort_unstable();
        self.line(format!("declared table extent (slots) by table use: {}", ext.iter().take(40).map(|(k, v)| format!("{k}:{v}")).collect::<Vec<_>>().join(" ")));
        let rows: Vec<String> = self
            .rules
            .rules
            .iter()
            .map(|r| {
                let loaded: Vec<&Tex> = r.tex.values().filter(|t| !t.target).collect();
                let targets: Vec<&Tex> = r.tex.values().filter(|t| t.target).collect();
                let gib = |b: u64| b as f64 / f64::from(1u32 << 30);
                format!(
                    "{:<34} slots {:>9}  textures {:>6} ({:.2} GiB console bytes, {:.2} GiB host bytes)  sampled render/depth targets {:>4} ({:.2} GiB host)",
                    r.name,
                    r.slots,
                    loaded.len(),
                    gib(loaded.iter().map(|t| t.console).sum()),
                    gib(loaded.iter().map(|t| t.host).sum()),
                    targets.len(),
                    gib(targets.iter().map(|t| t.host).sum())
                )
            })
            .collect();
        for r in rows {
            self.line(r);
        }
        let (mut n, mut bytes) = (0u64, 0u64);
        for id in self.written[0].iter() {
            if let Some(c) = self.objs.resources.get(id)
                && let Some(vk) = crate::objects::vk_format_for(c.format, c.flags & 2 != 0)
            {
                n += 1;
                bytes += crate::reach::target_bytes(c, vk);
            }
        }
        self.line(format!("render and depth targets written in frame 1: {n}; host estimate {:.2} GiB (every mip and layer; D32S8 counted 8 bytes a pixel)", bytes as f64 / f64::from(1u32 << 30)));
        let sampler_slots = self.tally.iter().find(|((c, k), _)| *c == "sampler heap bytes" && k.starts_with("slots with a non-zero byte")).map(|((_, k), v)| (k.clone(), *v));
        if let Some((k, v)) = sampler_slots {
            self.line(format!("sampler heap (last sync of frame 1 shown in the tally below): {k} x{:?}", v));
        }
    }
}
