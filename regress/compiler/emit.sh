#!/bin/bash
# emit.sh <net> <part>: compiles the bundle of one .NET. On Linux with B, with C, and with C in one
# thread; on Windows with C, and with C in one thread. The parts `decompile-<k>` read back what
# csc made and the assemblies of .NET itself instead.
. regress/compiler/common.sh
mkdir -p emitted
adapter=$ROOT/corpus/adapters/rustlyn.py
if [ "$RUNNER_OS" = Windows ]; then
  # A short folder: some of the paths come near the limit of Windows.
  work=/d/b
  mkdir -p $work bin/C && tar -xzf got/bin.tar.gz -C bin/C 2>/dev/null || tar -xzf got/bin-C-windows-latest/bin.tar.gz -C bin/C
  tar -xzf got/bundle.tar.gz -C $work
  root=$(cygpath -m "$ROOT")
  cd $work && python "$root/regress/compiler/emit.py" "$root/corpus/adapters/rustlyn.py" "$root/emitted/rows.json" \
    C="$root/bin/C" C1="$root/bin/C,1"
  exit
fi
mkdir -p bundle && tar -xzf got/bundle.tar.gz -C bundle
cd bundle
case $2 in
  emit) python3 $ROOT/regress/compiler/emit.py $adapter $ROOT/emitted/rows.json B=$ROOT/bin/B C=$ROOT/bin/C C1=$ROOT/bin/C,1 ;;
  decompile-*) python3 $ROOT/regress/compiler/decompile.py $1 $ROOT/bin $ROOT/emitted/decompiled ${2#decompile-} 2 2>&1 | tee $ROOT/emitted/decompile.log ;;
esac
