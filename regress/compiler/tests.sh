#!/bin/bash
# tests.sh <release|one-thread|repeat-N>: the tests of the checkout it runs in, in one way.
mkdir -p test-logs
run() { # run <log> <cargo test arguments>...
  local log=test-logs/$1.txt started=$SECONDS; shift
  cargo test --all-features --no-fail-fast "$@" > $log 2>&1
  local code=$?
  echo "$log: exit $code, $((SECONDS - started)) s," \
    "$(grep '^test result:' $log | awk '{ p += $4; f += $6; i += $8 } END { print p " passed, " f " failed, " i " ignored" }')"
  grep -E '^test .* FAILED$|^error' $log | sort -u
  # What the failed ones said.
  sed -n '/^failures:$/,/^failures:$/p' $log | head -200
}
case $1 in
  release) run release --release ;;
  one-thread) RUSTLYN_THREADS=1 run one-thread; RUSTLYN_THREADS=1 run one-thread-release --release ;;
  repeat-*) for turn in 1 2 3 4 5; do run $1-$turn; done ;;
esac
exit 0
