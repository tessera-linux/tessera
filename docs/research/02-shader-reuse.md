# 02. Reusing VIctory's shader translator, and DXIL to SPIR-V

Scope: read-only study of an earlier private VIctory tree (called `OLD/` below) and `<work>` (called `VW/`). Nothing in either tree was modified. The only things written are this file and scratch output in `<scratch>/` (a cargo target dir, exit-code lists). No game data or shader bytes were copied or printed. The game and Wine were not run.

Labels: **measured** = I read the cited file:line or ran the cited command and saw the output. **sourced** = from a named file or URL not re-run. **guess** = my inference, not measured.

## Short answer

1. `victory-shader` is a self-contained crate. It has no dependency on other VIctory crates, builds and passes 209 unit tests on `x86_64-unknown-linux-gnu`. It is usable as a library from tessera today. (measured, section 1)
2. Its DXIL output assumes SM 6.6 dynamic heap indexing plus a fixed set of reserved register spaces and slots, not a per-shader descriptor layout. Everything the caller must provide is listed in `HostShader` plus a handful of "magic" slots for title memory by address. (measured, section 2)
3. Covered stages: vertex, pixel, compute, mesh, plus a generated geometry shader for rectangle lists. No hull, domain, amplification or standalone geometry translation. (measured, section 3)
4. The local `dxil-spirv` (MIT, v2.79.0, commit `e2bb772`) converted 1665 of 1667 DXIL files this project had emitted, with and without `--bindless` and with `--validate`. The 2 failures are a known, upstream-fixed crash (commit `694cc67`, one commit newer than the local checkout). A C API with binding remap callbacks exists; no Rust binding is on this machine. (measured, section 4)
5. Recommendation: first milestone = translator crate + DXIL + dxil-spirv through its C API. Long term = decide after the first milestone, with a SPIR-V backend behind the existing IR as the likely end state. (guess, section 5)
6. VIctory is GPL-3.0-or-later; dxil-spirv is MIT with Apache-2.0 and Khronos-licensed submodules. A local GPL project can vendor both. (measured license texts, section 6)

## 1. Public API, dependencies, Linux build

### API (measured)

