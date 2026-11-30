//! Bounds the run-time heap index of a converted shader.
//!
//! dxil-spirv declares each heap set (sets 0 to 7 of [`crate::layout::Layout`]) as a run-time array and indexes it
//! with the value the shader computes (the table handle from user data plus a per-lane offset). Nothing bounds that
//! value: an index past the array reads descriptor memory past the host descriptor buffer and the GPU takes a page
//! fault (`docs/research/08`, `docs/STATE.md` live run 14). The library has its own option for this
//! (`DESCRIPTOR_HEAP_ROBUSTNESS`, option 35, `UMin(index, size)` in `dxil_converter.cpp` /
//! `opcodes/dxil/dxil_resources.cpp` `build_descriptor_heap_robustness`), but it reads the size from a uniform buffer
//! (`set_meta_descriptor`, kind `UBO_CONTAINING_CONSTANT`) or from the length of a storage buffer, both new bindings,
//! and clamps to `size`, not `size - 1`. tessera rewrites the module instead.
//!
//! [`clamp_heap_indices`] puts `UMin(index, last)` between every non-constant index and the access chain that uses
//! it, where `last` is the heap's reserved null slot (`heap_count - 1`, never written: `lists.rs` `push`, user data
//! `Other(0x100)`). An index past the array then reads a null descriptor.
//!
//! The pass runs on the converted words after the disk cache, because the limit is the title's heap size and the
//! cache holds one module per container. With the switch off (`TESSERA_HEAP_INDEX_CLAMP=0`) the words are not
//! touched, so the module is the one the cache holds, byte for byte.
//!
//! # What it does not do
//!
//! - It does not look at constant indices (the library emits a constant index only for a fixed slot).
//! - It does not count hits. The only buffer a shader may write for the host is `u253` (set 9, binding 2), which
//!   a module reads only when its shader named it; adding that variable, binding it and reading it back is a
//!   renderer change and a risky write in every shader, so it is left out.
//! - A heap variable used in a way the pass does not rewrite (not through `OpAccessChain` or
//!   `OpInBoundsAccessChain` with a 32-bit unsigned index) is counted in [`Report::unhandled`] and left as it was.
//! - It bounds the index into the descriptor array, nothing else: not an offset into a buffer, not a device
//!   address loaded from memory, not a root view address.

/// The environment switch. `0` turns the pass off; anything else, or unset, turns it on.
pub const SWITCH: &str = "TESSERA_HEAP_INDEX_CLAMP";

/// True unless `TESSERA_HEAP_INDEX_CLAMP=0`.
pub fn enabled() -> bool {
    std::env::var(SWITCH).map_or(true, |v| v.trim() != "0")
}

/// The last valid index of each kind of heap array.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The resource heap sets (0, 1, 3, 4, 5, 6, 7): the reserved null slot, `heap_count - 1`.
    pub resource: u32,
    /// The sampler set (2): the last slot of the sampler array.
    // shortcut: the sampler array has no reserved null slot, so an index past it reads the last slot, which holds a
    // real sampler if the title's sampler heap is that long. The array is 4096 long (`Layout::SAMPLER_DESCRIPTORS`,
    // a guess); a title heap of 4096 slots would see wrong samplers at an index that was already out of range.
    pub sampler: u32,
}

static SHADERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static SITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static UNHANDLED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Process totals of [`apply`]: shaders with at least one clamp, clamped access sites, unhandled accesses.
pub fn totals() -> (u64, u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    (SHADERS.load(Relaxed), SITES.load(Relaxed), UNHANDLED.load(Relaxed))
}

/// [`clamp_heap_indices`] on a compiled shader when `on`; a copy of it as it was when not. Adds to [`totals`].
pub fn apply(c: &crate::Compiled, on: bool, limits: Limits) -> (crate::Compiled, Report) {
    use std::sync::atomic::Ordering::Relaxed;
    let mut out = c.clone();
    if !on {
        return (out, Report::default());
    }
    let (words, r) = clamp_heap_indices(&c.spirv.words, limits);
    out.spirv.words = words;
    if r.clamped > 0 {
        SHADERS.fetch_add(1, Relaxed);
        SITES.fetch_add(u64::from(r.clamped), Relaxed);
    }
    UNHANDLED.fetch_add(u64::from(r.unhandled), Relaxed);
    (out, r)
}

