#!/usr/bin/env bash
# powercut.sh: what a power cut leaves of a snapshot just written (Linux, root).
#
# A file system in an image file is mounted, a snapshot is saved over an older
# one, and after a while the image is copied as it is: what the file system had
# not written yet is not in the copy, as after a cut. The copy is mounted, which
# replays its journal, and its snapshot is compared with both.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
v=${1:-C}
[[ -x $LAB/bin-$v/cachelab ]] || bash "$here/build.sh" "$v"
lab=$LAB/bin-$v/cachelab
t=$LAB/power; mkdir -p "$t" "$OUT"
export XDG_CACHE_HOME=$LAB/xdg
"$lab" project "$t/p" sdk 4
sudo apt-get install -y -q xfsprogs btrfs-progs > /dev/null 2>&1 || true
for fs in ext4 xfs btrfs; do
  for older in yes no; do
    for wait in 0 2 4 5 6 8 12 32; do
      image=$t/$fs.img; mount=$t/mnt; copy=$t/copy.img; after=$t/after
      sudo umount "$mount" "$after" 2> /dev/null || true
      rm -f "$image" "$copy"; mkdir -p "$mount" "$after"
      truncate -s 512M "$image"
      case $fs in ext4) mkfs.ext4 -q -F "$image";; *) "mkfs.$fs" -q -f "$image";; esac
      sudo mount -o loop "$image" "$mount"
      sudo chown "$(id -u)" "$mount"
      git -C "$t" --version > /dev/null
      if [[ $older == yes ]]; then
        "$lab" make "$t/p" "$mount/cache" > /dev/null
        cp "$mount/cache/compilation.bin" "$t/old.bin"
        sync -f "$mount/cache"
      fi
      echo "public class New$RANDOM { }" >> "$t/p/Use1.cs"
      "$lab" make "$t/p" "$mount/cache" > /dev/null
      sleep "$wait"
      # Only what reached the image: nothing is flushed for the copy.
      cp --sparse=always "$image" "$copy"
      cp "$mount/cache/compilation.bin" "$t/new.bin"
      if [[ $fs == btrfs ]]; then sudo umount "$mount"; fi
      if ! sudo mount -o loop$([[ $fs == xfs ]] && echo ,nouuid) "$copy" "$after" 2> /dev/null; then
        echo "$fs older=$older after ${wait}s: does not mount"; sudo umount "$mount" 2> /dev/null || true; continue
      fi
      found=$after/cache/compilation.bin
      if [[ ! -e $found ]]; then what="no file"
      elif cmp -s "$found" "$t/new.bin"; then what="the new one, whole"
      elif [[ $older == yes ]] && cmp -s "$found" "$t/old.bin"; then what="the old one, whole"
      else
        what="DAMAGED: $(stat -c %s "$found") of $(stat -c %s "$t/new.bin") bytes, $(tr -d '\0' < "$found" | wc -c) of them not zero"
        rm -rf "$t/taken"; mkdir "$t/taken"; cp "$found" "$t/taken/"
        "$lab" check "$t/p" "$t/taken" > "$t/said" 2>&1 || true; what="$what; $(sed -n 1p "$t/said")"
      fi
      echo "$fs older=$older after ${wait}s: $what"
      sudo umount "$after"; sudo umount "$mount" 2> /dev/null || true
    done
  done
done | tee "$OUT/powercut-$v.txt"