- Crate: `OLD/crates/victory-shader`. `Cargo.toml:10-12` lists the only unconditional dependencies, `thiserror` and `zlib-rs`. `victory-core` and `victory-formats` are not dependencies of it. (`victory-formats/Cargo.toml` has no dependencies at all; `victory-core` has anyhow/serde/toml/tracing and is not pulled in.) No other `victory-*` crate appears in `victory-shader/Cargo.toml`.
- Windows-only parts are gated: `windows-sys` at `Cargo.toml:30` under `[target.'cfg(windows)']`; optional `windows` behind feature `host` (`Cargo.toml:17`, and `emit/mod.rs:91-92` gates `pub mod host` with `cfg(all(windows, any(test, feature = "host")))`); `emit/mod.rs:101-102` gates `pub mod validator` with `cfg(windows)`. `validator` wraps the PC `dxil.dll` and is not needed for translation. The `host` module and about 20 test modules (`emit/mod.rs:85-112`) are Windows-only (they diff results against a real D3D12 device).
- `src/lib.rs:11-22` modules: `bvh dxbc dxil emit gfx10 io ir native resource spill structure`. `lib.rs:36` re-exports `Container, FourCC, Part, DxilProgram, ShaderKind, XboxExtras, HwStage, NativeProgram, ResourceType, RootParam, RootType, UsedResource, native_programs`.
- Main entry point: `emit::translate(container: &[u8]) -> Result<HostShader, ShaderError>` (`emit/mod.rs:401`). Input is the console shader container bytes exactly as the title passes them at pipeline creation (a DXBC container whose `DXIL` or `ACCC` part carries Xbox extras and GFX10 machine code; `lib.rs:1-7`, `emit/mod.rs:413-418`). It runs: `Container::parse` -> `native_programs` -> `spill::build` (IR) -> `structure::structure` -> `resource::track` -> `io::raise` -> `emit` (`emit/mod.rs:413-438`).
- Step-by-step entry: `emit::emit(c, native, p, st, io, res)` (`emit/mod.rs:464`) and `emit_with_retries` (`emit/mod.rs:444`). `victory_shader::native_programs(part)` returns the `NativeProgram` list (stage, wave64, VGPR count, root layout `Vec<RootParam>`, `Vec<UsedResource>`, per-stage I/O, machine code; `native.rs:168-181`).
- Output type `HostShader` (`emit/mod.rs:335-357`): `stage`, `dxil: Vec<u8>` (a DXIL container), `user_data: Vec<UserData>`, `samplers: Vec<[u32;4]>`, `static_samplers: Vec<StaticSampler>`, `root_cbvs/root_srvs/root_uavs: Vec<u8>`, `root_indexed_views`. `HostShader::user_data_dwords()` (`emit/mod.rs:362`) gives the root-constant size to provide.
- Options: there is no options struct. Behaviour is set by process-global setters and `VICTORY_*` environment switches: `set_host_max_wave`, `set_host_rdna`, `set_thread_max_wave`, `set_raw_views`, `set_view_heap_limit`, `loop_limit()`, `group_sync()`, `shader_opt()`, `host_settings()` (`emit/mod.rs:119-141,221,240,283`). `translation_fingerprint()` (`emit/mod.rs:283`) exists so a cache can key on them. (measured: those names are re-exported/defined there.) The host wave size matters: a compute shader that uses cross-lane operations declares the console's wave size (`emit/mod.rs:3-5`), and wave64 retries depend on `lower::host_max_wave()` (`emit/mod.rs:488`).
- Error cases: `ShaderError` (`lib.rs:38-48`): `NotDxbc`, `Malformed(&'static str)`, `Isa{offset,reason}`, `Unsupported{offset,what}`. `translate` retries two `Unsupported` kinds with relaxed lowerings (`emit/mod.rs:402-411`). A stage mismatch produces `Unsupported` "a container without a vertex, pixel, compute or mesh program" (`emit/mod.rs:427-430`).
- Caller code in VIctory: `victory-gpu/src/shader_cache.rs:164` calls `emit::translate`; `victory-gpu/src/pipeline.rs:208-244` wraps it, adds the compute thread-group size and `UsedResource` list, and builds a `TablePlan`. The translator's global settings are part of VIctory's cache key (`shader_cache.rs:92-146`).
- Reflect on shape: it is a pure function of container bytes plus global settings. No GPU, no device, no title memory is needed at translation time. (measured from the call chain above; the one exception is `set_view_heap_limit`, a number the host reports, `emit/mod.rs:126`, `shader.rs:161`.)

### Linux build test (measured)

Run from `OLD/`, target dir in the scratchpad:

```
CARGO_TARGET_DIR="<scratch>/target-shader-check" cargo check -p victory-shader --target x86_64-unknown-linux-gnu
  -> Finished `dev` profile [unoptimized + debuginfo] target(s) in 11.11s   (exit 0)
CARGO_TARGET_DIR="<scratch>/target-shader-check" cargo test -p victory-shader --no-run --target x86_64-unknown-linux-gnu
  -> Finished `test` profile ... in 11.79s; Executable unittests src/lib.rs
```

Beyond what was asked I also ran the tests (same target dir): `test result: ok. 209 passed; 0 failed; 2 ignored`. The Windows-gated D3D12 comparison tests did not run, so they say nothing about output correctness against hardware. 7 dead-code warnings in the test build. `OLD/CLAUDE`-level note (`<clones>/CLAUDE.md`) says the whole workspace does not build natively on Linux; that concerns `victory-gpu`, not this crate.

One more point: `crates/victory-shader/build.rs` only hashes the crate's own `src` folder (`build.rs:1-40`); it is harmless on Linux. The cache-key constant `TRANSLATOR_VERSION` is `lib.rs:31`.

## 2. Binding model the emitted DXIL assumes

All from the module doc at `emit/mod.rs:1-81` and constants at `emit/shader.rs:8-105` (measured).

