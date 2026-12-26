#!/bin/bash
# cav.sh <shard> <shards>: one shard of the CompileAndVerify programs, with every version on the
# same machine; then what is not the same everywhere once more, one program at a time.
. regress/compiler/common.sh
mkdir -p tests cav && tar -xzf got/tests.tar.gz -C tests
export CAV_TESTS=$ROOT/tests/cav
export FWVER
FWVER=$(basename "$(framework 10)")
rid=linux-x64
mkdir -p ilasm
curl -sSL -o ilasm/ilasm.zip \
  https://api.nuget.org/v3-flatcontainer/runtime.$rid.microsoft.netcore.ilasm/10.0.12/runtime.$rid.microsoft.netcore.ilasm.10.0.12.nupkg
python3 -m zipfile -e ilasm/ilasm.zip ilasm/pkg
export ILASM=$ROOT/ilasm/pkg/runtimes/$rid/native/ilasm
chmod +x "$ILASM"
ls "$CAV_TESTS" | grep '\.cs$' | grep -Ev '\.(ref|part)[0-9]*\.cs$' | sed 's/\.cs$//' | sort \
  | awk -v s="$1" -v n="$2" 'NR % n == s' > cav/names.txt
echo "$(wc -l < cav/names.txt) programs, .NET $FWVER"

pass() { # pass <round> <names> <jobs>
  for v in A B C; do
    echo "== round $1, $v"
    ONLY=$ROOT/$2 RESULTS=$ROOT/cav/r$1-$v OUT=$ROOT/out/$v BUILD=$ROOT/bin/$v/target/release/examples/build \
      bash tools/cav/run.sh "$3"
    # One line a program: how it ended.
    { sed 's/$/ pass/' cav/r$1-$v/pass.txt; cat cav/r$1-$v/fail.txt; } | sort > cav/r$1-$v.txt
    (cd out/$v && find . -name '*.dll' | sort | xargs -r sha256sum) > cav/r$1-$v.sha
    if [ "$1" = 2 ]; then
      tar -czf cav/out-$v.tar.gz -C out $v
    else
      (cd out/$v && find . -name build.log -size +0 | sort | xargs -r grep -H . | cut -c1-600) | gzip > cav/logs-$v.txt.gz
      (cd out/$v && find . -name actual.txt | tar -czf $ROOT/cav/actual-$v.tar.gz -T -)
    fi
  done
}

pass 1 cav/names.txt 4
diff cav/r1-B.sha cav/r1-C.sha > cav/bytes-B-C.txt && echo "B and C: the same bytes"
cat cav/r1-?.txt | sort | uniq -c | awk '$1 != 3 { print $2 }' | sort -u > cav/differ.txt
awk '/^[<>]/ { print $3 }' cav/bytes-B-C.txt | cut -d/ -f2 | sort -u >> cav/differ.txt
sort -u -o cav/differ.txt cav/differ.txt
echo "$(wc -l < cav/differ.txt) programs are not the same everywhere"
if [ -s cav/differ.txt ]; then pass 2 cav/differ.txt 1; fi
tar -czf cav.tar.gz cav
