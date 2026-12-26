#!/bin/bash
# selfhost.sh: the Roslyn that A and C build compiles Roslyn, and so does what comes out of it.
# The third generation has to be the second, byte for byte, and both what the Roslyn that csc
# built makes of the same sources.
. regress/compiler/common.sh
mkdir -p selfhost bundle && tar -xzf got/bundle.tar.gz -C bundle
shared=$(framework 11)
sdk=$(ls -d "$DOTNET_HOME"/sdk/11.* | sort -V | tail -1)
cd bundle
rsp=rsp/modern/Roslyn.rsp
grep '^"' $rsp | tr -d '"' > files.txt
defines=$(sed -n 's|^/define:||p' $rsp)
wc -l files.txt; echo "$defines"
hashing=$(sed -n 's|^/r:"\(.*System.IO.Hashing.dll\)"|\1|p' $rsp)
mkdir -p fw && cp refs/framework/*.dll fw/ && cp "$hashing" fw/
# The driver refers to all the framework it runs on has, so it runs on one of its own.
mkdir -p own/shared/Microsoft.NETCore.App
cp "$DOTNET" own/ && cp -r "$DOTNET_HOME/host" own/ && cp -r "$shared" own/shared/Microsoft.NETCore.App/
cp "$hashing" "own/shared/Microsoft.NETCore.App/$(basename "$shared")/"
cp "$ROOT/tools/selfhost/drive.cs" .
{
  printf '%s\n' /nologo /nostdlib+ /target:exe /out:drive.dll
  for path in refs/framework/*.dll; do echo "/r:$path"; done
  echo drive.cs
} > drive.rsp
"$DOTNET" "$sdk/Roslyn/bincore/csc.dll" -noconfig @drive.rsp
version=$(basename "$shared")
printf '{"runtimeOptions":{"tfm":"net11.0","framework":{"name":"Microsoft.NETCore.App","version":"%s"}}}' "$version" > drive.runtimeconfig.json
cat > check.cs <<'EOF'
using System;
using System.Collections.Generic;
using System.Linq;
public record Point(int X, int Y);
public static class C {
  public static int M(int x) => x + 1;
  public static string Greet(string who) => $"hi {who}";
  static IEnumerable<int> Numbers(int n) { for (int i = 0; i < n; i++) yield return i; }
  public static string Run() {
    var squares = Numbers(6).Where(x => x % 2 == 0).Select(x => x * x).ToList();
    object o = new Point(1, 2);
    return string.Join(",", squares) + " " + (o switch { Point { X: 1 } p => $"{p}", _ => "no" });
  }
}
EOF
drive() { DOTNET_ROOT=$PWD/own own/dotnet drive.dll "$@"; }
compile() { # compile <roslyn> <out> <resources from>
  mkdir -p "$(dirname "$2")"
  cp "$hashing" "$(dirname "$2")/"
  drive files.txt "$defines" --emit --roslyn "$1" --out "$2" --resources-from "$3" --nowarn RSEXPERIMENTAL006 2>&1
}
resx=src/libraries/roslyn/src/Compilers
for v in C A; do
  echo "=== $v builds Roslyn"
  mkdir -p gen/$v/1 && cp "$hashing" gen/$v/1/
  bin=$ROOT/bin/$v/target/release/examples
  $bin/assemble fw gen/$v/1/Roslyn.dll --define "$defines" --langversion preview --unsafe --nullable annotations \
    --resource Microsoft.CodeAnalysis.CodeAnalysisResources=$resx/Core/Portable/CodeAnalysisResources.resx \
    --resource Microsoft.CodeAnalysis.CSharp.CSharpResources=$resx/CSharp/Portable/CSharpResources.resx < files.txt
  cat gen/$v/1/Roslyn.stubs.txt | head
  echo "=== $v, generation 1 compiles a program"
  drive check.cs --roslyn gen/$v/1/Roslyn.dll
  for next in 2 3; do
    echo "=== $v, generation $((next - 1)) compiles Roslyn"
    compile gen/$v/$((next - 1))/Roslyn.dll gen/$v/$next/Roslyn.dll gen/$v/1/Roslyn.dll
  done
  echo "=== $v, generation 3 compiles a program"
  drive check.cs --roslyn gen/$v/3/Roslyn.dll
done
echo "=== the Roslyn of csc compiles Roslyn"
mkdir -p gen/csc/1 && cp csc/modern/Roslyn/Roslyn.dll "$hashing" gen/csc/1/
compile gen/csc/1/Roslyn.dll gen/csc/2/Roslyn.dll gen/C/1/Roslyn.dll
sha256sum gen/*/*/Roslyn.dll | tee $ROOT/selfhost/sums.txt
ls -l gen/*/*/Roslyn.dll
same() { cmp $1 $2 && echo "SAME $1 $2" || echo "DIFFERENT $1 $2"; }
same gen/C/2/Roslyn.dll gen/C/3/Roslyn.dll
same gen/C/2/Roslyn.dll gen/csc/2/Roslyn.dll
same gen/A/2/Roslyn.dll gen/A/3/Roslyn.dll
same gen/A/2/Roslyn.dll gen/csc/2/Roslyn.dll
