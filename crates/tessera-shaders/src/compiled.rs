//! A converted shader as the renderer needs it, and its disk form.
//!
//! [`Compiled`] holds the SPIR-V and the parts of the translator's answer the renderer binds with
//! (user-data map, immediate sampler words, root view lists). [`ShaderCache`] finds or makes one by the
//! BLAKE3 of the console container plus the versions of the translator, of dxil-spirv and of the layout.

use victory_shader::HwStage;
use victory_shader::emit::UserData;
use victory_shader::native::RootType;

use crate::cache::{Cache, Key};
use crate::layout::{Layout, Stage};
use crate::spirv::{DxilToSpirv, Spirv, Usage};
use crate::{Dxil, Error, translate, translator_fingerprint};

/// One user-data dword and the root parameter that fills it (the translator's `UserData`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserDataWord {
    /// Dword in the user-data block.
    pub index: u32,
    /// Root parameter index of the title's root signature.
    pub slot: u8,
    /// What the parameter is (see [`RootType`]).
    pub root: RootType,
    /// Dword within the parameter.
    pub dword: u32,
}

/// SPIR-V plus what the renderer binds for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Compiled {
    /// The module.
    pub spirv: Spirv,
    /// The console stage the translator saw.
    pub hw_stage: HwStage,
    /// Which user-data dword holds what.
    pub user_data: Vec<UserDataWord>,
    /// Immediate sampler words, `s<n>` at position `n`.
    pub samplers: Vec<[u32; 4]>,
    /// Root parameter indices read as root CBVs.
    pub root_cbvs: Vec<u8>,
    /// Root parameter indices read as root SRVs.
    pub root_srvs: Vec<u8>,
    /// Root parameter indices read as root UAVs.
    pub root_uavs: Vec<u8>,
}

const MAGIC: &[u8; 4] = b"TSC1";

fn root_code(r: RootType) -> (u32, u32) {
    match r {
        RootType::Constants => (0, 0),
        RootType::Descriptor => (1, 0),
        RootType::Table => (2, 0),
        RootType::ImmediateSampler => (3, 0),
        RootType::ResourceHeap => (4, 0),
        RootType::SamplerHeap => (5, 0),
        RootType::Other(n) => (6, n),
    }
}

fn root_from(tag: u32, n: u32) -> Option<RootType> {
    Some(match tag {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        6 => RootType::Other(n),
        _ => return None,
    })
}

fn stage_code(s: Stage) -> u32 {
    match s {
        Stage::Vertex => 0,
        Stage::Pixel => 1,
        Stage::Compute => 2,
        Stage::Mesh => 3,
        Stage::Geometry => 4,
        Stage::Other => 5,
    }
}

fn stage_from(c: u32) -> Option<Stage> {
    Some(match c {
        0 => Stage::Vertex,
        1 => Stage::Pixel,
        2 => Stage::Compute,
        3 => Stage::Mesh,
        4 => Stage::Geometry,
        5 => Stage::Other,
        _ => return None,
    })
}

fn hw_code(s: HwStage) -> u32 {
    match s {
        HwStage::Ls => 0,
        HwStage::Hs => 1,
        HwStage::Es => 2,
        HwStage::Gs => 3,
        HwStage::Vs => 4,
        HwStage::Ps => 5,
        HwStage::Ms => 6,
        HwStage::Cs => 7,
    }
}

fn hw_from(c: u32) -> Option<HwStage> {
    Some(match c {
        0 => HwStage::Ls,
        1 => HwStage::Hs,
        2 => HwStage::Es,
        3 => HwStage::Gs,
        4 => HwStage::Vs,
        5 => HwStage::Ps,
        6 => HwStage::Ms,
        7 => HwStage::Cs,
        _ => return None,
    })
}

struct Writer(Vec<u8>);
impl Writer {
    fn u32(&mut self, v: u32) {
        self.0.extend(v.to_le_bytes());
    }
    fn bytes(&mut self, b: &[u8]) {
        self.u32(b.len() as u32);
        self.0.extend(b);
    }
}