/// What the pass found in one module.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Accesses given a `UMin`.
    pub clamped: u32,
    /// Accesses with a constant index, left alone.
    pub constant: u32,
    /// Accesses to a heap variable the pass could not rewrite, left alone.
    pub unhandled: u32,
}

const OP_EXT_INST_IMPORT: u32 = 11;
const OP_EXT_INST: u32 = 12;
const OP_MEMORY_MODEL: u32 = 14;
const OP_TYPE_INT: u32 = 21;
const OP_TYPE_RUNTIME_ARRAY: u32 = 29;
const OP_TYPE_POINTER: u32 = 32;
const OP_CONSTANT: u32 = 43;
const OP_CONSTANT_NULL: u32 = 46;
const OP_FUNCTION: u32 = 54;
const OP_VARIABLE: u32 = 59;
const OP_ACCESS_CHAIN: u32 = 65;
const OP_IN_BOUNDS_ACCESS_CHAIN: u32 = 66;
const OP_PTR_ACCESS_CHAIN: u32 = 67;
const OP_IN_BOUNDS_PTR_ACCESS_CHAIN: u32 = 70;
const OP_DECORATE: u32 = 71;
const OP_MEMBER_DECORATE: u32 = 72;
const OP_DECORATION_GROUP: u32 = 73;
const OP_GROUP_DECORATE: u32 = 74;
const OP_GROUP_MEMBER_DECORATE: u32 = 75;
const OP_DECORATE_ID: u32 = 332;
const OP_DECORATE_STRING: u32 = 5632;
const DECORATION_BINDING: u32 = 33;
const DECORATION_DESCRIPTOR_SET: u32 = 34;
const DECORATION_NON_UNIFORM: u32 = 5300;
const SC_UNIFORM_CONSTANT: u32 = 0;
const SC_UNIFORM: u32 = 2;
const SC_STORAGE_BUFFER: u32 = 12;
/// `UMin` of GLSL.std.450.
const GLSL_UMIN: u32 = 38;
/// The set of the sampler heap (`Layout::SET_SAMPLER`).
const SAMPLER_SET: u32 = 2;
/// The heap sets are 0 to 7 (`Layout::SET_UAV_RAW` is the last).
const LAST_HEAP_SET: u32 = 7;

/// Opcodes whose words are `[op, result type, result id, ...]` and that can make a heap index. The pass types an
/// index only through these; an index made any other way is left unclamped and counted as unhandled.
fn defines_typed_value(op: u32) -> bool {
    matches!(
        op,
        12 // OpExtInst
        | 55 // OpFunctionParameter
        | 57 // OpFunctionCall
        | 61 // OpLoad
        | 83 // OpCompositeExtract
        | 85 // OpCopyObject
        | 113 | 114 // OpUConvert, OpSConvert
        | 124 // OpBitcast
        | 128..=132 // OpIAdd, OpFAdd, OpISub, OpFSub, OpIMul
        | 169 // OpSelect
        | 194..=200 // shifts, bitwise
        | 245 // OpPhi
    )
}

struct Ins {
    at: usize,
    len: usize,
}

fn instructions(words: &[u32]) -> Option<Vec<Ins>> {
    if words.len() < 5 || words[0] != 0x0723_0203 {
        return None;
    }
    let mut v = Vec::new();
    let mut i = 5;
    while i < words.len() {
        let n = (words[i] >> 16) as usize;
        if n == 0 || i + n > words.len() {
            return None;
        }
        v.push(Ins { at: i, len: n });
        i += n;
    }
    Some(v)
}

