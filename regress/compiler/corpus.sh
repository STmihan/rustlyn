#!/bin/bash
# corpus.sh <net>: the corpus with A, in every profile, and what csc was given as a bundle.
# With C as well in `release`, which the workflow of the corpus runs for .NET 10 alone.
. regress/compiler/common.sh
net=$1
cd corpus
mkdir -p kept
if [ "$net" -ge 10 ]; then python3 setup.py; else python3 setup.py --skip-large; fi
run() { # run <version> <profile>
  echo "=== $1 $2"
  python3 corpus.py run --net $net --profile $2 --all --jobs 2 -- python3 adapters/rustlyn.py "$ROOT/bin/$1"
  cp reports/latest.json kept/$1-$2.json
  # What the compiler and the programs said.
  (cd out/net$net/$2 && find . -path '*/compiler/*' \( -name '*.log' -o -name verify.txt -o -name output.txt \) \
    | tar -czf $ROOT/corpus/kept/$1-$2-logs.tar.gz -T -)
  (cd out/net$net/$2 && find . -path '*/csc/*' \( -name verify.txt -o -name output.txt \) \
    | tar -czf $ROOT/corpus/kept/csc-$2-logs.tar.gz -T -)
}
for profile in modern unity release; do run A $profile; done
if [ "$net" != 10 ]; then run C release; fi
cd "$ROOT"
python3 regress/compiler/bundle.py corpus bundle $net
tar -czf bundle.tar.gz -C bundle .
ls -l bundle.tar.gz
