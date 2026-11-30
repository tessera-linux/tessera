//! The live link against the synthetic scenes (`docs/research/21-live-link.md`).
//!
//! - `batches_carry_the_same_records_as_the_file_path` is pure CPU: the batches made from a scene's timeline hold
//!   exactly the records the file path walks (definitions, queue records and the recordings of every `Execute`).
//! - `live_path_draws_the_triangle_scene` makes a Vulkan device (it is `#[ignore]`d; the coordinator runs it on the
//!   card with `--ignored`): the scene's timeline goes through `Live::submit` with title memory modelled in the test
//!   and read by address through the copy stage, and the presented pictures are compared with the scene's promise.

#![cfg_attr(not(feature = "dxil-spirv"), allow(dead_code, unused_imports))]

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use tessera_proto::any::AnyCall;
use tessera_proto::memory::{PIECE_BYTES, PageEntries, PageEntryHeader, ReserveKind};
use tessera_proto::record::OpClass;
use tessera_proto::{PAGE_SIZE, RecordReader};
use tessera_render::live::{batch_for_record, batches_from_trace};
use tessera_render::scenes::scene;
use tessera_render::tracefile::TraceFile;

const PAGE: u64 = PAGE_SIZE;

fn scene_file(name: &str) -> (tempfile::TempDir, std::path::PathBuf, Vec<tessera_render::scenes::ExpectedFrame>) {
    let dir = tempfile::tempdir().unwrap();
    let (bytes, expected) = scene(name).unwrap();
    let path = dir.path().join(format!("{name}.tess"));
    std::fs::write(&path, bytes).unwrap();
    (dir, path, expected)
}

fn timeline_words(file: &mut TraceFile) -> Vec<Vec<u64>> {
    file.timeline.clone().into_iter().map(|ti| tessera_proto::reader::payload_words(&file.read(ti).unwrap()).unwrap()).collect()
}

#[test]
fn batches_carry_the_same_records_as_the_file_path() {
    for name in ["triangle", "aliased", "compute"] {
        let (_dir, path, _) = scene_file(name);
        let mut file = TraceFile::open(&path).unwrap();
        // The file path: every timeline record that is not a memory record or a marker, and the recordings of each Execute.
        let mut want: BTreeMap<String, u64> = BTreeMap::new();
        let mut executes = 0u64;
        let mut recordings = 0u64;
        for words in timeline_words(&mut file) {
            for rec in RecordReader::new(&words) {
                let rec = rec.unwrap();
                if matches!(rec.opcode.class(), OpClass::Memory | OpClass::Marker) {
                    continue;
                }
                *want.entry(format!("{:?}", rec.opcode)).or_default() += 1;
                if let Some(AnyCall::Execute(e)) = AnyCall::decode(rec.opcode, rec.args) {
                    executes += 1;
                    for tag in e.recordings.iter() {
                        recordings += 1;
                        for r in RecordReader::new(&file.recording_words(tag).unwrap()) {
                            *want.entry(format!("{:?}", r.unwrap().opcode)).or_default() += 1;
                        }
                    }
                }
            }
        }
        // The batch path.
        let batches = batches_from_trace(&mut file).unwrap();
        let mut got: BTreeMap<String, u64> = BTreeMap::new();
        for b in &batches {
            b.validate().unwrap();
            for (k, v) in b.count_records() {
                *got.entry(k).or_default() += v;
            }
        }
        assert_eq!(got, want, "{name}: the records of the batches and of the file path");
        assert_eq!(batches.iter().map(|b| b.recordings.len() as u64).sum::<u64>(), recordings, "{name}");
        assert_eq!(got.get("Execute").copied().unwrap_or(0), executes, "{name}");
        assert!(executes > 0 && got.get("Present").copied().unwrap_or(0) > 0, "{name}: the scene executes and presents");
    }
}

/// Title memory as the title's process would show it: pages by id, and which page is at which 64 KiB slot.
#[derive(Default)]
struct Mem {
    pages: HashMap<u32, Vec<u8>>,
    slots: HashMap<u64, u32>,
    lo: u64,
    hi: u64,
}

