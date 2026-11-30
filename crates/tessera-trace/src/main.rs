//! `tessera-trace`: checks, counts and prints trace files, and makes a synthetic one.
//!
//! Traces hold game data. This tool never prints memory or shader bytes: only sizes and hashes.

mod deep;
mod heaps;

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use tessera_proto::any::AnyCall;
use tessera_proto::chunk::{ChunkKind, ShaderEntries};
use tessera_proto::memory::PageEntries;
use tessera_proto::object::ObjectId;
use tessera_proto::reader::{IoSink, Reader, TraceError, payload_words};
use tessera_proto::record::{OpClass, Opcode, RecordReader};
use tessera_proto::scan::{Scan, scan_path};
use tessera_proto::synth::write_synthetic;

const HELP: &str = "\
tessera-trace: check, count and print trace files

usage:
  tessera-trace check <file>                       validate everything; exit 1 on damage
  tessera-trace stats <file>                       counts: calls by opcode, draws per frame, lists,
                                                   submissions, objects, shaders, memory, mappings
  tessera-trace dump <file> [--frame N] [--list ID]
                                                   records as text; no flag: header, chunks, shaders
                                                   --frame N: the timeline of frame N and the lists it runs
                                                   --list ID: one list recording
  tessera-trace synth <out>                        write a small synthetic trace made of our own data
  tessera-trace synth --scene <name> <out>         write a synthetic scene for the replay renderer: triangle, grid,
                                                   aliased or compute (all made of our own data)
  tessera-trace --help                             this text

Frame 0 is everything before the CaptureStart record (objects, mappings, the snapshot); frame k is the
timeline after present k-1 up to present k. A relative <file> is looked up under TESSERA_DATA_DIR when
it is set and the file is not found as given. Traces hold game data and live outside the repository.
";

/// A relative path is taken from `TESSERA_DATA_DIR` when that is set and the path does not exist.
fn resolve(arg: &str) -> PathBuf {
    let p = Path::new(arg);
    match (p.is_relative(), std::env::var_os("TESSERA_DATA_DIR")) {
        (true, Some(dir)) if !p.exists() => Path::new(&dir).join(p),
        _ => p.to_path_buf(),
    }
}

/// An output path: relative paths go under `TESSERA_DATA_DIR` when it is set.
fn resolve_out(arg: &str) -> PathBuf {
    let p = Path::new(arg);
    match (p.is_relative(), std::env::var_os("TESSERA_DATA_DIR")) {
        (true, Some(dir)) => Path::new(&dir).join(p),
        _ => p.to_path_buf(),
    }
}

