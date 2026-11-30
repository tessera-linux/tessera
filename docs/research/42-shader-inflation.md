# 42. Shader instruction counts for six compute pipelines

**Measured.** Every stage has more static instructions than the console program in this sample.
DXIL has 1.39–3.03× as many, SPIR-V has 2.77–4.60× as many, and the saved RADV executables
have 1.17–2.93× as many. `c760` has the largest ratio at all three stages.

**Measured.** The CPU probe resolved one compute shader reference per pipeline in the supplied trace.
The saved `r32-pipestats.txt` has one `exec=0 stage=compute` row per pipeline. The probe prints the
exact trace shader reference alongside the container size. The table keeps only counts and pipeline IDs.

| Pipeline | Container bytes | GFX10 instructions | Console VGPRs | Console SGPRs | Console wave | DXIL instructions | SPIR-V total / body | RADV Instructions | RADV VGPRs | RADV SGPRs | RADV subgroup | RADV / GFX10 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `c73a` | 7,144 | 1,186 | 51 | 97 | 32 | 2,922 | 3,863 / 3,038 | 1,970 | 64 | 108 | 64 | 1.66× |
| `c760` | 14,712 | 3,934 | 71 | 49 | 32 | 11,909 | 18,086 / 15,313 | 11,521 | 96 | 108 | 32 | 2.93× |
| `c761` | 9,108 | 1,619 | 51 | 107 | 32 | 3,210 | 4,479 / 3,500 | 2,274 | 56 | 108 | 64 | 1.40× |
| `c758` | 2,468 | 119 | 15 | 16 | 32 | 165 | 412 / 197 | 139 | 32 | 108 | 32 | 1.17× |
| `c766` | 25,064 | 6,342 | 80 | 100 | 32 | 14,876 | 19,650 / 16,559 | 10,402 | 80 | 108 | 32 | 1.64× |
| `c9d1` | 15,800 | 3,258 | 141 | 98 | 32 | 7,689 | 10,142 / 8,399 | 4,841 | 160 | 108 | 32 | 1.49× |

## Counting rules

- **Code.** `lists.rs` uses `ObjectId::index()` for the breakdown. The probe matches that index on
  timeline `CreatePipeline` records, selects the `CS` shader reference, and looks it up in
  `TraceFile::shaders`.
- **Code.** `victory_shader::gfx10::decode` counts distinct instruction starts reachable from offset
  zero, using the decoder's control-flow rules. The console VGPR and wave fields come from `NativeProgram`.
  The probe reads the SGPR field (bits 20–27) from the same FSSM register word as the VGPR field.
- **Code.** `tessera_shaders::translate` emits DXIL. `llvm-bcanalyzer` reads its bitcode over stdin and
  sums the `FUNCTION_BLOCK` histogram's `INST_*` records, including terminators.
- **Code.** `DxilSpirv::convert` emits SPIR-V. The probe counts encoded instructions by word count after
  the five-word header. The body count includes the instructions inside blocks, omitting labels and
  function wrappers. The module total also includes declarations, constants, and decorations.
- **Code.** `pipestats.rs` prints Vulkan executable statistics. The RADV columns use the log's literal
  `Instructions`, `VGPRs`, `SGPRs`, and `subgroup` fields.

## Commands

**Measured.** Repeated CPU passes produced the same counts. All six table rows were checked against
the probe and saved log. The probe used LLVM 23.1.3 and the linked dxil-spirv build below.

```sh
work="<work>"
trace="$work/tessera-traces/20261128-172833/trace-1795876185.tess"
export TESSERA_DRY=1 CARGO_TARGET_DIR="$PWD/target-codex"
export DXIL_SPIRV_DIR="$work/tools/dxil-spirv-new/build"

cargo run --offline --locked -p tessera-replay --features dxil-spirv \
  --example shader-inflation -- "$trace" c73a c760 c761 c758 c766 c9d1

awk '/^tessera-pipestats: pipe=(c73a|c760|c761|c758|c766|c9d1) / {
  for (i = 1; i <= NF; i++)
    if ($i ~ /^(pipe|exec|stage|subgroup|Instructions|VGPRs|SGPRs)=/)
      printf "%s ", $i
  print ""
}' "$work/tessera-data/r32-pipestats.txt"

cargo test --offline --locked -p tessera-replay --features dxil-spirv --all-targets
cargo clippy --offline --locked -p tessera-replay --features dxil-spirv \
  --all-targets --no-deps -- -D warnings
sh tools/policy-check.sh
```

## When the ratios mislead

- **Code.** These are static counts across different instruction sets. A DXIL intrinsic or SPIR-V
  instruction can lower to several machine operations or fold away. Loops, taken branches, active
  lanes, and memory latency determine how much work runs per dispatch.
- **Measured.** `c758` has 412 SPIR-V instructions but only 197 inside blocks. Its total includes a
  large share of declarations and other module instructions.
- **Code.** The measured SPIR-V is the converter output. `pipelines.rs` can rewrite heap indices
  after conversion and before Vulkan compilation. The log records an earlier driver compile, with
  its own compiler, shader settings, and cache inputs. The table joins by trace pipeline ID.
- **Measured.** The console uses wave32 for all six. RADV records subgroup 64 for `c73a` and `c761`.
  The log reports 108 `SGPRs` in every case despite `Pre-Sched_SGPRs` ranging from 14 to 221.
  `c766` and `c9d1` report 112 and 114 spilled SGPRs. Use the register fields in their respective
  compiler contexts when comparing allocation or pressure.
- **Guess.** Extra instructions in `c760` could contribute to its cost. The static ratio alone gives
  no estimate of dispatch time or of the share due to translation versus driver lowering.
