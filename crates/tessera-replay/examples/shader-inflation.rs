//! CPU-only instruction counts for selected compute pipelines. Game data stays in memory.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use tessera_proto::any::AnyCall;
use tessera_proto::create::subobject;
use tessera_proto::object::{ObjectId, ObjectKind};
use tessera_proto::record::RecordReader;
use tessera_render::tracefile::TraceFile;
use tessera_shaders::spirv::DxilToSpirv;
use victory_shader::dxbc::{Container, FourCC};
use victory_shader::dxil::DxilProgram;
use victory_shader::native::HwStage;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn compute_refs(trace: &mut TraceFile, ids: &BTreeSet<u32>) -> Result<BTreeMap<u32, [u8; 32]>> {
    let mut refs = BTreeMap::new();
    for chunk in trace.timeline.clone() {
        let payload = trace.read(chunk)?;
        let words =
            tessera_proto::reader::payload_words(&payload).ok_or("unaligned timeline chunk")?;
        for record in RecordReader::new(&words) {
            let rec = record.map_err(|e| format!("invalid timeline record in chunk {chunk}: {e:?}"))?;
            let object = rec.object();
            let id = object.index();
            if object.kind() != Some(ObjectKind::Pipeline) || !ids.contains(&id) {
                continue;
            }
            if let Some(AnyCall::CreatePipeline(pipe)) = AnyCall::decode(rec.opcode, rec.args) {
                let mut shaders = pipe.shaders.iter().filter(|s| s.stage == subobject::CS);
                let shader = shaders
                    .next()
                    .ok_or_else(|| format!("pipeline {id:x} has no compute shader"))?;
                if shaders.next().is_some() || refs.insert(id, shader.hash).is_some() {
                    return Err(format!(
                        "pipeline {id:x} has multiple compute shader references or definitions"
                    )
                    .into());
                }
            }
        }
    }
    if let Some(id) = ids.iter().find(|id| !refs.contains_key(id)) {
        return Err(format!("pipeline {id:x} has no definition in the timeline").into());
    }
    Ok(refs)
}

fn read_le<const N: usize>(bytes: &[u8], offset: usize) -> Result<[u8; N]> {
    Ok(bytes
        .get(offset..)
        .and_then(|tail| tail.first_chunk())
        .copied()
        .ok_or("truncated native metadata")?)
}

fn fssm_compute_sgprs(blob: &[u8]) -> Result<Option<u8>> {
    // The vendor parser has validated the blob. Its public NativeProgram omits this field.
    // See the FSSM layout at the top of vendor/victory-shader/src/native.rs.
    let payload = blob.get(0x10..).ok_or("missing FSSM payload")?;
    let record = u64::from_le_bytes(read_le(payload, 0x60)?);
    if record == 0xDEAD_BEEF_DEAD_BEEF {
        return Ok(None);
    }
    let record = payload
        .get(usize::try_from(record)?..)
        .ok_or("missing FSSM compute record")?;
    let registers = u32::from_le_bytes(read_le(record, 0x50)?);
    Ok(Some((registers >> 20 & 0xff) as u8))
}

