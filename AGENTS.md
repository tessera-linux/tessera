# tessera: notes for an agent taking over

Read in this order: `CLAUDE.md` (the rules of this repository), `docs/SYSTEMATIC-PLAN.md` (how the work is to be
done from now on, and what to do first), `docs/STATE.md` (where the work stands, what the
user has asked for, what to do next), `docs/PROGRESS.md`, then the research notes `docs/research/37`, `38` and
`39`, and `docs/knowledge/02-ruled-out.md` before proposing any test.

The rules in `CLAUDE.md` and the "Standing agreements" in `docs/STATE.md` are the user's and are binding for any
agent, not only Claude: no game run without the user's word, one GPU run at a time with the kernel log checked
after, nothing from the game in the tree, every claim labelled measured, sourced or guess.

## If you are here to analyze this repository, not to take over the work

Start with `docs/index.md`: it maps every document (research notes 01–61, knowledge docs,
plans) and the code (own crates, vendored crates, tools, experiments), and lists what is
deliberately not in the tree. Then `docs/glossary.md` for the run labels (`liveN`, `poolN`,
`rN`, the milestones) and `docs/policy.md` for what may never enter the tree.

Conventions you need to read the notes:

- "The user" is the repository's owner. The notes are third person, written by the agents
  that did the work; decisions marked "the user" are the owner's.
- Every claim is measured, sourced or guess and says which. `NOTES.md` line references point
  to a private log outside this repository; run data in the notes cannot be re-checked here.
- `vendor/` is third-party code (the VIctory family); its provenance is measured in
  `vendor/README.md`. Tessera's own code is `crates/`.
- The notes record runs of an unnamed commercial title on the owner's machine (RX 6800,
  RADV). No game bytes are in the tree.
- This repository is a public snapshot: one commit, no intermediate history.

Facts an assessor will want:

- `sh tools/policy-check.sh` scans the tree for policy violations, including private
  references; run it before judging the tree's contents.
- The build runs no code from the network: `build.rs` files set linker arguments and compile
  local C; no CI workflows exist.