- Shader model 6.6, validator version 1.6 (`shader.rs:1-3`); mesh shaders `ms_6_6`.
- **User data** (the console's user SGPRs): one block at `b0, space 0` (`USER_DATA_SPACE = 0`, `shader.rs:9`), 32-bit root constants per stage. Dword `index` holds the value of a root parameter (`UserData{index, slot, root, dword}`, `emit/mod.rs:375-384`). For a descriptor table the dword is the byte offset of its first descriptor in its heap: descriptor index times 32 for CBV/SRV/UAV, times 16 for samplers (`emit/mod.rs:9-16`). Size = `HostShader::user_data_dwords()`.
- **Descriptors: dynamic indexing, not fixed tables.** Resources are read through `ResourceDescriptorHeap[]` and `SamplerDescriptorHeap[]` at the same index the console address gives, so the host heaps keep the title's order. The root signature needs `CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED` and `SAMPLER_HEAP_DIRECTLY_INDEXED` (`emit/mod.rs:17-21`). Required features are flagged in `shader.rs:107-122` (`RESOURCE_HEAP` 1<<30, `SAMPLER_HEAP` 1<<31, `WAVE_OPS`, `INT64`, `ATOMIC_HEAP64`, `ATOMIC_TYPED64`, `ROVS`, `BARYCENTRICS`, ...).
- **Buffer views in the heap** are used as raw, structured (with `UsedResource.stride`), or typed 4x f32 depending on how the shader reads them; the host's view at that heap index must be of that kind and begin at the console descriptor's base address (`emit/mod.rs:42-51`). A heap-index-picked view's stride comes from a root SRV table (below).
- **Immediate samplers**: static samplers `s<n>`, `space 0` (`SAMPLER_SPACE`), `n` the position in `HostShader::samplers`/`static_samplers` (`emit/mod.rs:22-27`). `static_samplers` is already decoded to D3D12 static-sampler fields (`emit/sampler.rs`, used at `pipeline/host.rs:578-594`).
- **Root CBV / SRV / UAV** (raw buffers): root descriptors `b<i>`/`t<i>`/`u<i>` in `space 1` (`ROOT_CBV_SPACE = 1`, `shader.rs:14`), `i` = title root-parameter index; lists in `root_cbvs/root_srvs/root_uavs`. VIctory optionally turns them into one-view tables for bounds (`pipeline/host.rs:532-563`).
- **Reserved slots in space 1** (VIctory-invented, `shader.rs:16-105`):
  - `t255` (`SLOT_STRIDES`): a raw buffer of 2^21 dwords per-heap-slot stride/flags, then (byte offset `VIEW_ADDRESSES`) two dwords per slot holding the title address of the view there. 24 MiB buffer total (`SLOT_STRIDES_BYTES = 2^21*4 + 2^21*8`).
  - `t254` (`SLOT_MEMORY`): a directory of 2^21 entries of 2 dwords, one per 64 KiB of title address space, giving a host copy number and offset. Copy `n` is a raw buffer at heap slot `base+n`, `base` supplied through user-data code `USER_MEMORY_BASE = 0x100`.
  - `u253` (`SLOT_FAULTS`): 4096 dwords where shaders write page numbers of by-address accesses that found no copy.
  - Host-computed user-data dwords tagged `RootType::Other(code)`: `0x100` memory base, `0x101` view address (lo/hi), `0x103` view bias (0-15), `0x104` root address (lo/hi), `0x106` dispatch-threads-X (`shader.rs:75-105`).
- **Vertex fetch**: vertex/mesh programs fetch vertices themselves with typed-format loads converted in shader; the host binds a root SRV `t<slot>` with the title's address and nothing else (`emit/mod.rs:32-41`). The vertex shader input layout is still the container's input signature (`ISG1`), so a classic input layout is used for what the signature declares (`emit/mod.rs:63-65`, `734-742`).
- **Signatures**: the container's `ISG1/OSG1` semantics, registers and masks are kept, "pixel outputs are plain 32-bit values" (`emit/mod.rs:63-65`). The caller builds input layout, render-target formats and stage linking from title state.
- **Caller must supply at draw time** (derived from the above and from VIctory's host code; the host-side details are in `OLD/crates/victory-gpu/src/pipeline/host.rs:458-596`):
  1. root constants covering `user_data_dwords()` per stage, filled per the `UserData` list from the title's root parameters (table values are heap byte offsets as above);
  2. root descriptors for each entry in `root_cbvs/srvs/uavs`;
  3. the two heaps with the title's descriptor order, each view of the kind named above;
  4. the static samplers;
  5. if present, the `t255`, `t254`, `u253` buffers and copies of title memory in heap slots `base+n`;
  6. on a compute shader, the thread-group size (the translator emits `[numthreads]` itself; VIctory takes the sizes from `NativeProgram.io` at `pipeline.rs:219-222`).

How much of #5 matters is a title-dependent question. It is "needed" by shaders that read raw 40-bit addresses (ray-tracing structure builder and programs that walk its structures, `shader.rs:47-52`); VIctory keeps this behind `VICTORY_BVH_BUILDER=1` (`pipeline.rs:265`). Not measured here: what fraction of shaders in the cache use `t254`/`t255`.

## 3. Stage coverage and known gaps

- `HwStage` has `Ls Hs Es Gs Vs Ps Ms Cs` (`native.rs:144-154`): no amplification stage exists. `translate_plain` accepts only `Vs | Ps | Cs | Ms` (`emit/mod.rs:421-426`). (measured) Hull/domain/geometry programs may parse (the container tables list Ls/Hs/Es/Gs slots, `native.rs:88-91`) but are not translated. Whether the title uses tessellation or geometry shaders on its console pipelines is not measured here.
- Mesh shaders: supported, triangles only, console group numbering in x only, the draw passes `DispatchMesh(x,1,1)` (`emit/mod.rs:66-75`). Shortcut at `lower.rs:5107`: no wave size for mesh in SM 6.6. `lower.rs:5181`: counts are the declared maxima and each lane culls. `lower.rs:5206`: outputs past the cap are dropped.
- Rectangle lists: not a Vulkan/D3D12 topology; VIctory generates a `gs_6_6` geometry shader (`emit::rect_list_gs`, `emit/mod.rs:76-81`, `rect.rs`). It needs a Vulkan geometry-shader path or an equivalent lowering in tessera.
- Wave handling: console wave64 programs on a 32-lane host trigger a series of re-emits (without early-outs, without skips, local waves, wide branches; `emit/mod.rs:476-584`), including approximations. On the actual Linux GPU (NOTES.md says the machine's card is an RX 6800 XT (Navi 21; the driver itself reports "RX 6800 (RADV NAVI21)", `vulkaninfo` 2026-11-28), and the 7900 XTX is the fork author's card; this review corrected an earlier line that called the user's card a 7900 XTX; subgroup sizes of RADV are not measured here) this logic will be active again.
- `// shortcut:` markers: 57 occurrences (`rtk proxy grep -rn shortcut src | wc -l` = 57 lines including the in-text mentions). Ones that matter for any backend, all in `emit/lower.rs` unless noted: loops cut at 2^20 iterations (405, 13205); first-lane read of lane-varying values taken as written (774); f32 denormal behaviour and the MODE register not modelled (5803, 6118); image kind guessed as 2D when unknown (7276); channel swizzle taken as identity (7466); cube taken as cube, not cube array (12202); anisotropic filtering absent for some sample forms (11972); `FMad` with the driver free to fuse (8849); reciprocal done as a divide (9052); custom border colours mapped (sampler.rs:79); LDS addresses assumed aligned and in bounds (5589); typed stores assumed to write all four channels (11576, 12610); resource tracing only proves accesses (resource.rs:1970). The DXIL-specific ones among these (the `FMad`, wave size and mesh-wave-size ones) become different shortcuts in a SPIR-V emitter, not disappear.
- Hard requirement worth knowing: the shader cache entries the project has built (`VW/<shader-cache>/shaders`, 81,064 files in 256 bucket directories, 3.0 GB, median 17,192 bytes, max 1,084,067 bytes; measured with `find`) hold `HostShader` encodings (`shader_cache.rs:19-27`, FORMAT 2) and are game-derived: they must stay outside the repo (`tessera/docs/policy.md`). Their contents were not read.

## 4. DXIL to SPIR-V

### What the tool is (measured unless marked)

- `VW/tools/dxil-spirv`: git checkout of `https://github.com/HansKristian-Work/dxil-spirv.git`, detached HEAD `e2bb77253f2bdc3844f1e6b87dd1594a0bec7db4` "Refactor out the structurizer to different files." (Nov 24 2026). Library version `2.79.0` (`CMakeLists.txt:167-170`; `build/libdxil-spirv-c-shared.so.2.79.0`). Built with CMake/ninja into `VW/tools/dxil-spirv/build/` on Nov 25 (`build/dxil-spirv` 91.8 MB, `libdxil-spirv-c-shared.so.2.79.0` 73.9 MB, plus static `libdxil-converter.a` etc.). Known-bad commit: NOTES.md:415-420 says `694cc67 "Only run fixup passes after structurizer has run"` fixes a stack-overflow segfault; `694cc67` is one commit ahead of the local HEAD (`git log HEAD..694cc67 | wc -l` = 1; `git merge-base --is-ancestor 694cc67 HEAD` is false).
- It is a C++ library plus a CLI. Own LLVM bitcode reader (a "small LLVM subset", `README.md:12-16`, no LLVM dependency), SPIRV-Tools and SPIRV-Cross as submodules. The CLI is `build/dxil-spirv <input> --output <path>` with many options (`--bindless`, `--root-constant`, `--root-descriptor`, `--validate`, `--meta-descriptor`, ...; `--help` output). The binary needs `LD_LIBRARY_PATH=build` to find the shared object (measured: it fails to start without that).
- **C API**: `dxil_spirv_c.h` (1187 lines): `dxil_spv_parse_dxil_blob` (line 939), `dxil_spv_create_converter` / `_with_reflection` (around 998), `dxil_spv_converter_set_entry_point`, `..._set_srv_remapper`, `_set_sampler_remapper`, `_set_uav_remapper`, `_set_cbv_remapper`, `_set_stage_input_remapper`, `_set_stage_output_remapper`, `_set_vertex_input_remapper`, `_set_root_constant_word_count`, `_set_root_descriptor_count`, `_set_meta_descriptor` (line 1170), `dxil_spv_converter_run` (1100), `dxil_spv_converter_get_compiled_spirv` (1103), `dxil_spv_get_version` (932), `dxil_spv_begin_thread_allocator_context` (1178). A pkg-config file exists (`build/dxil-spirv-c-shared.pc`).
- Stage enum covers vertex, hull, domain, geometry, pixel, compute, ray stages, amplification and mesh (`dxil_spirv_c.h:77-96`); mesh maps to `ExecutionModelMeshEXT` (`dxil_converter.cpp:4366`).
- Rust binding: none on this machine. `ls ~/.cargo/registry/src/*/ | grep -i 'spirv\|dxil\|spv'` printed nothing. Whether a crate exists on crates.io was not checked (no network use). So the options are an `-sys` crate of our own with `bindgen` or hand-written `extern "C"` for about 15 functions, or subprocess calls to the CLI. (the choice is a recommendation, section 7)

### What was already done on this machine

- `VW/tools/batch-dxil-spirv.sh` (read in full, 22 lines): runs the native `dxil-spirv` over every `.dxil`/`.dxbc` in a dump directory, with 8 MiB stack and 20 s timeout, writes `batch-results.txt`, lists exit codes (139 = stack-overflow SIGSEGV, 124 = timeout).
- The dump `VW/vkd3d-dump/` (from `VKD3D_SHADER_DUMP_PATH`, NOTES.md:411) holds 1667 `.dxil`, 5 `.dxbc`, 1670 `.spv`, 217 `.rs` (counts with `ls | sed | uniq -c`). The `.spv` files were produced by the dxil-spirv embedded in vkd3d-proton under Wine/Proton, from the DXIL that VIctory's translator emitted for the title (guess on provenance of each file; the two facts measured are that the filenames pair up and that exactly 2 `.dxil` lack a `.spv`: `8e201fd89b16053e`, `bf8cdcf94bf503f4`, matching NOTES.md:412-414).
- The checked-in `VW/vkd3d-dump/batch-results.txt` has only 22 lines, all exit 0, with a stale `<home>/<mount>/...` path prefix (measured). It is a small earlier sample, not the full result.
- **My re-run** (measured). The same loop as the script, over all 1667 `.dxil` in the dump, output discarded to `/dev/null`, exit codes only, written to scratchpad files `batch-default.txt`, `batch-bindless.txt`, `batch-validate.txt`:
  - default flags: `1665 exit 0`, `2 exit 139`;
  - `--bindless`: `1665 exit 0`, `2 exit 139`;
  - `--bindless --validate`: `1665 exit 0`, `2 exit 139`.
  The two exit-139 files are exactly `8e201fd89b16053e.dxil` and `bf8cdcf94bf503f4.dxil`, the known pre-`694cc67` crashes. NOTES.md:418 says that at `694cc67` both convert, and NOTES.md:451-453 says the in-game run with the fix had 0 overflows (sourced; I did not rebuild at `694cc67`).
  Caveats: I did not check whether `--validate` turns a validation failure into a non-zero exit (unmeasured), I did not run the SPIR-V on a GPU here, and the dump covers the pipelines that one Proton run created (1667 shaders), not the 81,064-entry cache. Whether the dump includes mesh and compute shaders was not classified, but NOTES.md:738 names compute shaders and `lib`-level notes name the world mesh pipeline.
- Related: NOTES.md:738 records that Marvisak's fork build made dxil-spirv abort with "Invalid type ID in cast<T>" on two compute shaders (`edc43d3e658a4b9d`, `b6df66af105d8b2d`); those are from another fork's DXIL, not from the translator in the earlier private VIctory tree.

### How bindings are remapped (measured from `dxil_spirv_c.h`)

- The converter calls your callbacks per resource it finds: `dxil_spv_srv_remapper_cb(userdata, const dxil_spv_d3d_binding*, dxil_spv_srv_vulkan_binding*)`, and the sampler, UAV and CBV equivalents (`dxil_spirv_c.h:375-386`).
- `dxil_spv_d3d_binding` (`:295-307`): `stage`, `kind` (`dxil_spv_resource_kind`), `resource_index`, `register_space`, `register_index`, `range_size`, `alignment` (16 for raw buffers, the stride for structured). This is exactly the information you need to recognise the translator's reserved spaces: `b0/space0` user data, `s<n>/space0` static samplers, `b|t|u<i>/space1` root views and the `t255/t254/u253` special slots.
- `dxil_spv_vulkan_binding` (`:309-333`): `set`, `binding`, `root_constant_index` or `input_attachment_index`, `bindless.heap_root_offset` + `bindless.use_heap`, and `descriptor_type` (identity, SSBO, texel buffer, buffer device address, UBO, input attachment, scalar-aligned SSBO; `:188-207`). UAVs add a counter binding and an offset binding (`:335-352`). CBVs can instead map to a push-constant word offset (`dxil_spv_cbv_vulkan_binding`, `:359-366`).
- Root constants and root descriptors count: `set_root_constant_word_count`, `set_root_descriptor_count` (`:1037-1041`), so `b0/space0` can become push constants or an inline uniform block (`--root-constant-inline-ubo` in the CLI).
- Meta descriptors: `DXIL_SPV_META_DESCRIPTOR_RESOURCE_DESCRIPTOR_HEAP_SIZE`, `..._RAW_DESCRIPTOR_HEAP_VIEW` (`:264-271`), used for the SM 6.6 heap path. `use_heap` handling appears in `dxil_converter.cpp:1462,1558,1765-1780`.
- `VW/tools/dxil-spirv/DESCRIPTORS.md` describes vkd3d-proton's model (descriptor heaps as big descriptor sets, root signature as push constants, separate sets for types; lines 6-55). Guess: tessera's renderer can follow the same model, because VIctory's DXIL is already written for heap indexing, so the natural Vulkan layout is a descriptor-indexing (bindless) set per heap type with `heap_root_offset` and the translator's byte offsets divided by 32 or 16.
- Output SPIR-V needs Vulkan features implied by the options (descriptor indexing, `VK_EXT_mesh_shader` for mesh, 64-bit atomics on images, subgroup ops, buffer device address if used). Which of these RADV on the user's machine exposes was not measured here.

## 5. Alternative: a SPIR-V emitter on the translator's IR

### Size (measured with `wc -l`)

`OLD/crates/victory-shader/src`:

| Group | Files | Lines |
|---|---|---|
| Backend-neutral front half | `gfx10/*`, `ir.rs` 2223, `structure.rs` 1890, `resource.rs` 4064, `io.rs` 919, `spill.rs` 380, `native.rs` 1274, `bvh.rs` 710, `dxbc.rs`, `dxil.rs` | 15,075 for the main set counted (`ir structure resource io spill native gfx10/* bvh`) |
| DXIL packaging | `emit/bitcode.rs` 1279, `container.rs` 556, `shader.rs` 1038, `validator.rs` 221 (Windows), `host.rs` 1581 (Windows), `own_bits.rs` 914 (this one is IR-level analysis, not DXIL-specific) | about 3,100 DXIL-specific lines (excluding `host.rs`, `validator.rs`, `own_bits.rs`) |
| Lowering IR to DXIL | `emit/lower.rs` | 14,123 |
| Wave/threading/etc. helpers | `emit/wave.rs` 1292, `threading.rs` 218, `intersect.rs` 599, `rect.rs` 484, `sampler.rs` 219, `mod.rs` 3205 | about 6,000 |
| Whole `emit/` dir including tests | | 32,773 |

(The "backend-neutral" claim is a guess from file headers and module doc comments, not from checking every function; `ir.rs`, `structure.rs`, `resource.rs`, `io.rs` import nothing from `emit`.)

A SPIR-V emitter would replace `bitcode.rs`, `container.rs`, `shader.rs` and most of `lower.rs` (14k lines, 143 `.op(` style call sites by a crude `grep -c`), and would need its own treatment of the wave-size workarounds in `emit/mod.rs` and `wave.rs`. The shortcuts in `lower.rs` list items that are properties of the console ISA and carry over unchanged as notes, though the decisions about how to express them change. My estimate for a new `emit_spirv` of equal coverage: on the order of 15-20k lines (guess, based on `lower.rs` size alone; no similar port was measured).

### Trade-offs

Through DXIL (existing path):
- Uses 100% of the translator's tested path (209 passing unit tests on Linux, plus whatever D3D12-diff tests ran on Windows). The DXIL is known to round-trip through one real consumer (vkd3d-proton's dxil-spirv: 1665/1667 files converted, section 4) and ran in-game under Proton for many runs (`NOTES.md`).
- Adds a second compiler (dxil-spirv) and its structurizer and optimizer passes between IR and SPIR-V. Two compile steps and a C++ build dependency (SPIRV-Tools/SPIRV-Cross), a 74 MB shared library.
- DXIL-isms leak: SM 6.6 heap indexing and reserved spaces, the `FMad` shortcut, wave-size declarations, the console's wave64 handling written against D3D12 wave rules. The user-data/space contract is VIctory's, not a good Vulkan contract (a Vulkan renderer maps it with remap callbacks, section 4).
- Conversion speed was not timed per shader; the whole 1667-file batch took 6.35 s of wall time with 8 jobs (`time` output, measured), so cost is small next to translation.

Direct SPIR-V:
- Control of descriptor layout (push constants, BDA for title memory instead of the 24 MiB `t255` and 2^21-entry `t254` tables), subgroup size control, no `FMad` limits (SPIR-V `Fma`), no structurizer round trip (note `structure.rs` already produces structured control flow).
- Cost: a large rewrite of the part where the correctness bugs were found over many runs (`lower.rs`). No existing tests apply (the diff tests are Windows/D3D12 only). Everything fixed in `lower.rs` since run 1 has to be re-derived or ported.

### Recommendation (guess, but reasoned from the measurements above)

- **First milestone: DXIL through dxil-spirv.** It gets real SPIR-V quickly (days, not months), against 1665 shaders known to convert. Vendor `victory-shader` as a dependency (it already builds on Linux) and call dxil-spirv through a small FFI crate. Keep the remap layer thin: one function from `(HostShader, resource)` to a Vulkan binding.
- **Long term: keep the IR and front half, add a SPIR-V backend, but only after the first milestone has produced a real picture and a profile.** Reason: the contract between translator and renderer (reserved spaces, 2^21-entry tables, heap indexing by byte offset) is a D3D12 contract that tessera, owning the memory layer, can improve (BDA instead of page directories). That change is where DXIL costs most. Decide with data: how many shaders use `t254/t255` and how often `FMad`, wave64 re-emission and the dxil-spirv optimizer matter on the RADV card. None of that was measured here.

## 6. Licenses (measured)

- **VIctory**: `OLD/LICENSE` is the GNU General Public License Version 3, 29 June 2007 (674 lines, text begins "GNU GENERAL PUBLIC LICENSE / Version 3, 29 June 2007"). `OLD/Cargo.toml:11`: `license = "GPL-3.0-or-later"`; `victory-shader/Cargo.toml:7` inherits it (`license.workspace = true`). No per-file SPDX header was found in `lib.rs` (grep for GPL/SPDX returned nothing).
- **dxil-spirv**: `VW/tools/dxil-spirv/LICENSE.MIT` (3,744 bytes): "Copyright (c) 2019-2022 Hans-Kristian Arntzen for Valve Corporation, SPDX-License-Identifier: MIT"; `README.md:119-121`: "currently licensed as MIT". The file also carries a notice for `third_party/bc-decoder` (MIT, Baldur Karlsson). Submodules: `third_party/SPIRV-Tools` and `third_party/SPIRV-Cross` are Apache License 2.0 (`LICENSE` first lines, measured), `spirv-headers` is Khronos MIT-style (`LICENSE`: "Copyright (c) 2015-2024 The Khronos Group Inc. Permission is hereby granted..."), `glslang-spirv` carries LunarG/Google BSD-style headers (measured: copyright lines and "Redistributions of source code must retain" text).
- **Implications for a local GPL project** (guess where it relies on outside legal knowledge; not looked up in this session): MIT, BSD-style and Apache-2.0 code may be combined into a GPL-3.0 work (Apache-2.0 is compatible with GPLv3 but not GPLv2-only), so tessera can vendor both under **GPL-3.0-or-later**, as long as it keeps each component's copyright notice and license text, and keeps the Apache `NOTICE`/license files where they exist. VIctory's code can only go into a project that is itself distributed under GPLv3-or-later terms; since tessera is "local and private" for now (`tessera/docs/policy.md`), no distribution obligation triggers today, but anything shared later must be GPL-compatible as a whole and offer the source. Consequences: do not mix VIctory code with GPLv2-only code, and keep it as a clearly marked vendored copy (or git dependency) so provenance stays clear. If tessera is ever to be non-GPL, VIctory cannot be used as a dependency; the SPIR-V-backend-on-own-IR route would also need a clean re-implementation of the front half, which is 15k lines.

## 7. What this means for tessera

1. **Take `victory-shader` as a vendored crate, unchanged, with default features.** It builds and passes 209 tests on Linux today (measured). Do not enable the `host` feature (Windows-only). Pin to the exact `OLD` tree state and record the commit; mark local patches. Its public contract is `emit::translate(&[u8]) -> HostShader` plus `native_programs` for the thread-group size and `UsedResource` list.
2. **Convert with dxil-spirv through the C API, not the CLI.** Build `libdxil-spirv-c-shared` from a commit at or after `694cc67` (the local checkout `e2bb772` crashes on 2 of 1667 files). Write a small `-sys` crate of about 15 `extern "C"` functions (parse blob, create converter, set remappers, set meta descriptors, run, get SPIR-V, free). Use the CLI only in tests and for batch checks like the one here.
3. **Define tessera's Vulkan binding layout once, and let the remap callbacks adapt the translator's D3D12 contract to it.** Recognise by `register_space`/`register_index`: `b0/space0` user data (push constants or an inline UBO sized by `user_data_dwords()`), `s<n>/space0` static samplers (immutable samplers or one sampler array), `b|t|u<i>/space1` root views (BDA or SSBO), heap accesses (`use_heap`, one bindless set per heap), and the reserved `t254/t255/u253` slots. For the title-memory-by-address slots, first leave them unsupported (they are behind `VICTORY_BVH_BUILDER=1` in VIctory, `pipeline.rs:265`) and decide later whether to feed them or replace them with BDA.
4. **Expect these gaps from the first day:** no hull/domain/geometry/amplification translation; rectangle lists need the generated geometry shader (or a vertex-pulling replacement); mesh shaders need `VK_EXT_mesh_shader`; wave64 programs depend on the host subgroup size you pass to `set_host_max_wave` (the translator sets behaviour from this at translate time, so it must be set before the first call and be part of tessera's cache key, as `shader_cache.rs:92-146` does for VIctory).
5. **Cache key for translated shaders** must include `TRANSLATOR_VERSION`, `translation_fingerprint()` and the dxil-spirv version plus remap layout. Keep the cache under `TESSERA_DATA_DIR`, not in the tree (policy).
6. **Defer the SPIR-V backend decision.** After a first rendered frame, measure: how many shaders touch the memory directory and strides table, how many hit the wave64 retry paths, per-shader convert time, and which RADV features are required. If the D3D12-shaped contract costs more than it saves, build a SPIR-V emitter against the same IR starting with the pixel and vertex subset (the simplest stages). Until then the DXIL path is the cheaper option.
7. **Open items not measured:** SPIR-V execution on RADV; whether any of the 1665 converted shaders needs a Vulkan feature RADV lacks; stage mix of the dump; existence of a published Rust binding; correctness of `--validate` exit codes; behaviour of `dxil-spirv` at `694cc67` on the 2 failing files (taken from `NOTES.md:418`).