fn load(arg: &str) -> Result<(PathBuf, Scan), String> {
    let path = resolve(arg);
    let scan = scan_path(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok((path, scan))
}

/// True for the two findings that mean "the recording stopped here" and not "the data is wrong".
fn is_cut_note(p: &str) -> bool {
    p.contains("the file ends inside a chunk") || p.contains("has no Index chunk")
}

fn check(arg: &str) -> Result<bool, String> {
    let (path, s) = load(arg)?;
    let msgs: Vec<String> = s.problems.iter().map(ToString::to_string).collect();
    let cut = msgs.iter().any(|m| is_cut_note(m));
    let damage: Vec<&String> = msgs.iter().filter(|m| !is_cut_note(m)).collect();
    for p in &damage {
        println!("damage: {p}");
    }
    if cut {
        let finished = s.header.flags & tessera_proto::trace::FLAG_FINISHED != 0;
        println!(
            "cut short: the recording stops after {} whole chunks; header finished flag {}; no Index chunk. Read as a prefix: not damage.",
            s.directory.len(),
            finished
        );
        for m in msgs.iter().filter(|m| is_cut_note(m)) {
            println!("  note: {m}");
        }
    }
    let by_kind = deep::damage_kinds(&msgs);
    if !damage.is_empty() {
        for (k, n) in &by_kind {
            if !k.contains("cut short") {
                println!("  {n:>6} x {k}");
            }
        }
        if let Ok(d) = deep::analyze(&path) {
            for ((kind, op), (ids, uses)) in d.missing_objects() {
                println!("  {ids:>6} {kind} ids named first by {op} and never created ({uses} uses)");
            }
        }
    }
    let clean = damage.is_empty();
    if clean {
        println!(
            "{}: ok{}, {} chunks, {} bytes, {} frames, {} draws, {} shaders",
            path.display(),
            if cut { " as a cut-short prefix" } else { "" },
            s.directory.len(),
            s.stats.file_bytes,
            s.header.frames,
            s.stats.draws(),
            s.stats.shaders
        );
    } else {
        println!("{}: {} problems{}", path.display(), damage.len(), if cut { " (and cut short)" } else { "" });
    }
    Ok(clean)
}

fn obj(id: ObjectId) -> String {
    match id.kind() {
        Some(k) => format!("{k:?}#{}", id.index()),
        None if id.is_null() => "null".into(),
        None => format!("?{:#x}", id.0),
    }
}

fn mib(bytes: u64) -> String {
    format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
}

fn stats(arg: &str) -> Result<bool, String> {
    let (path, s) = load(arg)?;
    let st = &s.stats;
    let h = &s.header;
    let mut o = String::new();
    let _ = writeln!(o, "file                 {} ({} bytes)", path.display(), st.file_bytes);
    let _ = writeln!(
        o,
        "header               version {}, flags {:#x}, page size {}, descriptor encoding {}, finished {}",
        h.version,
        h.flags,
        h.page_size,
        h.descriptor_encoding,
        h.flags & tessera_proto::trace::FLAG_FINISHED != 0
    );
    let _ = writeln!(o, "chunks               {} in all", s.directory.len());
    for k in ChunkKind::ALL {
        let _ = writeln!(o, "  {:<10}         {:>8} chunks {:>14} bytes", k.name(), st.chunks[k as usize], st.chunk_bytes[k as usize]);
    }
    if st.chunks[0] > 0 {
        let _ = writeln!(o, "  unknown kinds      {:>8} chunks {:>14} bytes", st.chunks[0], st.chunk_bytes[0]);
    }
    let _ = writeln!(o, "lists                {} recordings, {} list records", st.recordings, st.list_records);
    let _ = writeln!(o, "timeline             {} records", st.timeline_records);
    let _ = writeln!(o, "submissions          {} executes, {} signals, {} waits, {} presents",
        st.count(Opcode::Execute), st.count(Opcode::Signal), st.count(Opcode::Wait), st.count(Opcode::Present) + st.count(Opcode::PresentPlanes));
    let _ = writeln!(o, "draws                {} direct, {} dispatches, {} indirect", st.draws(), st.dispatches(), st.count(Opcode::ExecuteIndirect));
    let _ = writeln!(o, "objects created      {}, released {}", st.objects_by_kind.iter().sum::<u64>(), st.released);
    for (i, n) in st.objects_by_kind.iter().enumerate().skip(1) {
        if *n > 0 {
            let name = tessera_proto::object::ObjectKind::from_u8(i as u8).map(|k| format!("{k:?}")).unwrap_or_default();
            let _ = writeln!(o, "  {name:<18} {n:>8}");
        }
    }
    let _ = writeln!(o, "shaders              {} containers, {} bytes", st.shaders, st.shader_bytes);
    let _ = writeln!(o, "snapshot             {} page entries, {} ({} bytes)", st.snapshot_pages, mib(st.snapshot_bytes), st.snapshot_bytes);
    let _ = writeln!(o, "deltas               {} page entries in {} later epochs, {} ({} bytes)", st.delta_pages, st.epochs.saturating_sub(1), mib(st.delta_bytes), st.delta_bytes);
    let _ = writeln!(o, "mapping changes      {} (map, scatter, unmap, alias)", st.mapping_changes);
    let _ = writeln!(o, "views defined        {}", st.views_defined);
    let _ = writeln!(o, "calls by opcode");
    let mut rows: Vec<(Opcode, u64)> = Opcode::ALL.iter().map(|op| (*op, st.count(*op))).filter(|r| r.1 > 0).collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.name().cmp(b.0.name())));
    for (op, n) in rows {
        let _ = writeln!(o, "  {:<36} {:>10}", op.name(), n);
    }
    let _ = writeln!(o, "frames (0 is the state before CaptureStart)");
    let _ = writeln!(o, "  {:>5} {:>8} {:>10} {:>12} {:>8} {:>11} {:>9} {:>9}", "frame", "executes", "recordings", "list records", "draws", "dispatches", "indirect", "timeline");
    for (i, f) in st.frames.iter().enumerate() {
        let _ = writeln!(
            o,
            "  {i:>5} {:>8} {:>10} {:>12} {:>8} {:>11} {:>9} {:>9}",
            f.executes, f.recordings, f.list_records, f.draws, f.dispatches, f.indirect, f.timeline_records
        );
    }
    print!("{o}");
    let msgs: Vec<String> = s.problems.iter().map(ToString::to_string).collect();
    let cut = msgs.iter().any(|m| is_cut_note(m));
    let damage = msgs.iter().filter(|m| !is_cut_note(m)).count();
    if cut {
        println!("cut short            yes: the file stops inside or after chunk {} with no Index chunk; everything above is read from the whole chunks before the cut", s.directory.len());
    }
    match deep::analyze(&path) {
        Ok(d) => print_deep(&d),
        Err(e) => println!("(second pass failed: {e})"),
    }
    if damage > 0 {
        println!("{damage} problems found; run `tessera-trace check` to see them");
    }
    Ok(damage == 0)
}

