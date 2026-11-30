#!/bin/sh
set -eu

# Usage: sh tools/build-windows.sh [shim|shim-tests|victory]
#   shim     (default) the shim DLL and rlib, into target-tessera-shim, dev profile.
#   shim-tests  optimized Windows test executable in target-tessera-shim, diag profile.
#   victory  the vendored VIctory app (vendor/victory-app, package `victory`) with the facade
#            (vendor/victory-gpu-facade), into target-tessera, profile diag, no diagnostics feature
#            (docs/research/16-vendored-hle.md says why). Output:
#            $work/target-tessera/x86_64-pc-windows-msvc/diag/victory.exe
what=${1:-shim}
repo=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
work=${TESSERA_WORK:?set TESSERA_WORK to the work directory}
case "$what" in
    shim|shim-tests) target=$work/target-tessera-shim ;;
    victory) target=$work/target-tessera ;;
    *) echo "usage: $0 [shim|shim-tests|victory]" >&2; exit 2 ;;
esac
toolchain=1.98.1-x86_64-unknown-linux-gnu
host_cargo=${CARGO_HOME:-"$HOME/.cargo"}

while pgrep -f '(diag|release)/victory.exe run'; do
    echo 'VIctory is running. Waiting to build the shim.' >&2
    sleep 10
done

# Cargo writes locks and cargo-xwin regenerates its launcher and CMake files.
# Keep those writes in the shim target directory and read the installed SDK.
mkdir -p "$target/cargo" "$target/xwin-cache/xwin"
if [ ! -d "$target/cargo/registry" ]; then
    staging=$(mktemp -d "$target/cargo-registry.XXXXXX")
    cp -a --reflink=auto "$work/cargo/registry" "$staging/"
    mv -T "$staging/registry" "$target/cargo/registry"
    rmdir "$staging"
fi
# Lockfile resolution also needs the Linux workspace crates' index entries.
if [ ! -e "$target/cargo/host-registry.ready" ] && [ -d "$host_cargo/registry" ]; then
    cp -a --reflink=auto "$host_cargo/registry/." "$target/cargo/registry/"
    touch "$target/cargo/host-registry.ready"
fi
for item in crt sdk DONE; do
    if [ ! -e "$target/xwin-cache/xwin/$item" ]; then
        ln -s "$work/xwin-cache/xwin/$item" "$target/xwin-cache/xwin/$item"
    fi
done
export CARGO_HOME="$target/cargo"
export RUSTUP_HOME="$work/rustup"
export RUSTUP_TOOLCHAIN="$toolchain"
export XWIN_CACHE_DIR="$target/xwin-cache"
export PATH="$work/rustup/toolchains/$toolchain/bin:$work/cargo/bin:$PATH"
export CARGO_TARGET_DIR="$target"

cd "$repo"
while pgrep -f '(diag|release)/victory.exe run'; do
    echo 'VIctory is running. Waiting to build the shim.' >&2
    sleep 10
done
case "$what" in
    shim)
        exec cargo xwin build --offline --locked --target x86_64-pc-windows-msvc -p tessera-shim ;;
    shim-tests)
        exec cargo xwin test --offline --locked --target x86_64-pc-windows-msvc --profile diag -p tessera-shim --no-run ;;
    victory)
        exec cargo xwin build --offline --locked --target x86_64-pc-windows-msvc --profile diag -p victory ;;
esac
