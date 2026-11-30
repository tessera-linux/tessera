//! Console shader programs of our own, for the synthetic scenes (no game data).
//!
//! The programs are hand-assembled GFX10 words put through the vendored translator's stages the way
//! `emit::translate` does after it has parsed a container. The encodings follow the RDNA 2 ISA and the
//! ones in `crates/tessera-shaders/tests/common/programs.rs`, which this module repeats because test
//! code of another crate cannot be linked.
//!
//! A scene's "shader container" is not a console container: it is the text [`MAGIC`] followed by the
//! program's name. The pipeline builder recognises it ([`synthetic_host_shader`]) and takes the
//! translated program from here instead of parsing a container. Real containers go through
//! `tessera_shaders::translate`.
//!
//! Programs:
//!
//! - `vs_fetch`: a vertex shader. Vertex `v0` is read from a raw buffer view found through the root table
//!   in root parameter 1 (3 floats at byte `12 * v0`), then `position = xy * (sx, sy) + (ox, oy)` from
//!   the four root constants of root parameter 2, `z = 0`, `w = 1`.
//! - `ps_colour`: a pixel shader writing the four root constants of root parameter 0 as the colour.
//! - `cs_quad`: a compute shader of 4 threads. Thread `i` writes the three floats
//!   `((i & 1) * a + b, (i >> 1) * a + c, 0)` at byte `12 * i` of the raw buffer found through the root
//!   table in root parameter 1; `a`, `b`, `c` are the first three root constants of root parameter 0.

use victory_shader::emit::{self, HostShader};
use victory_shader::native::{ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource};
use victory_shader::{Container, FourCC, io, resource, spill, structure};

/// The first bytes of a synthetic shader container.
pub const MAGIC: &[u8] = b"tessera-synthetic-shader:";

/// The container bytes of the synthetic program `name`.
pub fn container_for(name: &str) -> Vec<u8> {
    let mut v = MAGIC.to_vec();
    v.extend_from_slice(name.as_bytes());
    v
}

/// The translated program a synthetic container names, or `None` for any other bytes.
pub fn synthetic_host_shader(container: &[u8]) -> Option<HostShader> {
    let name = std::str::from_utf8(container.strip_prefix(MAGIC)?).ok()?;
    match name {
        "vs_fetch" => Some(vs_fetch()),
        "ps_colour" => Some(ps_colour()),
        "cs_quad" => Some(cs_quad()),
        _ => None,
    }
}

const S_ENDPGM: u32 = 0xBF81_0000;

const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
    0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
}

const fn s_load_dwordx4(dst: u8, base: u8) -> [u32; 2] {
    [0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1), 125 << 25]
}

const fn vop2(op: u32, vdst: u8, src0: u16, vsrc1: u8) -> u32 {
    op << 25 | (vdst as u32) << 17 | (vsrc1 as u32) << 9 | src0 as u32
}

const fn vop3(op: u16, vdst: u8, src0: u16, src1: u16, src2: u16) -> [u32; 2] {
    [0x35 << 26 | (op as u32 & 0x3FF) << 16 | vdst as u32, (src0 as u32 & 0x1FF) | (src1 as u32 & 0x1FF) << 9 | (src2 as u32 & 0x1FF) << 18]
}

/// MUBUF `buffer_load_dword vdst, vaddr, s[srsrc:srsrc+3], 0 offen offset:offset`.
const fn buffer_load_dword_offen(vdst: u8, vaddr: u8, srsrc: u8, offset: u16) -> [u32; 2] {
    [0x38 << 26 | 0x0C << 18 | 1 << 12 | offset as u32, 0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdst as u32) << 8 | vaddr as u32]
}

/// MUBUF `buffer_store_dword vdata, vaddr, s[srsrc:srsrc+3], 0 offen offset:offset`.
const fn buffer_store_dword_offen(vdata: u8, vaddr: u8, srsrc: u8, offset: u16) -> [u32; 2] {
    [0x38 << 26 | 0x1C << 18 | 1 << 12 | offset as u32, 0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8 | vaddr as u32]
}

const fn sgpr(n: u8) -> u16 {
    n as u16
}

const fn vgpr(n: u8) -> u16 {
    256 + n as u16
}

const fn inline(n: u8) -> u16 {
    128 + n as u16
}