fn ins(op: u32, operands: &[u32]) -> Vec<u32> {
    let mut v = Vec::with_capacity(operands.len() + 1);
    v.push(op | ((operands.len() as u32 + 1) << 16));
    v.extend_from_slice(operands);
    v
}

/// Puts `UMin(index, last)` in front of every access chain that indexes a heap array with a non-constant index.
///
/// Returns the new module and what was found. A module that is not valid SPIR-V framing, or that has no
/// 32-bit unsigned integer type, is returned as it was with an empty report.
pub fn clamp_heap_indices(words: &[u32], limits: Limits) -> (Vec<u32>, Report) {
    let mut report = Report::default();
    let Some(list) = instructions(words) else { return (words.to_vec(), report) };
    let w = |i: &Ins| &words[i.at..i.at + i.len];
    let op_of = |i: &Ins| words[i.at] & 0xffff;

    // First scan: what the module declares.
    let mut u32_type = None;
    let mut glsl = None;
    let mut set_of = std::collections::HashMap::new();
    let mut non_uniform = std::collections::HashSet::new();
    let mut runtime_arrays = std::collections::HashSet::new();
    let mut pointer_to = std::collections::HashMap::new();
    let mut vars = Vec::new();
    let mut constants = std::collections::HashSet::new();
    let mut types_of = std::collections::HashMap::new();
    let mut annotations_end = None;
    let mut memory_model_at = None;
    let mut first_function_at = None;
    for (k, i) in list.iter().enumerate() {
        let s = w(i);
        match op_of(i) {
            OP_EXT_INST_IMPORT if s.len() >= 3 => {
                let name: Vec<u8> = s[2..].iter().flat_map(|x| x.to_le_bytes()).take_while(|&b| b != 0).collect();
                if name == b"GLSL.std.450" {
                    glsl = Some(s[1]);
                }
            }
            OP_MEMORY_MODEL => memory_model_at = Some(k),
            OP_TYPE_INT if s.len() >= 4 && s[2] == 32 && s[3] == 0 => u32_type = Some(s[1]),
            OP_TYPE_RUNTIME_ARRAY if s.len() >= 3 => {
                runtime_arrays.insert(s[1]);
            }
            OP_TYPE_POINTER if s.len() >= 4 => {
                pointer_to.insert(s[1], (s[2], s[3]));
            }
            OP_CONSTANT | OP_CONSTANT_NULL if s.len() >= 3 => {
                constants.insert(s[2]);
            }
            OP_VARIABLE if s.len() >= 4 => vars.push((s[1], s[2], s[3])),
            OP_DECORATE if s.len() >= 3 => {
                match s[2] {
                    DECORATION_DESCRIPTOR_SET if s.len() >= 4 => {
                        set_of.insert(s[1], s[3]);
                    }
                    DECORATION_NON_UNIFORM => {
                        non_uniform.insert(s[1]);
                    }
                    _ => {}
                }
            }
            op if defines_typed_value(op) && s.len() >= 3 => {
                types_of.insert(s[2], s[1]);
            }
            _ => {}
        }
        if matches!(
            op_of(i),
            OP_DECORATE | OP_MEMBER_DECORATE | OP_DECORATION_GROUP | OP_GROUP_DECORATE | OP_GROUP_MEMBER_DECORATE | OP_DECORATE_ID | OP_DECORATE_STRING
        ) {
            annotations_end = Some(k);
        }
        if op_of(i) == OP_FUNCTION && first_function_at.is_none() {
            first_function_at = Some(k);
        }
    }
    let _ = DECORATION_BINDING;
    let (Some(u32_type), Some(first_function_at), Some(memory_model_at)) = (u32_type, first_function_at, memory_model_at) else {
        return (words.to_vec(), report);
    };

    // The heap variables: a run-time array in one of the heap sets.
    let mut heap_var: std::collections::HashMap<u32, u32> = std::collections::HashMap::new();
    for (ptr_type, id, storage) in vars {
        if !matches!(storage, SC_UNIFORM_CONSTANT | SC_UNIFORM | SC_STORAGE_BUFFER) {
            continue;
        }
        let Some(&set) = set_of.get(&id) else { continue };
        if set > LAST_HEAP_SET {
            continue;
        }
        if pointer_to.get(&ptr_type).is_some_and(|&(_, pointee)| runtime_arrays.contains(&pointee)) {
            heap_var.insert(id, if set == SAMPLER_SET { limits.sampler } else { limits.resource });
        }
    }
    if heap_var.is_empty() {
        return (words.to_vec(), report);
    }

    // Second scan: which accesses need a clamp. The chains are listed in order with the index word to replace.
    let mut chains: Vec<(usize, u32, u32)> = Vec::new(); // (instruction number, index id, limit)
    for (k, i) in list.iter().enumerate() {
        let s = w(i);
        match op_of(i) {
            OP_ACCESS_CHAIN | OP_IN_BOUNDS_ACCESS_CHAIN if s.len() >= 5 => {
                let Some(&limit) = heap_var.get(&s[3]) else { continue };
                let idx = s[4];
                if constants.contains(&idx) {
                    report.constant += 1;
                } else if types_of.get(&idx) == Some(&u32_type) {
                    chains.push((k, idx, limit));
                } else {
                    report.unhandled += 1;
                }
            }
            OP_PTR_ACCESS_CHAIN | OP_IN_BOUNDS_PTR_ACCESS_CHAIN if s.len() >= 5 && heap_var.contains_key(&s[4]) => {
                report.unhandled += 1;
            }
            _ => {}
        }
    }
    if chains.is_empty() {
        return (words.to_vec(), report);
    }

    // New ids: the import (when absent), one constant per limit, one result per clamp.
    let mut next = words[3];
    let mut fresh = || {
        let id = next;
        next += 1;
        id
    };
    let import_id = glsl.unwrap_or_else(&mut fresh);
    let mut limit_ids: Vec<(u32, u32)> = Vec::new();
    for &(_, _, limit) in &chains {
        if !limit_ids.iter().any(|&(l, _)| l == limit) {
            limit_ids.push((limit, fresh()));
        }
    }
    let mut clamp_of: std::collections::HashMap<usize, u32> = std::collections::HashMap::new();
    for &(k, _, _) in &chains {
        clamp_of.insert(k, fresh());
    }

    let mut out = Vec::with_capacity(words.len() + chains.len() * 7 + 16);
    out.extend_from_slice(&words[..5]);
    out[3] = next;
    for (k, i) in list.iter().enumerate() {
        if k == memory_model_at && glsl.is_none() {
            let mut name = b"GLSL.std.450\0".to_vec();
            while !name.len().is_multiple_of(4) {
                name.push(0);
            }
            let mut ops = vec![import_id];
            ops.extend(name.chunks(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])));
            out.extend(ins(OP_EXT_INST_IMPORT, &ops));
        }
        if k == first_function_at {
            for &(limit, id) in &limit_ids {
                out.extend(ins(OP_CONSTANT, &[u32_type, id, limit]));
            }
        }
        if let Some(&new) = clamp_of.get(&k) {
            let s = w(i);
            let idx = s[4];
            let limit_id = limit_ids.iter().find(|&&(l, _)| l == chains.iter().find(|c| c.0 == k).map_or(0, |c| c.2)).map_or(0, |&(_, id)| id);
            out.extend(ins(OP_EXT_INST, &[u32_type, new, import_id, GLSL_UMIN, idx, limit_id]));
            let mut chain = s.to_vec();
            chain[4] = new;
            out.extend(chain);
        } else {
            out.extend_from_slice(w(i));
        }
        if Some(k) == annotations_end {
            // A clamp of a non-uniform index is non-uniform too.
            for &(ck, idx, _) in &chains {
                if non_uniform.contains(&idx) {
                    out.extend(ins(OP_DECORATE, &[clamp_of[&ck], DECORATION_NON_UNIFORM]));
                }
            }
        }
    }
    report.clamped = chains.len() as u32;
    (out, report)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAGIC: u32 = 0x0723_0203;

    /// A module with one heap variable (set `set`, binding 0, run-time array of `OpTypeSampledImage`-free `u32`
    /// storage), one function with a constant-index access and, when `dynamic`, a run-time-index access.
    struct Mod {
        words: Vec<u32>,
    }

    // Ids: 1 void, 2 fn type, 3 u32, 4 ptr to runtime array (storage buffer), 5 runtime array, 6 var, 7 const 3,
    // 8 function, 9 label, 10 load of the index from a second variable (push), 11 ptr to u32, 12 access chain const,
    // 13 access chain dynamic, 14 ptr push, 15 push var, 16 struct, 17 ptr to elem, 18 elem struct.
    fn module(set: u32, non_uniform: bool) -> Mod {
        let mut w = vec![MAGIC, 0x0001_0500, 0, 30, 0];
        w.extend(ins(17, &[1])); // Capability Shader
        w.extend(ins(14, &[0, 1])); // MemoryModel Logical GLSL450
        w.extend(ins(15, &[5, 8, 0x6e69_616d, 0, ])); // EntryPoint GLCompute %8 "main"
        w.extend(ins(16, &[8, 17, 1, 1, 1])); // ExecutionMode LocalSize 1 1 1
        w.extend(ins(71, &[6, DECORATION_DESCRIPTOR_SET, set]));
        w.extend(ins(71, &[6, DECORATION_BINDING, 0]));
        w.extend(ins(71, &[5, 6, 4])); // ArrayStride 4
        w.extend(ins(71, &[18, 2])); // Block
        w.extend(ins(72, &[18, 0, 35, 0])); // member 0 Offset 0
        if non_uniform {
            w.extend(ins(71, &[10, DECORATION_NON_UNIFORM]));
        }
        w.extend(ins(19, &[1])); // void
        w.extend(ins(33, &[2, 1])); // void fn
        w.extend(ins(21, &[3, 32, 0])); // u32
        w.extend(ins(30, &[18, 3])); // struct { u32 }
        w.extend(ins(29, &[5, 18])); // runtime array of struct
        w.extend(ins(32, &[4, 12, 5])); // ptr StorageBuffer runtime array
        w.extend(ins(59, &[4, 6, 12])); // var
        w.extend(ins(32, &[11, 12, 3])); // ptr to u32
        w.extend(ins(43, &[3, 7, 3])); // const 3
        w.extend(ins(43, &[3, 19, 0])); // const 0
        w.extend(ins(32, &[14, 9, 3])); // ptr PushConstant u32 (unused)
        w.extend(ins(54, &[1, 8, 0, 2]));
        w.extend(ins(248, &[9]));
        w.extend(ins(128, &[3, 10, 7, 7])); // %10 = IAdd 3 3 (a run-time looking value)
        w.extend(ins(65, &[11, 12, 6, 7, 19])); // constant index 3, member 0
        w.extend(ins(65, &[11, 13, 6, 10, 19])); // dynamic index
        w.extend(ins(253, &[]));
        w.extend(ins(56, &[]));
        Mod { words: w }
    }

    fn lim() -> Limits {
        Limits { resource: 1_245_183, sampler: 4095 }
    }

    fn ops(words: &[u32]) -> Vec<(u32, Vec<u32>)> {
        instructions(words).unwrap().iter().map(|i| (words[i.at] & 0xffff, words[i.at + 1..i.at + i.len].to_vec())).collect()
    }

    #[test]
    fn a_dynamic_index_goes_through_umin_and_a_constant_one_does_not() {
        let m = module(7, false);
        let (out, r) = clamp_heap_indices(&m.words, lim());
        assert_eq!(r, Report { clamped: 1, constant: 1, unhandled: 0 });
        let o = ops(&out);
        // The import, one constant of the limit, one UMin.
        assert_eq!(o.iter().filter(|(op, _)| *op == OP_EXT_INST_IMPORT).count(), 1);
        assert!(o.iter().any(|(op, a)| *op == OP_CONSTANT && a[2] == 1_245_183));
        let umin = o.iter().position(|(op, a)| *op == OP_EXT_INST && a[3] == GLSL_UMIN).expect("a UMin");
        // It reads the dynamic index (%10) and the limit constant, and the access chain after it uses its result.
        let (_, u) = &o[umin];
        assert_eq!(u[4], 10);
        let limit_const = o.iter().find(|(op, a)| *op == OP_CONSTANT && a[2] == 1_245_183).unwrap().1[1];
        assert_eq!(u[5], limit_const);
        let (op, chain) = &o[umin + 1];
        assert_eq!(*op, OP_ACCESS_CHAIN);
        assert_eq!(chain[3], u[1], "the chain indexes with the clamp");
        // The constant-index chain is the original instruction.
        assert!(o.iter().any(|(op, a)| *op == OP_ACCESS_CHAIN && a[3] == 7));
        // The id bound grew by the import, the constant and the clamp.
        assert_eq!(out[3], 30 + 3);
    }

    #[test]
    fn the_sampler_set_gets_the_sampler_limit() {
        let m = module(SAMPLER_SET, false);
        let (out, r) = clamp_heap_indices(&m.words, lim());
        assert_eq!(r.clamped, 1);
        assert!(ops(&out).iter().any(|(op, a)| *op == OP_CONSTANT && a[2] == 4095));
        assert!(!ops(&out).iter().any(|(op, a)| *op == OP_CONSTANT && a[2] == 1_245_183));
    }

    #[test]
    fn a_set_outside_the_heap_sets_is_left_alone() {
        for set in [8, 9] {
            let m = module(set, false);
            let (out, r) = clamp_heap_indices(&m.words, lim());
            assert_eq!(out, m.words, "set {set}");
            assert_eq!(r, Report::default());
        }
    }

    #[test]
    fn a_non_uniform_index_gives_a_non_uniform_clamp() {
        let m = module(0, true);
        let (out, _) = clamp_heap_indices(&m.words, lim());
        let o = ops(&out);
        let clamp = o.iter().find(|(op, a)| *op == OP_EXT_INST && a[3] == GLSL_UMIN).unwrap().1[1];
        assert!(o.iter().any(|(op, a)| *op == OP_DECORATE && a[0] == clamp && a[1] == DECORATION_NON_UNIFORM));
    }

    #[test]
    fn an_existing_glsl_import_is_reused() {
        let m = module(0, false);
        // Add an import with id 29 before the memory model.
        let mut w = m.words[..5].to_vec();
        let list = instructions(&m.words).unwrap();
        for (k, i) in list.iter().enumerate() {
            if k == 1 {
                let mut ops = vec![29];
                ops.extend(b"GLSL.std.450\0\0\0\0".chunks(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])));
                w.extend(ins(OP_EXT_INST_IMPORT, &ops));
            }
            w.extend_from_slice(&m.words[i.at..i.at + i.len]);
        }
        let (out, r) = clamp_heap_indices(&w, lim());
        assert_eq!(r.clamped, 1);
        assert_eq!(ops(&out).iter().filter(|(op, _)| *op == OP_EXT_INST_IMPORT).count(), 1);
        assert!(ops(&out).iter().any(|(op, a)| *op == OP_EXT_INST && a[2] == 29));
    }

    #[test]
    fn a_module_with_no_heap_access_is_unchanged() {
        let mut w = module(0, false).words;
        // Turn the heap variable's set into 9 so that nothing is a heap array.
        let at = w.iter().position(|&x| x == (71 | (4 << 16))).unwrap();
        w[at + 3] = 9;
        let (out, r) = clamp_heap_indices(&w, lim());
        assert_eq!(out, w);
        assert_eq!(r, Report::default());
    }

    #[test]
    fn broken_framing_is_returned_as_it_was() {
        let mut w = module(0, false).words;
        w.push(0x0005_0000);
        let (out, r) = clamp_heap_indices(&w, lim());
        assert_eq!(out, w);
        assert_eq!(r, Report::default());
    }
}
