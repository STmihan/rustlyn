#!/usr/bin/env bash
# What the public Rust API of A lost or changed in C. Usage: api.sh A C OUT
set -u
a=$1 c=$2 out=$3
mkdir -p "$out"
out=$(cd "$out" && pwd)
git worktree add --detach ../api-A "$a"
git worktree add --detach ../api-C "$c"
# The toolchain of the repository is pinned; the tools read what the documentation of a nightly has.
export RUSTUP_TOOLCHAIN=nightly
for crate in text syntax diagnostics metadata semantics emit interpret decompile ide ffi analyzer; do
  name=rustlyn-$crate
  for v in A C; do
    (cd "../api-$v" && CARGO_TARGET_DIR="../api-target-$v" cargo public-api -p "$name" -sss --color never) \
      > "$out/$name-$v.txt" 2> "$out/$name-$v.err"
  done
  diff "$out/$name-A.txt" "$out/$name-C.txt" > "$out/$name.diff"
  echo "$name: gone or changed $(grep -c '^<' "$out/$name.diff"), new $(grep -c '^>' "$out/$name.diff")" | tee -a "$out/summary.txt"
  (cd ../api-C && cargo semver-checks -p "$name" --baseline-root ../api-A --release-type patch --color never) \
    > "$out/$name.semver.txt" 2>&1
done
[ -n "${GITHUB_STEP_SUMMARY:-}" ] && cat "$out/summary.txt" >> "$GITHUB_STEP_SUMMARY"
exit 0
