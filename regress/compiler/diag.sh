#!/bin/bash
# diag.sh <shard> <shards>: the VerifyDiagnostics tests of one shard with every version.
. regress/compiler/common.sh
mkdir -p tests diag fw shard && tar -xzf got/tests.tar.gz -C tests
ls tests/diag | sed -n 's/\.diag$//p' | sort | awk -v s="$1" -v n="$2" 'NR % n == s'   | while read -r name; do mv tests/diag/$name.* shard/; done
export DIAG_TESTS=$ROOT/shard FW=$ROOT/fw
shared=$(framework 10)
echo "$shared"
# The assemblies tools/diag/run.sh takes.
for a in System.Private.CoreLib System.Runtime System.Console System.Collections System.Linq \
         System.Linq.Expressions System.Memory System.ObjectModel System.Runtime.InteropServices \
         System.Threading System.Threading.Tasks Microsoft.CSharp; do
  cp "$shared/$a.dll" fw/
done
for v in A B C; do
  echo "== $v"
  RESULTS=$ROOT/diag/$v OUT=$ROOT/diag/out-$v DIAGNOSE=$ROOT/bin/$v/target/release/examples/diagnose bash tools/diag/run.sh 4
done
diff -r diag/out-B diag/out-C > diag/B-C.txt && echo "B and C: the same output"
echo "$(grep -c '^diff\|^Only' diag/B-C.txt) files differ between B and C"
tar -czf diag.tar.gz diag