impl Mem {
    fn show(&mut self, at: u64, id: u32) {
        if self.lo == 0 || at < self.lo {
            self.lo = at;
        }
        self.hi = self.hi.max(at + PAGE);
        if id == 0 {
            self.slots.remove(&at);
        } else {
            self.slots.insert(at, id);
        }
    }

    fn zero_pages(&mut self, first: u32, n: u32) {
        for id in first..first + n {
            self.pages.insert(id, vec![0; PAGE as usize]);
        }
    }

    fn apply(&mut self, call: &AnyCall<'_>, file: &mut TraceFile) {
        match call {
            AnyCall::Reserve(x) if x.kind == ReserveKind::Private as u32 => {
                let n = x.size.div_ceil(PAGE) as u32;
                self.zero_pages(x.first_page_id, n);
                for k in 0..n {
                    self.show(x.address + u64::from(k) * PAGE, x.first_page_id + k);
                }
            }
            AnyCall::Release(x) => {
                for k in 0..x.size.div_ceil(PAGE) {
                    self.show(x.address + k * PAGE, 0);
                }
            }
            AnyCall::AllocPages(x) => self.zero_pages(x.first_page, x.count),
            AnyCall::FreePages(x) => {
                for id in x.first_page..x.first_page + x.count {
                    self.pages.remove(&id);
                }
            }
            AnyCall::MapPages(x) => {
                for (k, id) in x.pages.iter().enumerate() {
                    self.show(x.address + k as u64 * PAGE, id);
                }
            }
            AnyCall::MapScatter(x) => {
                for e in x.entries.iter() {
                    self.show(e.address, e.page);
                }
            }
            AnyCall::UnmapPages(x) => {
                for k in 0..u64::from(x.count) {
                    self.show(x.address + k * PAGE, 0);
                }
            }
            AnyCall::MapAlias(x) => {
                for k in 0..x.len.div_ceil(PAGE) {
                    let id = if x.from == 0 { 0 } else { self.slots.get(&(x.from + k * PAGE)).copied().unwrap_or(0) };
                    self.show(x.to + k * PAGE, id);
                }
            }
            AnyCall::MemSync(x) => {
                for i in file.pages.get(&x.epoch).cloned().unwrap_or_default() {
                    let p = file.read(i).unwrap();
                    for e in PageEntries::new(&p) {
                        let e = e.unwrap();
                        let Some(page) = self.pages.get_mut(&e.header.page) else { continue };
                        let mut data = e.data;
                        for piece in 0..16usize {
                            if e.header.mask >> piece & 1 == 0 {
                                continue;
                            }
                            let dst = &mut page[piece * PIECE_BYTES..(piece + 1) * PIECE_BYTES];
                            if e.header.flags & PageEntryHeader::ZERO != 0 {
                                dst.fill(0);
                            } else {
                                let (now, rest) = data.split_at(PIECE_BYTES);
                                dst.copy_from_slice(now);
                                data = rest;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

struct SharedMem(Arc<Mutex<Mem>>);

impl tessera_render::world::TitleSource for SharedMem {
    fn read(&self, addr: u64, out: &mut [u8]) -> usize {
        let m = self.0.lock().unwrap();
        let mut done = 0;
        while done < out.len() {
            let at = addr + done as u64;
            let Some(id) = m.slots.get(&(at & !(PAGE - 1))) else { break };
            let Some(page) = m.pages.get(id) else { break };
            let off = (at % PAGE) as usize;
            let n = (page.len() - off).min(out.len() - done);
            out[done..done + n].copy_from_slice(&page[off..off + n]);
            done += n;
        }
        done
    }
}

fn memory_records(file: &mut TraceFile) -> Vec<Vec<u64>> {
    timeline_words(file)
}

#[test]
#[ignore = "makes a Vulkan device: the coordinator runs it on the card (cargo test -p tessera-render --features dxil-spirv --test live -- --ignored)"]
#[cfg(feature = "dxil-spirv")]
fn live_path_draws_the_triangle_scene() {
    use std::time::Duration;
    use tessera_render::live::{Live, LiveConfig, OnLost};
    use tessera_proto::native::live_state;

    let (dir, path, expected) = scene_file("triangle");
    let mut file = TraceFile::open(&path).unwrap();
    // Pass 1: the range the title's memory spans.
    let mut probe = Mem::default();
    for words in memory_records(&mut file) {
        for rec in RecordReader::new(&words) {
            let rec = rec.unwrap();
            if rec.opcode.class() == OpClass::Memory {
                probe.apply(&AnyCall::decode(rec.opcode, rec.args).unwrap(), &mut file);
            }
        }
    }
    assert!(probe.lo != 0, "the scene maps memory");
    let (base, span) = (probe.lo & !(PAGE - 1), (probe.hi - (probe.lo & !(PAGE - 1))).next_multiple_of(PAGE));

    let mem = Arc::new(Mutex::new(Mem::default()));
    let mut cfg = LiveConfig::new(base, span);
    cfg.source = Some(Box::new(SharedMem(mem.clone())));
    // The scene's shader containers are in the file's shaders chunk; the shim would send them inline with the pipelines.
    cfg.shaders = Some(file.shaders.clone());
    cfg.data_dir = Some(dir.path().join("data"));
    cfg.pool_bytes = 256 << 20;
    cfg.view_heap_slots = 1024;
    cfg.present_every = 1;
    cfg.block_pipelines = true;
    cfg.on_lost = OnLost::Stop;
    // TESSERA_TEST_WINDOW=1 also opens the window (needs the `window` feature and a Wayland session) and keeps it up for a few
    // seconds after the last picture, so that the triangle can be looked at.
    let window = std::env::var("TESSERA_TEST_WINDOW").is_ok_and(|v| v == "1");
    cfg.window = window;
    let live = match Live::start(cfg) {
        Ok(l) => l,
        Err(e) if e.to_string().contains("Vulkan") || e.to_string().contains("device") => {
            eprintln!("SKIP live_path_draws_the_triangle_scene: {e}");
            return;
        }
        Err(e) => panic!("{e}"),
    };

    let mut defs = Vec::new();
    let mut last = 0;
    let mut pictures = Vec::new();
    for words in memory_records(&mut file) {
        for rec in RecordReader::new(&words) {
            let rec = rec.unwrap();
            if rec.opcode.class() == OpClass::Memory {
                mem.lock().unwrap().apply(&AnyCall::decode(rec.opcode, rec.args).unwrap(), &mut file);
            } else if let Some(b) = batch_for_record(&mut file, &mut defs, &rec).unwrap() {
                let is_present = rec.opcode == tessera_proto::Opcode::Present;
                last = live.submit(b).expect("the renderer runs");
                if is_present {
                    let p = live.wait(last - 1, Duration::from_secs(60));
                    assert_eq!(p.state, live_state::RUNNING);
                    assert!(p.completed >= last, "the present batch finished");
                    let pic = live.latest_presented().expect("a picture was kept");
                    pictures.push(pic);
                }
            }
        }
    }
    let p = live.wait(last - 1, Duration::from_secs(60));
    assert_eq!((p.dropped, p.refused, p.unready), (0, 0, 0), "nothing dropped: {p:?}");
    assert!(p.issued > 0 && p.executes_failed == 0, "{p:?}");
    assert_eq!(pictures.len(), expected.len(), "one picture per present");
    for (i, (got, want)) in pictures.iter().zip(&expected).enumerate() {
        assert_eq!((got.image.width, got.image.height), (want.width, want.height));
        let wrong = got.image.pixels.chunks(4).zip(want.rgba.chunks(4)).filter(|(a, b)| a != b).count();
        assert_eq!(wrong, 0, "frame {}: {wrong} pixels differ", i + 1);
    }
    if window {
        eprintln!("live test: the window shows the last picture for 8 s");
        std::thread::sleep(Duration::from_secs(8));
    }
    live.shutdown();
}