struct Reader<'a>(&'a [u8]);
impl Reader<'_> {
    fn u32(&mut self) -> Option<u32> {
        let (h, t) = self.0.split_first_chunk::<4>()?;
        self.0 = t;
        Some(u32::from_le_bytes(*h))
    }
    fn bytes(&mut self) -> Option<&[u8]> {
        let n = self.u32()? as usize;
        let (h, t) = self.0.split_at_checked(n)?;
        self.0 = t;
        Some(h)
    }
}

impl Compiled {
    /// The disk form.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w = Writer(MAGIC.to_vec());
        w.bytes(self.spirv.entry_point.as_bytes());
        w.u32(stage_code(self.spirv.stage));
        w.u32(hw_code(self.hw_stage));
        let wg = self.spirv.workgroup.unwrap_or([0; 3]);
        w.u32(self.spirv.workgroup.is_some() as u32);
        wg.iter().for_each(|&v| w.u32(v));
        w.u32(self.spirv.required_wave_size);
        w.u32(self.spirv.uses_subgroup_size as u32);
        let u = &self.spirv.usage;
        for v in [u.heap_sets, u.root_view_slots, u.system, u.immediate_samplers, u.user_data as u32] {
            w.u32(v);
        }
        w.u32(self.user_data.len() as u32);
        for d in &self.user_data {
            let (tag, n) = root_code(d.root);
            for v in [d.index, d.slot as u32, tag, n, d.dword] {
                w.u32(v);
            }
        }
        w.u32(self.samplers.len() as u32);
        self.samplers.iter().flatten().for_each(|&v| w.u32(v));
        w.bytes(&self.root_cbvs);
        w.bytes(&self.root_srvs);
        w.bytes(&self.root_uavs);
        w.u32(self.spirv.words.len() as u32);
        self.spirv.words.iter().for_each(|&v| w.u32(v));
        w.0
    }

    /// Reads the disk form; `None` for anything that is not exactly what [`Compiled::to_bytes`] writes.
    pub fn from_bytes(b: &[u8]) -> Option<Compiled> {
        let mut r = Reader(b.strip_prefix(MAGIC)?);
        let entry_point = String::from_utf8(r.bytes()?.to_vec()).ok()?;
        let stage = stage_from(r.u32()?)?;
        let hw_stage = hw_from(r.u32()?)?;
        let has_wg = r.u32()? != 0;
        let wg = [r.u32()?, r.u32()?, r.u32()?];
        let required_wave_size = r.u32()?;
        let uses_subgroup_size = r.u32()? != 0;
        let usage = Usage {
            heap_sets: r.u32()?,
            root_view_slots: r.u32()?,
            system: r.u32()?,
            immediate_samplers: r.u32()?,
            user_data: r.u32()? != 0,
        };
        let n = r.u32()? as usize;
        let mut user_data = Vec::new();
        for _ in 0..n {
            let (index, slot, tag, extra, dword) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?, r.u32()?);
            user_data.push(UserDataWord { index, slot: u8::try_from(slot).ok()?, root: root_from(tag, extra)?, dword });
        }
        let n = r.u32()? as usize;
        let mut samplers = Vec::new();
        for _ in 0..n {
            samplers.push([r.u32()?, r.u32()?, r.u32()?, r.u32()?]);
        }
        let root_cbvs = r.bytes()?.to_vec();
        let root_srvs = r.bytes()?.to_vec();
        let root_uavs = r.bytes()?.to_vec();
        let n = r.u32()? as usize;
        let mut words = Vec::new();
        for _ in 0..n {
            words.push(r.u32()?);
        }
        if !r.0.is_empty() {
            return None;
        }
        Some(Compiled {
            spirv: Spirv {
                words,
                entry_point,
                stage,
                workgroup: has_wg.then_some(wg),
                required_wave_size,
                uses_subgroup_size,
                usage,
            },
            hw_stage,
            user_data,
            samplers,
            root_cbvs,
            root_srvs,
            root_uavs,
        })
    }
}

