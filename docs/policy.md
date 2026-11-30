# What may and may not enter this repository

These rules keep the repository publishable.

## Never in the tree

1. **Anything from a game.** No assets, no executable bytes, no shader bytes or dumps, no disassembly
   listings, no logs or screenshots that hold game data, no recorded frames. Recorded frames and caches
   live outside the tree, in the directory `TESSERA_DATA_DIR` names.
2. **Console SDK material.** No header text, no doc text, no driver disassembly, nothing derived from them.
3. **Private correspondence** and personal paths.

## Fine in the tree

- Names of API functions and structures, slot offsets, argument counts, flag values and sizes, stated in
  our own words. They are facts about an interface.
- Addresses inside a title written as `title+0x...` with a sentence on what happens there.
- Numbers measured on our own runs.
- Shaders and test data we wrote ourselves.

## One exception

`vendor/victory-formats/src/bcpack-tables.bin` (76 KiB): the constant tables of the BCPack texture
format, vendored with VIctory's format crate. VIctory's own asset policy lists it as an exception for
the same reason: the tables belong to the format, not to a game.

## Paths

Paths to games, caches, recordings and logs are never hard-coded. They come from the environment
(`TESSERA_GAME_DIR`, `TESSERA_DATA_DIR`) or from a config file outside the tree.

## Check

`tools/policy-check.sh` scans the tree for file types and sizes that should not be there. Run it before
staging files.
