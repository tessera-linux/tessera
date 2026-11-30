//! Console compute programs of known meaning, assembled here from GFX10 instruction words and put through
//! the vendored translator exactly as `emit::translate` does after it has parsed a container.
//!
//! These are our own programs: no game data. The encodings follow the RDNA 2 ISA document.

use victory_shader::emit::{self, HostShader};
use victory_shader::native::{ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource};
use victory_shader::{Container, FourCC, io, resource, spill, structure};

pub const S_ENDPGM: u32 = 0xBF81_0000;

/// SOP1 `s_mov_b32 sdst, src0`.
pub const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
    0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
}

/// SMEM `s_load_dwordx4 s[dst:dst+3], s[base:base+1], 0` with the offset field null.
pub const fn s_load_dwordx4(dst: u8, base: u8) -> [u32; 2] {
    [0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1), 125 << 25]
}

/// VOP2 `op vdst, src0, vsrc1`.
pub const fn vop2(op: u32, vdst: u8, src0: u16, vsrc1: u8) -> u32 {
    op << 25 | (vdst as u32) << 17 | (vsrc1 as u32) << 9 | src0 as u32
}

/// VOP3 `op vdst, src0, src1, src2` without modifiers.
pub const fn vop3(op: u16, vdst: u8, src0: u16, src1: u16, src2: u16) -> [u32; 2] {
    [
        0x35 << 26 | (op as u32 & 0x3FF) << 16 | vdst as u32,
        (src0 as u32 & 0x1FF) | (src1 as u32 & 0x1FF) << 9 | (src2 as u32 & 0x1FF) << 18,
    ]
}

/// MUBUF `buffer_store_dword vdata, vaddr, s[srsrc:srsrc+3], 0 offen`.
pub const fn buffer_store_dword_offen(vdata: u8, vaddr: u8, srsrc: u8) -> [u32; 2] {
    [0x38 << 26 | 0x1C << 18 | 1 << 12, 0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8 | vaddr as u32]
}

/// MUBUF `buffer_store_dword vdata, off, s[srsrc:srsrc+3], 0`.
pub const fn buffer_store_dword(vdata: u8, srsrc: u8) -> [u32; 2] {
    [0x38 << 26 | 0x1C << 18, 0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8]
}

pub const fn sgpr(n: u8) -> u16 {
    n as u16
}

pub const fn vgpr(n: u8) -> u16 {
    256 + n as u16
}

/// Inline constant for the integers 0 to 64 (`128 + n`).
pub const fn inline(n: u8) -> u16 {
    128 + n as u16
}

pub const V_ADD_NC_U32: u16 = 0x125;
pub const V_XOR_B32: u16 = 0x11D;
pub const V_MUL_LO_U32: u16 = 0x169;
pub const V_MAD_U32_U24: u16 = 0x143;
pub const V_LSHLREV_B32: u32 = 0x1A;

/// A compute program that gets four root-constant dwords in `s0..s3` and the byte offset of a table in
/// `s4` (user data dword 4, root parameter 1). The table is read at `s_load_dwordx4 s[8:11]` as a raw UAV
/// descriptor. `body` runs between the descriptor load and `s_endpgm`.
pub fn compute(body: &[u32], threads: u32) -> HostShader {
    compute_with_table_at(body, threads, 4)
}

/// [`compute`] with the table in user data dword `table` instead of 4 (an even number, below 100).
pub fn compute_with_table_at(body: &[u32], threads: u32, table: u8) -> HostShader {
    let mut words = vec![s_mov_b32(table + 1, 0x80)];
    words.extend(s_load_dwordx4(8, table));
    words.extend_from_slice(body);
    words.push(S_ENDPGM);
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 8,
        layout: vec![
            RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 },
            RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: table, slot: 1 },
        ],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: table,
            slot: 1,
        }],
        io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1, threads: [threads, 1, 1] }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let p = spill::build(&native).expect("spill::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, &native).expect("io::raise");
    let bytes = empty_container();
    let c = Container::parse(&bytes).expect("container");
    emit::emit(&c, &native, &p, &st, &io, &res).expect("emit")
}

/// One thread: `out[0] = (a * b + c) ^ d` for root constants a, b, c, d.
pub fn alu_one_thread() -> HostShader {
    let mut body = Vec::new();
    body.extend(vop3(V_MUL_LO_U32, 1, sgpr(0), sgpr(1), 0));
    body.extend(vop3(V_ADD_NC_U32, 1, vgpr(1), sgpr(2), 0));
    body.extend(vop3(V_XOR_B32, 1, vgpr(1), sgpr(3), 0));
    body.extend(buffer_store_dword(1, 8));
    compute(&body, 1)
}

/// 64 threads: `out[tid] = tid * a + b`, stored at byte offset `4 * tid`.
pub fn per_thread() -> HostShader {
    let mut body = vec![vop2(V_LSHLREV_B32, 2, inline(2), 0)]; // v2 = v0 << 2
    body.extend(vop3(V_MAD_U32_U24, 1, vgpr(0), sgpr(0), sgpr(1)));
    body.extend(buffer_store_dword_offen(1, 2, 8));
    compute(&body, 64)
}

/// A DXBC container with no parts: the header only (digest zero, version 1.0).
fn empty_container() -> Vec<u8> {
    container(&[])
}

/// A DXBC container of `parts` (digest zero, version 1.0).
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

