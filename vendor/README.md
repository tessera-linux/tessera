# vendor

These crates supply the VIctory loader, console APIs, shader translator and formats.
The Windows app lives in `victory-app/`. The tessera facade in `victory-gpu-facade/`
uses the package name `victory-gpu` to connect the vendored HLE to `tessera-shim`.
See [research 16](../docs/research/16-vendored-hle.md) for the initial integration.

## Provenance (measured 2026-11-30)

Method: each vendored file's git blob id (`git hash-object`) was compared with the blob at
the same path in every remote ref and in the full history (`git log --all`) of four public
clones, with the mapping `vendor/victory-app/` to `apps/victory/` and `vendor/<crate>/` to
`crates/<crate>/`. 134 files map to upstream paths; the 17 files of `victory-gpu-facade/`
(16 `.rs`, 1 `Cargo.toml`) are tessera's own.

Public repositories (origin URL, tip `origin/HEAD` commit):

| Repository | Tip commit | Files identical at tip |
|---|---|---:|
| [Marvisak/VIctory](https://github.com/Marvisak/VIctory) | `63bcca43c6a00a758510398fa43096ce7e4f7df0` | 33 |
| [fxceless/victory-fork](https://github.com/fxceless/victory-fork) | `368967f8fea2a982cea134c5a051b2afe7d9fc8f` | 83 |
| [Slaktarn700/SlaktarnVI](https://github.com/Slaktarn700/SlaktarnVI) | `88abc53a67012786f9d998d6539dbf0a4597e386` | 71 |
| [lobomfz/VIctory-xmem](https://github.com/lobomfz/VIctory-xmem) | `cd811c1b5ce8ddc9854230e293e9d9d2df73b44c` | 30 |

Results over the 134 mapped files:

- **105 are byte-identical to a blob in the history of one of these four repositories.**
  95 of them match a remote ref (any branch) and 10 more match older history. The
  xmem repository's first commit `3d997853cd9cfa274695a97000ea35629df1213a` (2026-11-27,
  "initial commit") alone matches 90.
- **7 differ from a public blob only by our publication edits** (paths and game names
  replaced; the private original was identical to the public blob): `victory-hle/src/lib.rs`,
  `modules/files.rs`, `modules/lifecycle.rs`, `victory-loader/src/resolution.rs`,
  `victory-shader/src/emit/diff_tests.rs` (public base: xmem `3d997853cd`),
  `modules/d3d12x.rs` (SlaktarnVI history) and `runtime.rs` (fxceless, SlaktarnVI and xmem history).
- **11 carry local changes with no matching public blob.** Nearest public base is xmem
  `3d997853cd`; the same files are closer still in a Belobug/VIctory-Belobug-AMD clone
  (see below). Files:
  - `victory-formats/Cargo.toml`, `victory-shader/Cargo.toml`: workspace keys inlined.
  - `victory-shader/src/emit/host.rs`: resolves the root-signature serializer at run time
    (diff against xmem `3d997853cd`: 39 lines, against that clone: 38).
  - `victory-shader/src/{depth,lib,structure,resource}.rs`, `emit/{mod,lower}.rs`: the stack
    guard below (`depth.rs` is new; `lib.rs`, `resource.rs`, `structure.rs`: 14, 21 and 60
    differing lines against xmem `3d997853cd`; `lower.rs` differs by 641 lines there but 11 against
    the Belobug clone).
  - `victory-hle/src/modules/xmem.rs`: 354 differing lines against xmem `3d997853cd`, 42 against the
    Belobug clone; no exact public revision.
  - `victory-loader/src/crash.rs`: 14 differing lines against both; no exact public revision.
- **11 more have a base only in a local clone of Belobug/VIctory-Belobug-AMD** (origin URL
  `https://github.com/Belobug/VIctory-Belobug-AMD.git`, which returned HTTP 404 when checked
  on 2026-11-30, so it is not claimed as public). Eight match that clone's history
  unchanged: `victory-app/src/{main,warm}.rs`, `victory-hle/Cargo.toml`,
  `victory-hle/src/modules/dstorage.rs`, `victory-shader/src/emit/{intersect_tests,shader,valu_tests,wave64_tests}.rs`.
  Three (`victory-app/src/run.rs`, `victory-loader/src/{descriptor_sites,frame_rate}.rs`) matched it before
  our publication edits.
- `victory-gpu-facade/` is the tessera adapter between the vendored HLE and `tessera-shim`.

Counts: 105 + 7 + 11 (local changes) + 11 (Belobug clone base) = 134.

Specific files:

- `victory-formats/src/bcpack-tables.bin` is byte-identical to `origin/HEAD` of fxceless/victory-fork,
  SlaktarnVI, lobomfz/VIctory-xmem and Marvisak/VIctory.
- `victory-hle/src/modules/xg.rs` and `victory-game/src/sgd5.rs` are byte-identical to `origin/HEAD` of
  fxceless/victory-fork and SlaktarnVI. They differ from Marvisak/VIctory's tip (an older revision of
  them is in its history, not matched).
- The source of the tables before VIctory was not checked here.

Whiplash is a public source drop (zip with `Whiplash-Launcher`, `Whiplash-AMD`,
`Whiplash-NVIDIA`), not a git repository. 42 vendored files are byte-identical to the same paths in its
`Whiplash-NVIDIA` tree (compared with `cmp`); none of the unmatched files above matches it. `victory-shader/src/depth.rs`
is written here; it follows `Whiplash-NVIDIA/crates/victory-shader/src/depth.rs`, which differs from it.

## Other local changes

- Facade and app glue: see `victory-gpu-facade/`.
- Integration notes: [research 16](../docs/research/16-vendored-hle.md#vendored-lines-changed).

### Stack guard (2026-11-30)

The public Whiplash NVIDIA source drop supplied the reference
`Whiplash-NVIDIA/crates/victory-shader/src/depth.rs`. The drop's source comments
report stack overflows on pipeline workers during world load. See the
[Whiplash source review](../docs/research/54-whiplash-scouts.md).

- New `victory-shader/src/depth.rs`: `guarded`, `too_deep`, `TOO_DEEP`, `HEADROOM`.
- `lib.rs` adds `ShaderError::TooDeep` and `is_too_deep()`. `emit/mod.rs` runs
  `translate_retried` under `depth::guarded` and returns `TooDeep` when the guard trips.
- `too_deep()` checks, with stand-ins that are not memoized: `structure.rs` (`ite`, `forget`, `restrict`,
  `mask`), `resource.rs` (`sum`, `vorigin`, `carried`, `leaves`, `spilled`), `emit/lower.rs` (`boolean`,
  `used_kind`, `lane_heap_index`).
- Non-Windows floor: 1.5 MiB below `translate`'s frame, so a thread with under about 2 MiB of stack can still
  overflow. Windows floor: `GetCurrentThreadStackLimits`, keeping 1 MiB or a quarter of the stack.
- Changing any file under `src/` changes `VICTORY_SHADER_SOURCE_HASH`, so `translator_fingerprint()` changes
  and every cached translation is made again.
- `TooDeep` is not stored: `tessera-shaders` writes a cache entry only after a successful translation and
  conversion (test `a_too_deep_refusal_is_not_stored`).

## Licence and BCPack tables

The VIctory crates carry their GPL-3.0-or-later notices. The [upstream asset
policy](https://github.com/Marvisak/VIctory/blob/63bcca43c6a00a758510398fa43096ce7e4f7df0/docs/asset-policy.md#the-one-exception)
identifies `bcpack-tables.bin` as format-wide BCPack tables and excludes them from
its licence. The file is included by `victory-formats/src/bcpack.rs` and is the
binary exception in [tessera's policy](../docs/policy.md). The comparison establishes
the bytes' public source. The tables' origin before VIctory remains unverified.