fn print_deep(d: &deep::Deep) {
    use deep::{format_name, subobject_name};
    let mut o = String::new();
    let _ = writeln!(o, "list records by opcode (recordings only, {} records)", d.list_hist.values().sum::<u64>());
    let mut rows: Vec<_> = d.list_hist.iter().collect();
    rows.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    for (op, n) in rows {
        let _ = writeln!(o, "  {op:<36} {n:>10}");
    }
    let total: u64 = d.pipeline_kinds.values().sum();
    let _ = writeln!(o, "pipelines by creation kind and stage set ({total} definitions)");
    for ((kind, set), n) in &d.pipeline_kinds {
        let distinct = d.distinct_sets.get(set).map_or(0, |s| s.len());
        let _ = writeln!(o, "  {kind:<14} {set:<14} {n:>8}   distinct shader sets {distinct}");
    }
    let _ = writeln!(o, "  distinct shader hashes named by pipelines {}; distinct whole states (subobjects without shaders) {}", d.hashes_in_pipelines.len(), d.distinct_states.len());
    let _ = writeln!(o, "pipeline state subobjects (kind, definitions holding it, distinct byte lengths)");
    for (k, (n, lens)) in &d.subobjects {
        let l: Vec<String> = lens.iter().map(|(len, c)| format!("{len}b x{c}")).collect();
        let _ = writeln!(o, "  {:<16} {n:>8}   {}", subobject_name(*k), l.join(", "));
    }
    let _ = writeln!(o, "resources by (dimension, how it got memory); dimension 1 buffer, 2 1D, 3 2D, 4 3D; how 0 committed, 1 placed in a heap, 2 at a title address");
    let mut tot = (0u64, 0u64);
    for ((dim, how), t) in &d.resource_kinds {
        let _ = writeln!(o, "  dimension {dim} how {how}: {:>7} resources {:>16} bytes ({})", t.count, t.bytes, mib(t.bytes));
        tot.0 += t.count;
        tot.1 += t.bytes;
    }
    let _ = writeln!(o, "  total {} resources, {} bytes ({}); {} with address 0", tot.0, tot.1, mib(tot.1), d.resources_without_address);
    let _ = writeln!(o, "texture resources by format");
    let mut rows: Vec<_> = d.texture_formats.iter().collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.1.bytes));
    for (f, t) in rows {
        let _ = writeln!(o, "  {:<24} {:>7} resources {:>16} bytes", format_name(*f), t.count, t.bytes);
    }
    let layouts: Vec<String> = d.texture_layouts.iter().map(|(l, n)| format!("{l:#x} x{n}")).collect();
    let _ = writeln!(o, "texture layout fields: {}", layouts.join(", "));
    let flags: Vec<String> = d.resource_flags.iter().map(|(l, n)| format!("{l:#x} x{n}")).collect();
    let _ = writeln!(o, "resource flag words: {}", flags.join(", "));
    let _ = writeln!(o, "views defined by kind (0 constant, 1 shader, 2 unordered, 3 sampler, 4 console sampler, 5 placed)");
    for (k, n) in &d.view_kinds {
        let _ = writeln!(o, "  kind {k}: {n}");
    }
    let _ = writeln!(o, "view definitions {} in the trace, {} distinct by (kind, resource, counter, has description, words)", d.view_total_distinct.0, d.view_total_distinct.1);
    let last = d.view_frames.len().saturating_sub(1);
    for (i, (n, distinct)) in d.view_frames.iter().enumerate() {
        let distinct = if i == last { &(d.view_seen_frame.len() as u64) } else { distinct };
        let _ = writeln!(o, "  present window {i}: {n} definitions, {distinct} distinct within it");
    }
    let _ = writeln!(o, "shader/unordered views by (kind, resource, view dimension word 1, has description); dimension 1 buffer, 4 2D, 5 2D array, 8 3D, 9 cube");
    for ((k, what, dim, has), n) in &d.view_dims {
        let dims = match *dim {
            u32::MAX => "no description".to_string(),
            x if x == u32::MAX - 1 => "no description".to_string(),
            x => x.to_string(),
        };
        let _ = writeln!(o, "  kind {k} {what:<17} dimension {dims:<14} has_desc {has}: {n}");
    }
    let _ = writeln!(o, "view description layouts tested against the resources the views name (fit = range inside the resource)");
    for (name, (ok, bad)) in &d.layout_checks {
        let _ = writeln!(o, "  {name}: {ok} fit, {bad} do not");
    }
    let _ = writeln!(o, "placed-view shapes {} by (unordered, resource dimension, view dimension)", d.shapes);
    for ((u, rd, vd), n) in &d.shape_dims {
        let _ = writeln!(o, "  unordered {u} resource dimension {rd} view dimension {vd}: {n}");
    }
    let mut rows: Vec<_> = d.view_formats.iter().collect();
    rows.sort_by(|a, b| b.1.cmp(a.1));
    let f: Vec<String> = rows.iter().take(12).map(|(f, n)| format!("{} x{n}", format_name(**f))).collect();
    let _ = writeln!(o, "most common view formats: {}", f.join(", "));
    let _ = writeln!(o, "descriptor heaps (kind, count, slot bytes, flags): {:?}", d.heaps);
    let _ = writeln!(o, "command signatures (stride, argument types): {:?}", d.signatures);
    let _ = writeln!(o, "ExecuteIndirect by (signature id, has count buffer, max count): uses");
    for ((sig, has, max), n) in &d.indirect_uses {
        let _ = writeln!(o, "  signature {:#x} count buffer {has} max {max}: {n}", sig);
    }
    for (op, (n, big)) in &d.dispatch_sizes {
        let _ = writeln!(o, "  {op}: {n} records, largest group count {big}");
    }
    let _ = writeln!(o, "distinct root signatures bound by lists: {}", d.root_signatures_bound.len());
    let m = &d.mem;
    let ms = m.summary();
    let _ = writeln!(o, "page table at the end of the readable part ({} mapping operations; {} slots mapped when CaptureStart came)", m.map_ops, m.slots_at_capture_start.map_or("no".to_string(), |n| n.to_string()));
    let _ = writeln!(o, "  slots mapped {} ({}), of them private ids {} and physical page numbers {}", ms.mapped_slots, mib(ms.mapped_slots * 65536), ms.private_slots, ms.physical_slots);
    let _ = writeln!(o, "  distinct ids shown {}; ids shown at more than one address {} ({} extra slots, at most {} addresses for one id)", ms.distinct_ids, ms.aliased_ids, ms.alias_extra_slots, ms.max_alias);
    let _ = writeln!(o, "  contiguous runs of mapped addresses {}; largest run {} pages ({}); lowest {:#x}, highest end {:#x} (span {:.1} GiB)", ms.runs, ms.largest_run, mib(ms.largest_run * 65536), ms.min_address, ms.max_address, (ms.max_address - ms.min_address) as f64 / (1u64 << 30) as f64);
    let _ = writeln!(o, "  allocated ids {} (private ids reserved {}); maps naming an id nobody allocated {}", m.allocated.len(), m.private_ids, m.maps_of_unallocated);
    let _ = writeln!(o, "  snapshot: {} ids have an epoch 0 entry ({} pieces, {} ZERO entries, {} entries with fewer than 16 pieces); {} later-epoch ids", m.snapshot_ids.len(), m.snapshot_pieces, m.snapshot_zero_entries, m.snapshot_partial_entries, m.delta_ids.len());
    let _ = writeln!(o, "  shown ids with no snapshot entry {} (header flag 'snapshot complete' is read from the header above); slots whose id has data {}; snapshot ids shown nowhere {}; snapshot ids not allocated {}", ms.ids_without_snapshot, ms.slots_with_snapshot_data, ms.snapshot_ids_not_mapped, ms.snapshot_ids_not_allocated);
    let miss = d.missing_objects();
    let _ = writeln!(o, "objects named and never created (by kind, first naming opcode: ids, uses)");
    for ((k, op), (ids, uses)) in &miss {
        let _ = writeln!(o, "  {k:<16} {op:<36} {ids:>6} ids {uses:>8} uses");
    }
    if miss.is_empty() {
        let _ = writeln!(o, "  none");
    }
    if let Some(c) = &d.cut {
        let _ = writeln!(o, "second pass stopped at: {c}");
    }
    print!("{o}");
}

