# Sourced by the stage scripts: unpacks the builds and finds .NET.
set -u
ROOT=$PWD
for v in A B C; do
  archive=got/bin-$v-ubuntu-latest/bin.tar.gz
  if [ -f $archive ]; then mkdir -p bin/$v && tar -xzf $archive -C bin/$v; fi
done
export DOTNET
DOTNET=$(readlink -f "$(command -v dotnet)")
DOTNET_HOME=$(dirname "$DOTNET")
# The newest shared framework of a major version.
framework() { ls -d "$DOTNET_HOME"/shared/Microsoft.NETCore.App/"$1".* | sort -V | tail -1; }
