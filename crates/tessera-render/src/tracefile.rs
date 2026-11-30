//! A trace file opened for replay: a directory of chunks and lazy reads of their payloads.
//!
//! Page data of a snapshot can be gigabytes, so the replay keeps only the directory (offset and header
//! of every chunk) in memory and reads a Pages or Records payload when the timeline asks for it. Every
//! payload read is checked against its checksum.

use crate::RenderError;
use crate::pipelines::ShaderStore;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use tessera_proto::chunk::{CHUNK_HEADER_BYTES, ChunkHeader, ChunkKind, ShaderEntries};
use tessera_proto::crc::crc32c;
use tessera_proto::trace::{TRACE_HEADER_BYTES, TraceHeader};

/// One chunk of the directory.
#[derive(Clone, Copy, Debug)]
pub struct DirEntry {
    /// File offset of the chunk header.
    pub offset: u64,
    /// The header.
    pub header: ChunkHeader,
}

/// An open trace.
pub struct TraceFile {
    file: File,
    /// The file header.
    pub header: TraceHeader,
    /// Every chunk in file order.
    pub dir: Vec<DirEntry>,
    /// Indices of the timeline chunks (Records, tag 0).
    pub timeline: Vec<usize>,
    /// Indices of the Records chunks of each recording, by tag.
    pub recordings: HashMap<u32, Vec<usize>>,
    /// Indices of the Pages chunks of each epoch.
    pub pages: HashMap<u32, Vec<usize>>,
    /// The shader containers by hash.
    pub shaders: Arc<ShaderStore>,
    /// The stage the recorder stored each container under (a pipeline stage number), by hash.
    pub shader_stages: HashMap<[u8; 32], u32>,
    /// True when the file ends inside a chunk or has no index chunk.
    pub damaged: Option<String>,
}

fn err(path: &Path, e: impl std::fmt::Display) -> RenderError {
    RenderError::Trace(format!("{}: {e}", path.display()))
}

impl TraceFile {
    /// Opens `path` and reads the directory and the shader containers.
    pub fn open(path: &Path) -> Result<TraceFile, RenderError> {
        let mut file = File::open(path).map_err(|e| err(path, e))?;
        let mut hb = vec![0u8; TRACE_HEADER_BYTES];
        file.read_exact(&mut hb).map_err(|e| err(path, e))?;
        let header = TraceHeader::decode(&hb).map_err(|e| err(path, e))?;
        let len = file.metadata().map_err(|e| err(path, e))?.len();
        let mut pos = u64::from(header.header_bytes);
        let mut dir = Vec::new();
        let mut damaged = None;
        let mut hbuf = [0u8; CHUNK_HEADER_BYTES];
        while pos < len {
            file.seek(SeekFrom::Start(pos)).map_err(|e| err(path, e))?;
            if let Err(e) = file.read_exact(&mut hbuf) {
                damaged = Some(format!("chunk header at byte {pos}: {e}"));
                break;
            }
            let h = match ChunkHeader::decode(&hbuf) {
                Ok(h) => h,
                Err(e) => {
                    damaged = Some(format!("chunk header at byte {pos}: {e}"));
                    break;
                }
            };
            let end = pos + h.total_bytes();
            if end > len {
                damaged = Some(format!("the chunk at byte {pos} runs past the end of the file"));
                break;
            }
            dir.push(DirEntry { offset: pos, header: h });
            pos = end;
        }
        let mut t = TraceFile { file, header, dir, timeline: Vec::new(), recordings: HashMap::new(), pages: HashMap::new(), shaders: Arc::new(HashMap::new()), shader_stages: HashMap::new(), damaged };
        let mut shaders = ShaderStore::new();
        for i in 0..t.dir.len() {
            let h = t.dir[i].header;
            match ChunkKind::from_u16(h.kind) {
                Some(ChunkKind::Records) if h.tag == 0 => t.timeline.push(i),
                Some(ChunkKind::Records) => t.recordings.entry(h.tag).or_default().push(i),
                Some(ChunkKind::Pages) => t.pages.entry(h.tag).or_default().push(i),
                Some(ChunkKind::Shaders) => {
                    let payload = t.read(i)?;
                    for e in ShaderEntries::new(&payload) {
                        let e = e.map_err(|e| RenderError::Trace(format!("shaders chunk: {e}")))?;
                        shaders.insert(e.header.hash, Arc::new(e.bytes.to_vec()));
                        t.shader_stages.insert(e.header.hash, e.header.stage);
                    }
                }
                _ => {}
            }
        }
        t.shaders = Arc::new(shaders);
        Ok(t)
    }

    /// The payload of chunk `i`, checked against its checksum.
    pub fn read(&mut self, i: usize) -> Result<Vec<u8>, RenderError> {
        let e = self.dir[i];
        self.file.seek(SeekFrom::Start(e.offset + CHUNK_HEADER_BYTES as u64)).map_err(|x| RenderError::Trace(x.to_string()))?;
        let mut buf = vec![0u8; e.header.stored_len as usize];
        self.file.read_exact(&mut buf).map_err(|x| RenderError::Trace(format!("chunk at byte {}: {x}", e.offset)))?;
        let got = crc32c(&buf);
        if got != e.header.payload_crc {
            return Err(RenderError::Trace(format!("chunk at byte {}: payload checksum {got:#010x}, header says {:#010x}", e.offset, e.header.payload_crc)));
        }
        Ok(buf)
    }

    /// The payload of chunk `i` without the checksum check (a planning pass over data that a later pass checks).
    pub fn read_unchecked(&mut self, i: usize) -> Result<Vec<u8>, RenderError> {
        let e = self.dir[i];
        self.file.seek(SeekFrom::Start(e.offset + CHUNK_HEADER_BYTES as u64)).map_err(|x| RenderError::Trace(x.to_string()))?;
        let mut buf = vec![0u8; e.header.stored_len as usize];
        self.file.read_exact(&mut buf).map_err(|x| RenderError::Trace(format!("chunk at byte {}: {x}", e.offset)))?;
        Ok(buf)
    }

    /// The words of the records of recording `tag`, all its chunks in order.
    pub fn recording_words(&mut self, tag: u32) -> Result<Vec<u64>, RenderError> {
        let idx = self.recordings.get(&tag).cloned().ok_or_else(|| RenderError::Trace(format!("the timeline executes recording {tag} and the trace holds no records of it")))?;
        let mut words = Vec::new();
        for i in idx {
            let p = self.read(i)?;
            words.extend(tessera_proto::reader::payload_words(&p).ok_or_else(|| RenderError::Trace(format!("records chunk {i} is not a whole number of words")))?);
        }
        Ok(words)
    }
}