/// One printed record of a stream.
fn record_line(word: usize, rec: &tessera_proto::record::Record<'_>) -> String {
    let body = match AnyCall::decode(rec.opcode, rec.args) {
        Some(c) => format!("{:?}", c.inner()),
        None => format!("<{} argument words do not fit the layout>", rec.args.len()),
    };
    format!("{word:>8}  {:<32} on {:<18} {body}", rec.opcode.name(), obj(rec.object()))
}

fn open(path: &Path) -> Result<Reader<std::io::BufReader<std::fs::File>>, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Reader::new(std::io::BufReader::with_capacity(1 << 20, f)).map_err(|e| format!("{}: {e}", path.display()))
}

/// The next chunk, or `None` at the end of the file or at the cut of a file that stops inside a chunk
/// (the cut is printed once as a note, not as an error).
fn next_or_cut<R: std::io::Read>(r: &mut Reader<R>, payload: &mut Vec<u8>) -> Option<tessera_proto::reader::ChunkInfo> {
    match r.next(payload) {
        Ok(c) => c,
        Err(e) => {
            println!("(cut short: {e}; chunks before it are read)");
            None
        }
    }
}

fn dump_default(path: &Path) -> Result<(), String> {
    let mut r = open(path)?;
    let h = *r.header();
    println!("{h:#?}");
    println!("{:>12} {:>5} {:<8} {:>9} {:>12} {:>12}", "offset", "seq", "kind", "tag", "stored", "raw");
    let mut payload = Vec::new();
    let mut shaders = Vec::new();
    loop {
        let c = match r.next(&mut payload) {
            Ok(Some(c)) => c,
            Ok(None) => break,
            Err(e) => {
                println!("(cut short: {e}; chunks before it are listed)");
                break;
            }
        };
        let name = c.kind().map_or("unknown", |k| k.name());
        println!("{:>12} {:>5} {:<8} {:>9} {:>12} {:>12}", c.offset, c.header.seq, name, c.header.tag, c.header.stored_len, c.header.raw_len);
        if c.kind() == Some(ChunkKind::Shaders) && c.header.codec == 0 {
            for e in ShaderEntries::new(&payload).flatten() {
                shaders.push((e.header.hash, e.header.stage, e.header.len));
            }
        }
    }
    println!("shaders: {}", shaders.len());
    for (hash, stage, len) in shaders {
        let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
        println!("  {hex} stage {stage} {len} bytes");
    }
    Ok(())
}