const fn v_mov_b32(vdst: u8, src0: u16) -> u32 {
    0x7E00_0000 | (vdst as u32) << 17 | 1 << 9 | src0 as u32
}

const fn v_cvt_f32_u32(vdst: u8, src0: u16) -> u32 {
    0x7E00_0000 | (vdst as u32) << 17 | 6 << 9 | src0 as u32
}

const fn exp(target: u32, a: u8, b: u8, c: u8, d: u8, vm: bool) -> [u32; 2] {
    [0xF800_000F | target << 4 | 1 << 11 | (vm as u32) << 12, a as u32 | (b as u32) << 8 | (c as u32) << 16 | (d as u32) << 24]
}

const V_AND_B32: u32 = 0x1B;
const V_LSHRREV_B32: u32 = 0x16;
const V_FMA_F32: u16 = 0x14B;
const V_MUL_LO_U32: u16 = 0x169;
const F_ZERO: u16 = 128;
const F_ONE: u16 = 242;

fn bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

fn container(parts: &[(FourCC, Vec<u8>)]) -> Vec<u8> {
    let header = 32 + 4 * parts.len();
    let total = header + parts.iter().map(|(_, d)| 8 + d.len()).sum::<usize>();
    let mut b = b"DXBC".to_vec();
    b.extend([0u8; 16]);
    b.extend(1u16.to_le_bytes());
    b.extend(0u16.to_le_bytes());
    b.extend((total as u32).to_le_bytes());
    b.extend((parts.len() as u32).to_le_bytes());
    let mut at = header;
    for (_, d) in parts {
        b.extend((at as u32).to_le_bytes());
        at += 8 + d.len();
    }
    for (cc, d) in parts {
        b.extend(cc.0);
        b.extend((d.len() as u32).to_le_bytes());
        b.extend(d);
    }
    b
}

/// One signature row: name, semantic index, D3D system value, component type, register, mask.
struct Row(&'static str, u32, u32, u32, u32, u8);

fn signature(rows: &[Row], input: bool) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend((rows.len() as u32).to_le_bytes());
    out.extend(8u32.to_le_bytes());
    let mut next = 8 + 32 * rows.len() as u32;
    let mut names = Vec::new();
    for r in rows {
        let rw = if input { r.5 } else { 0 };
        for v in [0, next, r.1, r.2, r.3, r.4] {
            out.extend(v.to_le_bytes());
        }
        out.extend([r.5, rw, 0, 0]);
        out.extend(0u32.to_le_bytes());
        names.extend(r.0.as_bytes());
        names.push(0);
        next += r.0.len() as u32 + 1;
    }
    out.extend(names);
    out
}

fn emit_native(native: &NativeProgram, c: &Container) -> HostShader {
    let p = spill::build(native).expect("spill::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, native).expect("io::raise");
    emit::emit(c, native, &p, &st, &io, &res).expect("emit")
}

fn graphics(native: &NativeProgram, inputs: &[Row], outputs: &[Row]) -> HostShader {
    let b = container(&[(FourCC::ISG1, signature(inputs, true)), (FourCC::OSG1, signature(outputs, false))]);
    let c = Container::parse(&b).expect("container");
    emit_native(native, &c)
}

fn table_param(user_data: u8, slot: u8) -> RootParam {
    RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data, slot }
}

fn constants_param(user_data: u8, slot: u8) -> RootParam {
    RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data, slot }
}

/// The vertex shader `vs_fetch` (see the module notes).
pub fn vs_fetch() -> HostShader {
    let mut w: Vec<u32> = vec![s_mov_b32(5, 0x80)];
    w.extend(s_load_dwordx4(8, 4));
    w.extend(vop3(V_MUL_LO_U32, 5, vgpr(0), inline(12), 0)); // v5 = vertex * 12
    w.extend(buffer_load_dword_offen(1, 5, 8, 0)); // v1 = x
    w.extend(buffer_load_dword_offen(2, 5, 8, 4)); // v2 = y
    w.extend(vop3(V_FMA_F32, 1, vgpr(1), sgpr(0), sgpr(2))); // x * sx + ox
    w.extend(vop3(V_FMA_F32, 2, vgpr(2), sgpr(1), sgpr(3))); // y * sy + oy
    w.push(v_mov_b32(3, F_ZERO));
    w.push(v_mov_b32(4, F_ONE));
    w.extend(exp(12, 1, 2, 3, 4, false));
    w.push(S_ENDPGM);
    let native = NativeProgram {
        stage: HwStage::Vs,
        wave64: false,
        vgprs: 8,
        layout: vec![constants_param(0, 2), table_param(4, 1)],
        used: vec![UsedResource { kind: ResourceType::Srv, root: RootType::Table, table_offset_dwords: 0, lower_bound: 0, stride: 0, dwords: 4, user_data: 4, slot: 1 }],
        io: StageIo::Vs { inputs: vec![], outputs: vec![] },
        code: bytes(&w),
    };
    graphics(&native, &[], &[Row("SV_Position", 0, 1, 3, 0, 0xF)])
}

