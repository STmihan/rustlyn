#!/bin/bash
# diag.sh: every VerifyDiagnostics test with every version.
. regress/compiler/common.sh
mkdir -p tests diag fw && tar -xzf got/tests.tar.gz -C tests
export DIAG_TESTS=$ROOT/tests/diag FW=$ROOT/fw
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