/// Prints the records of a Records payload, naming the first record's word as `first_word`.
fn print_records(payload: &[u8], keep: &mut dyn FnMut(&tessera_proto::record::Record<'_>) -> bool) -> Result<(), TraceError> {
    let words = payload_words(payload).ok_or_else(|| TraceError::other(0, "a Records payload is not whole words"))?;
    let mut w = 0usize;
    for rec in RecordReader::new(&words) {
        match rec {
            Ok(rec) => {
                if keep(&rec) {
                    println!("{}", record_line(w, &rec));
                }
                w += rec.header.words as usize;
            }
            Err(e) => {
                println!("damage: {e}");
                break;
            }
        }
    }
    Ok(())
}

fn dump(arg: &str, frame: Option<u64>, list: Option<u32>) -> Result<(), String> {
    let path = resolve(arg);
    if frame.is_none() && list.is_none() {
        return dump_default(&path);
    }
    let mut payload = Vec::new();
    let mut want_lists: Vec<u32> = Vec::new();
    if let Some(n) = frame {
        // Pass 1: the timeline, with frame numbers as the scan counts them.
        let mut r = open(&path)?;
        let mut cur = 0u64;
        let mut started = false;
        let mut epochs: BTreeMap<u32, (u64, u64)> = BTreeMap::new();
        let mut printed: HashSet<u64> = HashSet::new();
        println!("frame {n}");
        let mut chunks_in = Vec::new();
        while let Some(c) = next_or_cut(&mut r, &mut payload) {
            match c.kind() {
                Some(ChunkKind::Pages) => {
                    let e = epochs.entry(c.header.tag).or_default();
                    for p in PageEntries::new(&payload).flatten() {
                        e.0 += 1;
                        e.1 += p.data.len() as u64;
                    }
                }
                Some(ChunkKind::Records) if c.header.tag == 0 => chunks_in.push(payload.clone()),
                _ => {}
            }
        }
        let mut w_total = 0u64;
        for chunk in chunks_in {
            let words = payload_words(&chunk).ok_or("a timeline payload is not whole words")?;
            let mut w = 0usize;
            for rec in RecordReader::new(&words).flatten() {
                let here = cur == n;
                if here {
                    println!("{}", record_line(w, &rec));
                    printed.insert(w_total + w as u64);
                    if let Some(AnyCall::Execute(e)) = AnyCall::decode(rec.opcode, rec.args) {
                        want_lists.extend(e.recordings.iter());
                    }
                    if let Some(AnyCall::MemSync(s)) = AnyCall::decode(rec.opcode, rec.args) {
                        let (pages, bytes) = epochs.get(&s.epoch).copied().unwrap_or((0, 0));
                        println!("          (epoch {}: {pages} page entries, {bytes} bytes of page data, not printed)", s.epoch);
                    }
                }
                match AnyCall::decode(rec.opcode, rec.args) {
                    Some(AnyCall::CaptureStart(_)) => {
                        started = true;
                        cur += 1;
                    }
                    Some(AnyCall::Present(_)) if started => cur += 1,
                    _ => {}
                }
                w += rec.header.words as usize;
            }
            w_total += w as u64;
        }
        if printed.is_empty() {
            println!("(no records in this frame; the trace has frames 0 to {})", cur.saturating_sub(1));
        }
    }
    if let Some(id) = list {
        want_lists = vec![id];
    }
    if want_lists.is_empty() {
        return Ok(());
    }
    want_lists.sort_unstable();
    want_lists.dedup();
    // Pass 2: the recordings, in file order, chunk by chunk.
    let mut r = open(&path)?;
    let mut last = None;
    while let Some(c) = next_or_cut(&mut r, &mut payload) {
        if c.kind() == Some(ChunkKind::Records) && c.header.tag != 0 && want_lists.contains(&c.header.tag) {
            if last != Some(c.header.tag) {
                println!("recording {}", c.header.tag);
                last = Some(c.header.tag);
            }
            print_records(&payload, &mut |rec| rec.opcode.class() == OpClass::List).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn synth(out: &str) -> Result<(), String> {
    let path = resolve_out(out);
    let f = std::fs::File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    write_synthetic(IoSink(std::io::BufWriter::new(f))).map_err(|e| format!("{}: {e}", path.display()))?;
    let s = scan_path(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    println!("{}: wrote a synthetic trace, {} chunks, {} bytes, {} problems", path.display(), s.directory.len(), s.stats.file_bytes, s.problems.len());
    if s.is_clean() { Ok(()) } else { Err("the synthetic trace does not check clean".into()) }
}

fn synth_scene(name: &str, out: &str) -> Result<(), String> {
    let path = resolve_out(out);
    let (bytes, frames) = tessera_render::scenes::scene(name).map_err(|e| e.to_string())?;
    std::fs::write(&path, &bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    let s = scan_path(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    println!("{}: wrote scene {name}, {} frames, {} chunks, {} bytes, {} problems", path.display(), frames.len(), s.directory.len(), s.stats.file_bytes, s.problems.len());
    if s.is_clean() { Ok(()) } else { Err("the scene does not check clean".into()) }
}

fn parse_dump(args: &[&str]) -> Result<(String, Option<u64>, Option<u32>), String> {
    let mut file = None;
    let (mut frame, mut list) = (None, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match *a {
            "--frame" => frame = Some(it.next().and_then(|v| v.parse().ok()).ok_or("--frame needs a number")?),
            "--list" => list = Some(it.next().and_then(|v| v.parse().ok()).ok_or("--list needs a number")?),
            f if !f.starts_with('-') && file.is_none() => file = Some(f.to_string()),
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    Ok((file.ok_or("dump needs a file")?, frame, list))
}

fn fail(e: String) -> ExitCode {
    eprintln!("tessera-trace: {e}");
    ExitCode::from(1)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        [] | ["--help"] | ["-h"] | ["help"] => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        ["check", file] => match check(file) {
            Ok(true) => ExitCode::SUCCESS,
            Ok(false) => ExitCode::from(1),
            Err(e) => fail(e),
        },
        ["stats", file] => match stats(file) {
            Ok(true) => ExitCode::SUCCESS,
            Ok(false) => ExitCode::from(1),
            Err(e) => fail(e),
        },
        ["writes", file] => match heaps::run_writes(&resolve(file)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => fail(e),
        },
        ["tables", file] => match heaps::run_tables(&resolve(file)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => fail(e),
        },
        ["heaps", file] => match heaps::run(&resolve(file), None) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => fail(e),
        },
        ["heaps", file, "--dump", dir] => match heaps::run(&resolve(file), Some(Path::new(dir))) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => fail(e),
        },
        ["dump", rest @ ..] => match parse_dump(rest).and_then(|(f, fr, l)| dump(&f, fr, l)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => fail(e),
        },
        ["synth", "--scene", name, out] => match synth_scene(name, out) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => fail(e),
        },
        ["synth", out] => match synth(out) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => fail(e),
        },
        other => {
            eprintln!("tessera-trace: unknown arguments {other:?}\n\n{HELP}");
            ExitCode::from(2)
        }
    }
}
