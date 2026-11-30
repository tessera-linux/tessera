#!/bin/sh
# Scans the tree for things docs/policy.md keeps out, including private references.
cd "$(dirname "$0")/.." || exit 2

# The constant tables of the BCPack format are the one allowed binary.
allowed="./vendor/victory-formats/src/bcpack-tables.bin"
# Personal home paths are always forbidden. Extra terms (one extended regex per line) can be kept
# outside the published tree in .git/info/policy-patterns; they are added when that file exists.
private_pattern='/[h]ome/[a-z][a-z0-9_-]*/'
extra=$(git rev-parse --git-path info/policy-patterns 2>/dev/null)
if [ -n "$extra" ] && [ -f "$extra" ]; then
  while IFS= read -r line; do
    case "$line" in ''|'#'*) continue ;; esac
    private_pattern="$private_pattern|$line"
  done < "$extra"
fi
# Files git would publish: tracked plus untracked that no ignore or .git/info/exclude rule hides.
# Outside a git checkout, every file except build output.
list_files() {
  if git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    git ls-files -z -co --exclude-standard | tr '\0' '\n' | sed 's|^|./|' | while IFS= read -r f; do
      [ -f "$f" ] && printf '%s\0' "$f"
    done
  else
    find . \( -name .git -o -path ./.claude/worktrees -o -name 'target*' \) -prune -o -type f -print0
  fi
}
if list_files | xargs -0 sh -c '
  allowed=$1
  private_pattern=$2
  shift 2
  bad=0
  for f do
    [ "$f" = "$allowed" ] && continue
    case "$f" in
      *.exe|*.dll|*.so|*.pdb|*.lib|*.bin|*.dds|*.rpf|*.xvc|*.cso|*.dxil|*.spv|*.rdc|*.tfr|*.zip|*.ZIP|*.log)
        printf "kind not allowed: %s\n" "$f"
        bad=1 ;;
    esac
    if size=$(stat -c %s -- "$f"); then
      if [ "$size" -gt 1048576 ]; then
        printf "over 1 MiB (%s bytes): %s\n" "$size" "$f"
        bad=1
      fi
    else
      bad=1
    fi
    case "$f" in
      *.h|*.hpp|*.idl)
        if grep -qE "Copyright \(c\) Microsoft|D3DINTERFACE\(|_Function_Table" "$f"; then
          printf "looks like SDK header text: %s\n" "$f"
          bad=1
        fi ;;
    esac
    [ "$f" = "./tools/policy-check.sh" ] && continue
    grep -IqiE -- "$private_pattern" "$f"
    case $? in
      0) printf "private reference: %s\n" "$f"; bad=1 ;;
      1) ;;
      *) bad=1 ;;
    esac
  done
  exit "$bad"
' sh "$allowed" "$private_pattern"; then
  echo "policy: clean"
else
  exit 1
fi