/// One signature row: name, semantic index, D3D system value, component type (3 = float), register, mask.
pub struct Row(pub &'static str, pub u32, pub u32, pub u32, pub u32, pub u8);

/// An `ISG1` or `OSG1` part in the standard D3D layout.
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

fn emit_graphics(native: &NativeProgram, inputs: &[Row], outputs: &[Row]) -> HostShader {
    let bytes = container(&[
        (FourCC::ISG1, signature(inputs, true)),
        (FourCC::OSG1, signature(outputs, false)),
    ]);
    let c = Container::parse(&bytes).expect("container");
    let p = spill::build(native).expect("spill::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, native).expect("io::raise");
    emit::emit(&c, native, &p, &st, &io, &res).expect("emit")
}

/// SOP1/VOP1 `v_mov_b32 vdst, src0`.
pub const fn v_mov_b32(vdst: u8, src0: u16) -> u32 {
    0x7E00_0000 | (vdst as u32) << 17 | 1 << 9 | src0 as u32
}

/// VOP1 `v_cvt_f32_u32 vdst, src0`.
pub const fn v_cvt_f32_u32(vdst: u8, src0: u16) -> u32 {
    0x7E00_0000 | (vdst as u32) << 17 | 6 << 9 | src0 as u32
}

/// `exp <target> v<a>, v<b>, v<c>, v<d> done` (`vm` for colour targets), all four channels enabled.
pub const fn exp(target: u32, a: u8, b: u8, c: u8, d: u8, vm: bool) -> [u32; 2] {
    [
        0xF800_000F | target << 4 | 1 << 11 | (vm as u32) << 12,
        a as u32 | (b as u32) << 8 | (c as u32) << 16 | (d as u32) << 24,
    ]
}

pub const V_AND_B32: u32 = 0x1B;
pub const V_LSHRREV_B32: u32 = 0x16;
pub const V_FMA_F32: u16 = 0x14B;
/// Inline float constants.
pub const F_ZERO: u16 = 128;
pub const F_ONE: u16 = 242;
pub const F_FOUR: u16 = 246;
pub const F_MINUS_ONE: u16 = 243;

/// A hardware vertex shader that draws one triangle covering the screen from the vertex id in `v0`:
/// vertex n sits at `(4 * (n & 1) - 1, 4 * (n >> 1) - 1, 0, 1)`, so vertices 0, 1, 2 are
/// (-1,-1), (3,-1), (-1,3).
pub fn vs_fullscreen() -> (HostShader, Vec<u32>) {
    let mut w: Vec<u32> = vec![
        vop2(V_AND_B32, 1, inline(1), 0),       // v1 = v0 & 1
        vop2(V_LSHRREV_B32, 2, inline(1), 0),   // v2 = v0 >> 1
        v_cvt_f32_u32(1, vgpr(1)),              // v1 = float(v1)
        v_cvt_f32_u32(2, vgpr(2)),              // v2 = float(v2)
    ];
    w.extend(vop3(V_FMA_F32, 1, vgpr(1), F_FOUR, F_MINUS_ONE)); // v1 = v1 * 4 - 1
    w.extend(vop3(V_FMA_F32, 2, vgpr(2), F_FOUR, F_MINUS_ONE)); // v2 = v2 * 4 - 1
    w.push(v_mov_b32(3, F_ZERO));
    w.push(v_mov_b32(4, F_ONE));
    w.extend(exp(12, 1, 2, 3, 4, false)); // exp pos0 v1, v2, v3, v4
    w.push(S_ENDPGM);
    let native = NativeProgram {
        stage: HwStage::Vs,
        wave64: false,
        vgprs: 8,
        layout: vec![],
        used: vec![],
        io: StageIo::Vs { inputs: vec![], outputs: vec![] },
        code: w.iter().flat_map(|x| x.to_le_bytes()).collect(),
    };
    let shader = emit_graphics(&native, &[], &[Row("SV_Position", 0, 1, 3, 0, 0xF)]);
    (shader, w)
}

/// A pixel shader that writes the four root-constant dwords (as floats) to render target 0.
pub fn ps_constant_colour() -> (HostShader, Vec<u32>) {
    let mut w: Vec<u32> = (0..4u8).map(|i| v_mov_b32(i, sgpr(i))).collect();
    w.extend(exp(0, 0, 1, 2, 3, true)); // exp mrt0 v0, v1, v2, v3 done vm
    w.push(S_ENDPGM);
    let native = NativeProgram {
        stage: HwStage::Ps,
        wave64: false,
        vgprs: 8,
        layout: vec![RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 }],
        used: vec![],
        io: StageIo::Ps { inputs: vec![], input_addr: 0, db_shader_control: 0, patches: vec![] },
        code: w.iter().flat_map(|x| x.to_le_bytes()).collect(),
    };
    let shader = emit_graphics(&native, &[], &[Row("SV_Target", 0, 64, 3, 0, 0xF)]);
    (shader, w)
}

/// The mnemonics of `words`, decoded by the translator's own decoder.
pub fn mnemonics(words: &[u32]) -> Vec<&'static str> {
    let code: Vec<u8> = words.iter().flat_map(|x| x.to_le_bytes()).collect();
    victory_shader::gfx10::decode(&code).expect("decode").iter().map(|i| i.name().unwrap_or("?")).collect()
}

/// Like [`alu_one_thread`] with the table in user data dword `table`.
pub fn alu_one_thread_with_table_at(table: u8) -> HostShader {
    let mut body = Vec::new();
    body.extend(vop3(V_MUL_LO_U32, 1, sgpr(0), sgpr(1), 0));
    body.extend(vop3(V_ADD_NC_U32, 1, vgpr(1), sgpr(2), 0));
    body.extend(vop3(V_XOR_B32, 1, vgpr(1), sgpr(3), 0));
    body.extend(buffer_store_dword(1, 8));
    compute_with_table_at(&body, 1, table)
}
