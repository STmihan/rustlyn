#!/usr/bin/env bash
# The integration tests of A on the code of C, one test file at a time, so that one that does
# not compile hides no other. Usage: old_tests.sh A C OUT
set -u
a=$1 c=$2 out=$3
mkdir -p "$out"
out=$(cd "$out" && pwd)
git worktree add --detach ../old "$c"
cd ../old || exit 1
crates=$(git ls-tree --name-only "$a" crates/)
for crate in $crates; do
  if git cat-file -e "$a:$crate/tests" 2>/dev/null; then
    rm -rf "$crate/tests"
    git archive "$a" "$crate/tests" | tar -x
  fi
done
git status --short > "$out/overlay.txt"

export RUSTLYN_REQUIRE_DOTNET=1
# The tests of A look for a file named `dotnet`, which there is none of on Windows.
if [ "${RUNNER_OS:-}" = Windows ]; then
  RUSTLYN_DOTNET=$(cygpath -w "$(command -v dotnet)")
  export RUSTLYN_DOTNET
fi

echo "| test file | passed | failed | ignored | |" > "$out/table.md"
echo "|---|---|---|---|---|" >> "$out/table.md"
run() { # name, crate, test, what else
  local name=$1 crate=$2 test=$3 log="$out/$1.log"
  cargo test -p "$crate" --test "$test" --no-fail-fast > "$log" 2>&1
  local code=$? line
  line=$(grep -a '^test result' "$log" | tail -1)
  if [ -z "$line" ]; then
    echo "| $name | | | | does not compile |" >> "$out/table.md"
  else
    echo "| $name | $(sed -E 's/.* ([0-9]+) passed; ([0-9]+) failed; ([0-9]+) ignored.*/\1 | \2 | \3/' <<< "$line") | exit $code |" >> "$out/table.md"
  fi
}
for crate in $crates; do
  name=$(basename "$crate")
  git cat-file -e "$a:$crate/tests" 2>/dev/null || continue
  for file in "$crate"/tests/*.rs; do
    [ -e "$file" ] || continue
    test=$(basename "$file" .rs)
    run "$name-$test" "$name" "$test"
  done
done
if [ "${RUNNER_OS:-}" != Windows ]; then
  export RUSTLYN_ROUNDTRIP=1
  run "roundtrip" rustlyn-emit against_references
  unset RUSTLYN_ROUNDTRIP
  crates/rustlyn-ffi/tests/run.sh > "$out/ffi.log" 2>&1
  echo "| C header, run.sh of A | | | | exit $? |" >> "$out/table.md"
fi
cat "$out/table.md"
[ -n "${GITHUB_STEP_SUMMARY:-}" ] && cat "$out/table.md" >> "$GITHUB_STEP_SUMMARY"
exit 0