fn compute_sgprs(part: &[u8]) -> Result<Option<u8>> {
    if part.starts_with(b"FSPX") {
        return Ok(None);
    }
    let count = u32::from_le_bytes(read_le(part, 0x1c)?) as usize;
    for i in 0..count {
        let at = 0x24 + 12 * i;
        let kind = u32::from_le_bytes(read_le(part, at)?);
        if !matches!(kind, 0x0c | 0x0d) {
            continue;
        }
        let offset = u32::from_le_bytes(read_le(part, at + 4)?) as usize;
        let size = u32::from_le_bytes(read_le(part, at + 8)?) as usize;
        let blob = part
            .get(offset..)
            .and_then(|tail| tail.get(..size))
            .ok_or("missing XDAT blob")?;
        let sgprs = if kind == 0x0c {
            fssm_compute_sgprs(blob)?
        } else {
            let packed = usize::try_from(u64::from_le_bytes(read_le(blob, 8)?))?;
            let unpacked = usize::try_from(u64::from_le_bytes(read_le(blob, 16)?))?;
            let stream = blob
                .get(0x18..)
                .and_then(|tail| tail.get(..packed))
                .ok_or("missing XBCH stream")?;
            let mut buf = vec![0; unpacked];
            let (fssm, status) =
                zlib_rs::decompress_slice(&mut buf, stream, zlib_rs::InflateConfig::default());
            if status != zlib_rs::ReturnCode::Ok || fssm.len() != unpacked {
                return Err("could not decompress XBCH metadata".into());
            }
            fssm_compute_sgprs(fssm)?
        };
        if sgprs.is_some() {
            return Ok(sgprs);
        }
    }
    Err("missing SGPR metadata for FSSM compute program".into())
}

fn count_dxil_records(summary: &str) -> Result<usize> {
    let function = summary
        .split_once("(FUNCTION_BLOCK):")
        .ok_or("LLVM bitcode has no function block")?
        .1;
    let function = function.split("\n  Block ID #").next().unwrap_or(function);
    let count = function
        .lines()
        .try_fold(0, |total, line| -> Result<usize> {
            let mut fields = line.split_whitespace();
            let first = fields.next();
            if fields.last().is_some_and(|name| name.starts_with("INST_")) {
                Ok(total + first.ok_or("missing record count")?.parse::<usize>()?)
            } else {
                Ok(total)
            }
        })?;
    if count == 0 {
        return Err("LLVM bitcode has no instruction records".into());
    }
    Ok(count)
}

fn dxil_instructions(bytes: &[u8]) -> Result<usize> {
    let container = Container::parse(bytes)?;
    let part = container
        .part(FourCC::DXIL)
        .ok_or("missing translated DXIL part")?;
    let program = DxilProgram::parse(part.data)?;
    // The analyzer's default output is a bitcode record histogram. It receives the module over stdin.
    let mut analyzer = Command::new("llvm-bcanalyzer")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let written = analyzer
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(program.bitcode);
    let output = analyzer.wait_with_output()?;
    if !output.status.success() {
        return Err(format!("llvm-bcanalyzer failed ({})", output.status).into());
    }
    written?;
    count_dxil_records(std::str::from_utf8(&output.stdout)?)
}

fn spirv_instructions(words: &[u32]) -> Result<(usize, usize)> {
    const MAGIC: u32 = 0x0723_0203;
    const OP_FUNCTION: u16 = 54;
    const OP_FUNCTION_END: u16 = 56;
    const OP_LABEL: u16 = 248;
    if words.len() < 5 || words[0] != MAGIC {
        return Err("invalid SPIR-V header".into());
    }
    let mut remaining = &words[5..];
    let (mut total, mut body, mut in_block) = (0, 0, false);
    while let Some(&header) = remaining.first() {
        let size = (header >> 16) as usize;
        if size == 0 || size > remaining.len() {
            return Err("invalid SPIR-V instruction size".into());
        }
        total += 1;
        match header as u16 {
            OP_FUNCTION | OP_FUNCTION_END => in_block = false,
            OP_LABEL => in_block = true,
            _ if in_block => body += 1,
            _ => {}
        }
        remaining = &remaining[size..];
    }
    Ok((total, body))
}

fn pipeline_index(arg: &str) -> Result<u32> {
    let id = u32::from_str_radix(arg.trim_start_matches("0x"), 16)?;
    if id > ObjectId::MAX_INDEX {
        return Err("pipeline index exceeds 24 bits".into());
    }
    Ok(id)
}

