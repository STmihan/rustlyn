#!/usr/bin/env bash
# powercut.sh A|B|C: what a power cut leaves of a snapshot just written.
#
# Linux: a file system in an image is mounted, a snapshot is saved over an older
# one, and after a while the file system is shut down as the tests of XFS do it
# (`xfs_io -x -c shutdown`): nothing more reaches the image, the log included.
# It is mounted again, which replays its journal, and the snapshot is compared
# with both. Windows: see powercut_windows.py.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
v=${1:-C}
bash "$here/build.sh" "$v"
export LOCALAPPDATA=$LAB/lad XDG_CACHE_HOME=$LAB/xdg PYTHONUTF8=1
if [[ "${RUNNER_OS:-}" == Windows ]]; then
  python "$here/powercut_windows.py" "$v" ${2:-} 2>&1 | tee "$OUT/powercut-windows-$v${2:-}.txt"
  exit
fi
lab=$LAB/bin-$v/cachelab
t=$LAB/power; mkdir -p "$t" "$OUT"
"$lab" project "$t/p" sdk 4
sudo apt-get install -y -q xfsprogs > /dev/null 2>&1
mount=$t/mnt; mkdir -p "$mount"
for fs in ext4 xfs; do
  for older in yes no; do
    for wait in 0 1 2 3 4 5 6 8 12 20 32; do
      image=$t/$fs.img
      sudo umount "$mount" 2> /dev/null || true
      rm -f "$image"
      truncate -s 512M "$image"
      case $fs in ext4) mkfs.ext4 -q -F "$image";; *) mkfs.xfs -q -f "$image";; esac
      sudo mount -o loop "$image" "$mount"
      sudo chown "$(id -u)" "$mount"
      if [[ $older == yes ]]; then
        "$lab" make "$t/p" "$mount/cache" > /dev/null
        cp "$mount/cache/compilation.bin" "$t/old.bin"
        sync -f "$mount/cache"
      fi
      echo "public class New${RANDOM}x$RANDOM { }" >> "$t/p/Use1.cs"
      good=$("$lab" make "$t/p" "$mount/cache")
      cp "$mount/cache/compilation.bin" "$t/new.bin"
      sleep "$wait"
      sudo xfs_io -x -c shutdown "$mount"
      sudo umount "$mount"
      sudo mount -o loop "$image" "$mount"
      found=$mount/cache/compilation.bin
      if [[ ! -e $found ]]; then what="no file"
      elif cmp -s "$found" "$t/new.bin"; then what="the new one, whole"
      elif [[ $older == yes ]] && cmp -s "$found" "$t/old.bin"; then what="the old one, whole"
      else
        rm -rf "$t/taken"; mkdir "$t/taken"; cp "$found" "$t/taken/"
        "$lab" check "$t/p" "$t/taken" > "$t/said" 2>&1 || true
        what="DAMAGED: $(stat -c %s "$found") of $(stat -c %s "$t/new.bin") bytes, $(tr -d '\0' < "$found" | wc -c) of them not zero; $good; $(sed -n 1p "$t/said")"
      fi
      echo "$fs older=$older after ${wait}s: $what"
      sudo umount "$mount"
    done
  done
done | tee "$OUT/powercut-linux-$v.txt"