/// The cache key of the SPIR-V for `container`: BLAKE3 over the translator's fingerprint, the backend's
/// name (library version and commit), [`Layout::VERSION`] and the container.
pub fn spirv_key(container: &[u8], backend_name: &str) -> Key {
    let mut h = blake3::Hasher::new();
    let mut part = |b: &[u8]| {
        h.update(&(b.len() as u64).to_le_bytes());
        h.update(b);
    };
    part(b"tessera-shaders spirv v1");
    part(&translator_fingerprint());
    part(backend_name.as_bytes());
    part(&Layout::VERSION.to_le_bytes());
    part(container);
    Key(*h.finalize().as_bytes())
}

/// Where a result came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// Read from the disk cache.
    Cache,
    /// Translated and converted now, and stored.
    Built,
}

/// A disk cache of [`Compiled`] shaders in a folder the caller gives.
#[derive(Clone, Debug)]
pub struct ShaderCache {
    cache: Cache,
}

impl ShaderCache {
    /// A cache in `dir` (never a folder inside the repository).
    pub fn new(dir: impl Into<std::path::PathBuf>) -> ShaderCache {
        ShaderCache { cache: Cache::new(dir) }
    }

    /// The underlying byte cache.
    pub fn cache(&self) -> &Cache {
        &self.cache
    }

    /// The compiled shader for `container`: from disk when present, else translated, converted with
    /// `backend` and stored. A damaged entry is rebuilt.
    pub fn get_or_build(
        &self,
        container: &[u8],
        backend: &dyn DxilToSpirv,
    ) -> Result<(Compiled, Origin), Error> {
        self.get_or_build_with(container, backend, translate)
    }

    /// [`ShaderCache::get_or_build`] with the translation step given, for callers that already hold a
    /// translated shader and for tests. A translation that fails (including
    /// [`victory_shader::ShaderError::TooDeep`]) returns its error before anything is written: refusals
    /// are never stored, so a program refused for stack depth is tried again on the next run.
    pub fn get_or_build_with(
        &self,
        container: &[u8],
        backend: &dyn DxilToSpirv,
        translate: impl FnOnce(&[u8]) -> Result<Dxil, Error>,
    ) -> Result<(Compiled, Origin), Error> {
        let key = spirv_key(container, &backend.name());
        if let Some(bytes) = self.cache.get(&key).map_err(Error::from)?
            && let Some(c) = Compiled::from_bytes(&bytes)
        {
            return Ok((c, Origin::Cache));
        }
        let dxil = translate(container)?;
        let spirv = backend.convert(&dxil)?;
        let shader = &dxil.shader;
        let compiled = Compiled {
            spirv,
            hw_stage: shader.stage,
            user_data: shader.user_data.iter().map(user_data_word).collect(),
            samplers: shader.samplers.clone(),
            root_cbvs: shader.root_cbvs.clone(),
            root_srvs: shader.root_srvs.clone(),
            root_uavs: shader.root_uavs.clone(),
        };
        self.cache.put(&key, &compiled.to_bytes()).map_err(Error::from)?;
        Ok((compiled, Origin::Built))
    }
}

