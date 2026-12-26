#!/usr/bin/env bash
# build.sh A|B|C...: sources of each under $LAB/src-<v>, programs under $LAB/bin-<v>.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
exe=""; [[ "${RUNNER_OS:-}" == Windows ]] && exe=.exe
declare -A commit=([A]=3bb25fb [B]=8a4abf8 [C]=4b9718a)
for v in "$@"; do
  mkdir -p "$LAB/src-$v" "$LAB/bin-$v"
  git -C "$here/../.." archive --format=tar "${commit[$v]}" | tar -xf - -C "$LAB/src-$v"
  cp "$here/cachelab.rs" "$LAB/src-$v/crates/rustlyn-ide/examples/"
  what=(-p rustlyn-ide --example cachelab)
  (cd "$LAB/src-$v" && CARGO_TARGET_DIR="$LAB/target-$v" cargo build --release "${what[@]}")
  cp "$LAB/target-$v/release/examples/cachelab$exe" "$LAB/bin-$v/"
  if [[ $v != A ]]; then
    (cd "$LAB/src-$v" && CARGO_TARGET_DIR="$LAB/target-$v" cargo build --release -p rustlyn-lsp)
    cp "$LAB/target-$v/release/rustlyn-lsp$exe" "$LAB/bin-$v/"
  fi
done
