#!/usr/bin/env bash
# scenarios.sh <kills> <races>: every scenario, on the runner's system, with small disks to fill.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
export KILLS=$1 RACES=$2
mkdir -p "$OUT" "$LAB/t"
bash "$here/build.sh" A B C
export LOCALAPPDATA=$LAB/lad XDG_CACHE_HOME=$LAB/xdg PYTHONUTF8=1
FULL=""
for mb in 2 5 8 12 16 24; do
  disk=$LAB/disk$mb
  mkdir -p "$disk"
  if [[ "${RUNNER_OS:-}" == Windows ]]; then
    (( mb >= 12 )) || continue
    script=$LAB/disk$mb.txt
    w=$(cygpath -w "$LAB")
    printf 'create vdisk file="%s\\disk%s.vhd" maximum=%s type=fixed\nselect vdisk file="%s\\disk%s.vhd"\nattach vdisk\ncreate partition primary\nformat fs=ntfs quick label=full\nassign mount="%s\\disk%s"\n' "$w" "$mb" "$mb" "$w" "$mb" "$w" "$mb" > "$script"
    MSYS2_ARG_CONV_EXCL='*' diskpart /s "$(cygpath -w "$script")" | tail -3 || continue
  else
    sudo mount -t tmpfs -o "size=${mb}m,uid=$(id -u)" tmpfs "$disk"
  fi
  FULL="$FULL;$disk"
done
export FULL
py=python3; command -v python3 >/dev/null || py=python
$py "$here/planted.py" 2>&1 | tee "$OUT/planted.txt" || true
$py "$here/crafted.py" 2>&1 | tee "$OUT/crafted.txt" || true
$py "$here/scenarios.py" 2>&1 | tee "$OUT/scenarios.txt" || true
$py "$here/generated.py" 2>&1 | tee "$OUT/generated.txt" || true
