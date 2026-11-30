//! Vertex-to-pixel (and mesh-to-pixel) interface check on SPIR-V: every `Location` input of the pixel
//! shader must have an output at the same location of the earlier stage with at least as many components.
//! The driver links pipelines without telling the caller about a mismatch, so this is the only check.

use std::collections::{BTreeMap, HashMap};

const OP_TYPE_INT: u32 = 21;
const OP_TYPE_FLOAT: u32 = 22;
const OP_TYPE_VECTOR: u32 = 23;
const OP_TYPE_ARRAY: u32 = 28;
const OP_TYPE_POINTER: u32 = 32;
const OP_VARIABLE: u32 = 59;
const OP_DECORATE: u32 = 71;
const DEC_BUILTIN: u32 = 11;
const DEC_LOCATION: u32 = 30;
const STORAGE_INPUT: u32 = 1;
const STORAGE_OUTPUT: u32 = 3;

/// Location to component count of the stage inputs and outputs of a module.
pub fn locations(words: &[u32]) -> (BTreeMap<u32, u32>, BTreeMap<u32, u32>) {
    let mut comps: HashMap<u32, u32> = HashMap::new();
    let mut elem: HashMap<u32, u32> = HashMap::new();
    let mut ptr: HashMap<u32, u32> = HashMap::new();
    let mut loc: HashMap<u32, u32> = HashMap::new();
    let mut builtin: std::collections::HashSet<u32> = Default::default();
    let mut vars: Vec<(u32, u32, u32)> = Vec::new();
    let mut i = 5;
    while i < words.len() {
        let op = words[i] & 0xffff;
        let n = (words[i] >> 16) as usize;
        if n == 0 || i + n > words.len() {
            break;
        }
        let w = &words[i..i + n];
        match op {
            OP_TYPE_INT | OP_TYPE_FLOAT if n >= 2 => {
                comps.insert(w[1], 1);
            }
            OP_TYPE_VECTOR if n >= 4 => {
                comps.insert(w[1], w[3]);
            }
            OP_TYPE_ARRAY if n >= 4 => {
                elem.insert(w[1], w[2]);
            }
            OP_TYPE_POINTER if n >= 4 => {
                ptr.insert(w[1], w[3]);
            }
            OP_VARIABLE if n >= 4 => vars.push((w[1], w[2], w[3])),
            OP_DECORATE if n >= 3 => match w[2] {
                DEC_LOCATION if n >= 4 => {
                    loc.insert(w[1], w[3]);
                }
                DEC_BUILTIN => {
                    builtin.insert(w[1]);
                }
                _ => {}
            },
            _ => {}
        }
        i += n;
    }
    let (mut ins, mut outs) = (BTreeMap::new(), BTreeMap::new());
    for (ty, id, storage) in vars {
        if builtin.contains(&id) || !matches!(storage, STORAGE_INPUT | STORAGE_OUTPUT) {
            continue;
        }
        let Some(&l) = loc.get(&id) else { continue };
        let mut t = ptr.get(&ty).copied().unwrap_or(0);
        if let Some(e) = elem.get(&t) {
            t = *e;
        }
        let c = comps.get(&t).copied().unwrap_or(1);
        if storage == STORAGE_INPUT { ins.insert(l, c) } else { outs.insert(l, c) };
    }
    (ins, outs)
}

/// Checks the pixel shader's inputs against the earlier stage's outputs. `Err` names the first problem.
pub fn check(earlier: &[u32], pixel: &[u32]) -> Result<(), String> {
    let (_, outs) = locations(earlier);
    let (ins, _) = locations(pixel);
    for (l, c) in ins {
        match outs.get(&l) {
            None => return Err(format!("pixel input at location {l} has no output at that location")),
            Some(o) if *o < c => return Err(format!("pixel input at location {l} wants {c} components, the output has {o}")),
            _ => {}
        }
    }
    Ok(())
}
