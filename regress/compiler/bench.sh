#!/bin/bash
# bench.sh: tools/bench/run.py with A, B and C, one after another on one machine, in three rounds
# that start with another version each. P is C held to one thread: a planted slowdown, to see that
# the table shows one.
. regress/compiler/common.sh
mkdir -p bench
curl -sSL https://dot.net/v1/dotnet-install.sh -o dotnet-install.sh
# An installation of its own: run.py takes the last SDK by name, and `9` comes after `11`.
bash dotnet-install.sh --channel 11.0 --install-dir $ROOT/dn > /dev/null
# This Roslyn refers to an assembly that the SDK has and the framework has not.
mkdir -p framework
cp dn/shared/Microsoft.NETCore.App/11.*/*.dll dn/sdk/11.*/System.IO.Hashing.dll framework/
for v in A B C P; do
  mkdir -p side/$v/tools/bench side/$v/target/release/examples
  cp -r tools/bench/* side/$v/tools/bench/
done
for v in A B C; do cp bin/$v/target/release/examples/{assemble,resx} side/$v/target/release/examples/; done
cp bin/C/target/release/examples/resx side/P/target/release/examples/
printf '#!/bin/bash\nRUSTLYN_THREADS=1 exec %s/bin/C/target/release/examples/assemble "$@"\n' $ROOT > side/P/target/release/examples/assemble
chmod +x side/P/target/release/examples/assemble
sha256sum side/*/target/release/examples/assemble
nproc; free -m | sed -n 2p; grep -m1 'model name' /proc/cpuinfo
round=0
for order in 'A B C P' 'C A B P' 'B C A P'; do
  round=$((round + 1))
  for v in $order; do
    echo "=== round $round, $v"
    python3 side/$v/tools/bench/run.py --dotnet $ROOT/dn --roslyn $ROOT/roslyn --repeat 3 --framework $ROOT/framework \
      --work $ROOT/side/$v/work --json bench/$round-$v.json
  done
done
python3 - <<'EOF'
import json, statistics
rows = {}
for turn in (1, 2, 3):
    for version in "ABCP":
        for row in json.load(open(f"bench/{turn}-{version}.json")):
            name = "csc" if row["compiler"] == "csc" else version
            assert not row["errors"] or name == "A", row
            rows.setdefault((row["corpus"], name), []).append(row)
print("Median of the rounds, each the best of three runs; in brackets the least and the most.")
for corpus in ("hello", "dependencies", "core", "everything"):
    for name in ("csc", "A", "B", "C", "P"):
        got = rows[corpus, name]
        def show(key, digits):
            values = [row[key] for row in got]
            return f"{statistics.median(values):.{digits}f} ({min(values):.{digits}f}-{max(values):.{digits}f})"
        print(f"{corpus:13s} {name:4s} wall {show('wall', 2)} s | cpu {show('cpu', 2)} s | peak {show('peak_mib', 0)} MiB")
    for key in ("wall", "cpu", "peak_mib"):
        b, c = (statistics.median(row[key] for row in rows[corpus, name]) for name in "BC")
        print(f"{corpus:13s} C against B, {key}: {100 * (c / b - 1):+.1f}%")
EOF