fn main() -> Result<()> {
    if std::env::var("TESSERA_DRY").as_deref() != Ok("1") {
        return Err("set TESSERA_DRY=1 to run shader-inflation".into());
    }
    let mut args = std::env::args().skip(1);
    let trace = args
        .next()
        .ok_or("usage: shader-inflation <trace> <hex pipeline IDs...>")?;
    let ids = args
        .map(|arg| pipeline_index(&arg))
        .collect::<Result<BTreeSet<_>>>()?;
    if ids.is_empty() {
        return Err("specify at least one hex pipeline ID".into());
    }
    let mut trace = TraceFile::open(Path::new(&trace))?;
    let refs = compute_refs(&mut trace, &ids)?;
    println!(
        "pipe\tshader_ref\tcontainer_bytes\tgfx10\tvgprs\tsgprs\twave\tdxil\tspirv\tspirv_body"
    );
    for (id, hash) in refs {
        let bytes = trace
            .shaders
            .get(&hash)
            .ok_or_else(|| format!("trace is missing pipeline {id:x}'s shader container"))?;
        let container = Container::parse(bytes)?;
        let native = container
            .part(FourCC::DXIL)
            .or_else(|| container.part(FourCC::ACCC))
            .ok_or("missing native shader part")?;
        let mut programs = victory_shader::native_programs(native.data)?.into_iter();
        let cs = programs
            .next()
            .filter(|p| p.stage == HwStage::Cs)
            .ok_or("container does not start with a native compute program")?;
        if programs.next().is_some() {
            return Err("container has multiple native programs".into());
        }
        let gfx10 = victory_shader::gfx10::decode(&cs.code)?.len();
        let sgprs = compute_sgprs(native.data)?.map_or_else(|| "-".into(), |n| n.to_string());
        let dxil = tessera_shaders::translate(bytes)?;
        let dxil_count = dxil_instructions(dxil.bytes())?;
        let spirv = tessera_shaders::DxilSpirv.convert(&dxil)?;
        let (total, body) = spirv_instructions(&spirv.words)?;
        let shader_ref = hash.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let wave = if cs.wave64 { 64 } else { 32 };
        println!(
            "{id:x}\t{shader_ref}\t{}\t{gfx10}\t{}\t{sgprs}\t{wave}\t{dxil_count}\t{total}\t{body}",
            bytes.len(),
            cs.vgprs
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_sgpr_count_from_compute_register_word() {
        let mut fssm = vec![0; 0x10 + 0x68 + 0x54];
        fssm[0x70..0x78].copy_from_slice(&0x68u64.to_le_bytes());
        fssm[0xc8..0xcc].copy_from_slice(&(0xa000_0000u32 | (93 << 20) | 148).to_le_bytes());
        assert_eq!(fssm_compute_sgprs(&fssm).unwrap(), Some(93));
        assert!(fssm_compute_sgprs(&fssm[..0xc8]).is_err());
    }

    #[test]
    fn dxil_counts_include_terminators_and_exclude_non_instruction_records() {
        let summary = "  Block ID #12 (FUNCTION_BLOCK):\n  1 24 DECLAREBLOCKS\n  2 30 INST_CALL\n  1 19 INST_RET\n  Block ID #15 (METADATA_BLOCK):\n  7 10 INST_TEST";
        assert_eq!(count_dxil_records(summary).unwrap(), 3);
        assert!(count_dxil_records("no function").is_err());
    }

    #[test]
    fn spirv_counts_instructions_independent_of_word_count() {
        let words = [
            0x0723_0203,
            0x0001_0000,
            0,
            5,
            0,
            0x0002_0011,
            1,
            0x0005_0036,
            1,
            2,
            0,
            3,
            0x0002_00f8,
            4,
            0x0001_00fd,
            0x0001_0038,
        ];
        assert_eq!(spirv_instructions(&words).unwrap(), (5, 1));
        assert!(spirv_instructions(&words[..6]).is_err());
    }

    #[test]
    fn accepts_breakdown_indices_and_refuses_full_object_ids() {
        assert_eq!(pipeline_index("c73a").unwrap(), 0xc73a);
        assert!(pipeline_index("0800c73a").is_err());
    }
}