/// The pixel shader `ps_colour`.
pub fn ps_colour() -> HostShader {
    let mut w: Vec<u32> = (0..4u8).map(|i| v_mov_b32(i, sgpr(i))).collect();
    w.extend(exp(0, 0, 1, 2, 3, true));
    w.push(S_ENDPGM);
    let native = NativeProgram {
        stage: HwStage::Ps,
        wave64: false,
        vgprs: 8,
        layout: vec![constants_param(0, 0)],
        used: vec![],
        io: StageIo::Ps { inputs: vec![], input_addr: 0, db_shader_control: 0, patches: vec![] },
        code: bytes(&w),
    };
    graphics(&native, &[], &[Row("SV_Target", 0, 64, 3, 0, 0xF)])
}

/// The compute shader `cs_quad`.
pub fn cs_quad() -> HostShader {
    let mut w: Vec<u32> = vec![s_mov_b32(5, 0x80)];
    w.extend(s_load_dwordx4(8, 4));
    w.push(vop2(V_AND_B32, 1, inline(1), 0)); // v1 = i & 1
    w.push(vop2(V_LSHRREV_B32, 2, inline(1), 0)); // v2 = i >> 1
    w.push(v_cvt_f32_u32(1, vgpr(1)));
    w.push(v_cvt_f32_u32(2, vgpr(2)));
    w.extend(vop3(V_FMA_F32, 3, vgpr(1), sgpr(0), sgpr(1))); // x = (i & 1) * a + b
    w.extend(vop3(V_FMA_F32, 4, vgpr(2), sgpr(0), sgpr(2))); // y = (i >> 1) * a + c
    w.push(v_mov_b32(6, F_ZERO));
    w.extend(vop3(V_MUL_LO_U32, 5, vgpr(0), inline(12), 0));
    w.extend(buffer_store_dword_offen(3, 5, 8, 0));
    w.extend(buffer_store_dword_offen(4, 5, 8, 4));
    w.extend(buffer_store_dword_offen(6, 5, 8, 8));
    w.push(S_ENDPGM);
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 8,
        layout: vec![constants_param(0, 0), table_param(4, 1)],
        used: vec![UsedResource { kind: ResourceType::Uav, root: RootType::Table, table_offset_dwords: 0, lower_bound: 0, stride: 0, dwords: 4, user_data: 4, slot: 1 }],
        io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1, threads: [4, 1, 1] }),
        code: bytes(&w),
    };
    let b = container(&[]);
    let c = Container::parse(&b).expect("container");
    emit_native(&native, &c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_translate_to_dxil_and_name_their_user_data() {
        for name in ["vs_fetch", "ps_colour", "cs_quad"] {
            let h = synthetic_host_shader(&container_for(name)).unwrap_or_else(|| panic!("{name}"));
            assert!(!h.dxil.is_empty(), "{name}");
            assert!(!h.user_data.is_empty(), "{name}");
        }
        assert!(synthetic_host_shader(b"not ours").is_none());
        assert!(synthetic_host_shader(&container_for("nope")).is_none());
    }

    #[test]
    fn vertex_shader_reads_constants_slot_2_and_the_table_in_slot_1() {
        let h = vs_fetch();
        let mut got: Vec<(u32, u8, RootType, u32)> = h.user_data.iter().map(|u| (u.index, u.slot, u.root, u.dword)).collect();
        got.sort_by_key(|g| g.0);
        assert_eq!(got[0..4].iter().map(|g| (g.1, g.3)).collect::<Vec<_>>(), vec![(2, 0), (2, 1), (2, 2), (2, 3)]);
        assert!(got.iter().any(|g| g.1 == 1 && g.2 == RootType::Table));
    }
}