fn user_data_word(u: &UserData) -> UserDataWord {
    UserDataWord { index: u.index, slot: u.slot, root: u.root, dword: u.dword }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Compiled {
        Compiled {
            spirv: Spirv {
                words: vec![0x0723_0203, 1, 2, 3],
                entry_point: "main".into(),
                stage: Stage::Compute,
                workgroup: Some([64, 1, 1]),
                required_wave_size: 0,
                uses_subgroup_size: false,
                usage: Usage { heap_sets: 0b1000_0000, root_view_slots: 0b101, system: 1, immediate_samplers: 0, user_data: true },
            },
            hw_stage: HwStage::Cs,
            user_data: vec![
                UserDataWord { index: 0, slot: 3, root: RootType::Constants, dword: 1 },
                UserDataWord { index: 1, slot: 4, root: RootType::Other(0x100), dword: 0 },
            ],
            samplers: vec![[1, 2, 3, 4]],
            root_cbvs: vec![2],
            root_srvs: vec![5, 6],
            root_uavs: vec![],
        }
    }

    #[test]
    fn disk_form_round_trips() {
        let c = sample();
        assert_eq!(Compiled::from_bytes(&c.to_bytes()), Some(c));
    }

    #[test]
    fn damaged_forms_are_refused() {
        let b = sample().to_bytes();
        assert_eq!(Compiled::from_bytes(&b[..b.len() - 1]), None);
        let mut longer = b.clone();
        longer.push(0);
        assert_eq!(Compiled::from_bytes(&longer), None);
        assert_eq!(Compiled::from_bytes(b"nope"), None);
    }

    struct Fake(&'static str);
    impl DxilToSpirv for Fake {
        fn convert(&self, _: &Dxil) -> Result<Spirv, crate::spirv::SpirvError> {
            Ok(sample().spirv)
        }
        fn name(&self) -> String {
            self.0.into()
        }
    }

    fn dummy_dxil() -> Dxil {
        Dxil {
            shader: victory_shader::emit::HostShader {
                stage: HwStage::Cs,
                dxil: vec![1, 2, 3],
                user_data: vec![],
                samplers: vec![[9, 8, 7, 6]],
                static_samplers: vec![],
                root_cbvs: vec![2],
                root_srvs: vec![],
                root_uavs: vec![],
                root_indexed_views: vec![],
            },
        }
    }

    #[test]
    fn second_lookup_comes_from_disk_and_a_new_backend_version_misses() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ShaderCache::new(dir.path().join("c"));
        let container = b"a container";
        let runs = std::cell::Cell::new(0);
        let translate = |_: &[u8]| {
            runs.set(runs.get() + 1);
            Ok(dummy_dxil())
        };
        let (a, o1) = cache.get_or_build_with(container, &Fake("v1"), translate).unwrap();
        let (b, o2) = cache.get_or_build_with(container, &Fake("v1"), translate).unwrap();
        assert_eq!((o1, o2), (Origin::Built, Origin::Cache));
        assert_eq!(runs.get(), 1);
        assert_eq!(a.samplers, vec![[9, 8, 7, 6]]);
        assert_eq!(a.root_cbvs, vec![2]);
        assert_eq!(a.spirv, b.spirv);
        let (_, o3) = cache.get_or_build_with(container, &Fake("v2"), translate).unwrap();
        assert_eq!(o3, Origin::Built);
        assert_eq!(runs.get(), 2);
        // A damaged entry is rebuilt.
        let key = spirv_key(container, "v1");
        cache.cache().put(&key, b"junk").unwrap();
        let (_, o4) = cache.get_or_build_with(container, &Fake("v1"), translate).unwrap();
        assert_eq!(o4, Origin::Built);
    }

    #[test]
    fn a_too_deep_refusal_is_not_stored() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ShaderCache::new(dir.path().join("c"));
        let container = b"a deep container";
        let refuse = |_: &[u8]| Err(Error::Translate(victory_shader::ShaderError::TooDeep));
        let err = cache.get_or_build_with(container, &Fake("v1"), refuse).unwrap_err();
        assert!(matches!(&err, Error::Translate(e) if e.is_too_deep()));
        assert!(!cache.cache().contains(&spirv_key(container, "v1")), "nothing was written");
        // A later run with more stack translates it and is stored.
        let (_, origin) = cache.get_or_build_with(container, &Fake("v1"), |_: &[u8]| Ok(dummy_dxil())).unwrap();
        assert_eq!(origin, Origin::Built);
        assert!(cache.cache().contains(&spirv_key(container, "v1")));
    }

    #[test]
    fn key_depends_on_every_input() {
        let k = spirv_key(b"c", "backend 1");
        assert_eq!(k, spirv_key(b"c", "backend 1"));
        assert_ne!(k, spirv_key(b"d", "backend 1"));
        assert_ne!(k, spirv_key(b"c", "backend 2"));
    }
}
