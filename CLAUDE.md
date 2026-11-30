# tessera: notes for Claude Code

Start with `README.md`, then `docs/architecture.md`, `docs/decisions.md`, `docs/roadmap.md`.

## Rules of this repository

- **Nothing from a game and no console SDK text in the tree** (`docs/policy.md`). Traces, caches, logs
  live outside it. Run `sh tools/policy-check.sh` before suggesting files to stage.
- **Every claim is measured, sourced or a guess, and says which.** A measured claim names the command or
  the experiment. One run is one sample.
- **A decision changes by a dated note under its entry** in `docs/decisions.md`, with the measurement
  that changed it.
- **Before proposing a test, read `docs/knowledge/02-ruled-out.md`.** Much has been tried already.
- **`// shortcut:`** marks a known approximation in code. Say what would break.
- Comments state facts in plain sentences.

## Working with the game

- The user runs the game and judges pictures. Never start, stop or kill a game run, a Wine server or any
  process the user may own.
- Never run `wine` without `WINEPREFIX` set, and never `wine --version`: it leaves a server running.
- No builds while the game runs. Build into a separate target directory.
- Offline replay (`tessera-replay`) is the way to measure. Prefer it to a live run.

## Layout of work

- Linux side: system Rust, `cargo build`, `cargo test`.
- Windows side (`tessera-shim` and vendored loader/console APIs): cargo-xwin with the toolchain kept in
  `<work>` (see `docs/research/03-loader-hle-seams.md`, section 6).
- Old notes, runs and logs: `<work>` (`NOTES.md`). An earlier
  private VIctory tree is the read-only reference for this project.
