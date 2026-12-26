#!/bin/bash
# cases.sh: small programs that showed a difference, through each decompiler: built by csc and by C,
# read back by A, B and C, built again by csc and run. The whole of it twice.
. regress/compiler/common.sh
shared=$(framework 10)
version=$(basename "$shared")
sdk=$(ls -d "$DOTNET_HOME"/sdk/10.* | sort -V | tail -1)
mkdir -p cases/work
{
  printf '%s\n' /nologo /nostdlib+ /unsafe+ /langversion:preview /warn:0 /optimize+ /target:exe
  for path in "$shared"/System*.dll "$shared"/Microsoft.CSharp.dll; do echo "/r:$path"; done
} > cases/csc.rsp
csc() { "$DOTNET" "$sdk/Roslyn/bincore/csc.dll" -noconfig @cases/csc.rsp "-out:$2" "$1"; }
run() {
  printf '{"runtimeOptions":{"tfm":"net10.0","framework":{"name":"Microsoft.NETCore.App","version":"%s"}}}' "$version" > "${1%.dll}.runtimeconfig.json"
  "$DOTNET" "$1" 2>&1 | head -5
}
for turn in 1 2; do
  for source in regress/compiler/cases/*.cs; do
    name=$(basename "$source" .cs)
    for maker in csc C; do
      out=cases/work/$turn/$name/$maker; mkdir -p $out
      if [ $maker = csc ]; then csc $source $out/$name.dll; else
        bin/C/target/release/examples/build $source $out --references "$shared" --langversion preview --optimize > /dev/null; fi
      echo "=== turn $turn, $name built by $maker"
      run $out/$name.dll
      for v in A B C; do
        mkdir -p $out/$v
        bin/$v/target/release/decompile $out/$name.dll --references "$shared" > $out/$v/$name.cs
        echo "--- read back by $v"
        if [ $turn = 1 ]; then cat $out/$v/$name.cs; fi
        csc $out/$v/$name.cs $out/$v/$name.dll && run $out/$v/$name.dll
      done
    done
  done
done
