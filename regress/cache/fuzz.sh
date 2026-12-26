#!/usr/bin/env bash
# fuzz.sh <version> <seed> <cases of compilation.bin a shard> <shards> <cases of outlines.bin> <cases of generated-files.bin>
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
v=$1 seed=$2 each=$3 shards=$4 outlines=$5 generated=$6
bash "$here/build.sh" "$v"
lab=$LAB/bin-$v/cachelab
t=$LAB/t; mkdir -p "$t" "$OUT"
export LOCALAPPDATA=$LAB/lad XDG_CACHE_HOME=$LAB/xdg
"$lab" project "$t/sdk" sdk 4
"$lab" project "$t/unity" unity 2
"$lab" make "$t/sdk" "$t/cache-sdk"
"$lab" make "$t/unity" "$t/cache-unity"
# The snapshot of a moment before, for a file that is half of each.
cp "$t/sdk/Use3.cs" "$t/kept.cs"
echo 'public class Extra { public int More(int by) => by + 1; }' >> "$t/sdk/Use3.cs"
"$lab" make "$t/sdk" "$t/cache-other"
cp -p "$t/kept.cs" "$t/sdk/Use3.cs"
"$lab" make "$t/sdk" "$t/cache-sdk"
cp "$t/cache-other/compilation.bin" "$t/cache-sdk/compilation.bin.other"
"$lab" check "$t/sdk" "$t/cache-sdk"
"$lab" sections "$t/cache-sdk/compilation.bin"
# The damage is timed against a limit of a minute: no more at once than cores.
for shard in $(seq 1 "$shards"); do
  "$lab" fuzz "$t/sdk" "$t/cache-sdk" "$t/w$shard" "$OUT/compilation-$v-$shard.jsonl" compilation $((seed * 100 + shard)) "$each" &
done
wait
if [[ $outlines != 0 && -f $t/cache-sdk/outlines.bin ]]; then
  "$lab" fuzz "$t/sdk" "$t/cache-sdk" "$t/w" "$OUT/outlines-$v.jsonl" outlines "$seed" "$outlines"
fi
if [[ $generated != 0 && -f $t/cache-unity/generated-files.bin ]]; then
  "$lab" fuzz "$t/unity" "$t/cache-unity" "$t/w" "$OUT/generated-$v.jsonl" generated "$seed" "$generated"
fi
py=python3; command -v python3 >/dev/null || py=python
for name in compilation outlines generated; do
  files=("$OUT/$name-$v"*.jsonl)
  [[ -f ${files[0]} ]] || continue
  echo "######## $name.bin, $v"
  $py "$here/summary.py" "${files[@]}" | tee "$OUT/$name-$v.txt"
done
