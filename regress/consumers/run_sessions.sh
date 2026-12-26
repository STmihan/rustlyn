#!/usr/bin/env bash
# B against C on some projects: run_sessions.sh DIST WORK OUT SEED PROJECT...
# "generators" is the solution of generators.py.
set -u
dist=$1 work=$2 out=$3 seed=$4
shift 4
here=$(cd "$(dirname "$0")" && pwd)
ext=""
[ "${RUNNER_OS:-}" = Windows ] && ext=.exe
mkdir -p "$out" "$work"
failed=0
for project in "$@"; do
  pids=()
  for v in B C; do
    (
      host="$dist/genhost-$v/rustlyn-genhost$ext"
      if [ "$project" = generators ]; then
        python "$here/generators.py" --exe "$dist/$v/rustlyn-lsp$ext" --genhost "$host" --name $v \
          --work "$work/g-$v" --out "$out/$project-$v.json"
      else
        cd "$here" || exit 1
        python - "$project" "$work" "$v" <<'PY'
import pathlib, sys
import projects
name, work, version = sys.argv[1:]
source = pathlib.Path(work) / "fetched" / name
import time, os
lock = pathlib.Path(work) / f"{name}.lock"
try:
    os.close(os.open(lock, os.O_CREAT | os.O_EXCL))
    projects.fetch(name, pathlib.Path(work) / "fetched")
except FileExistsError:
    while not (source / ".git" / "fetched").exists():
        time.sleep(1)
projects.copy(name, source, pathlib.Path(work) / version / name)
PY
        python "$here/session.py" --exe "$dist/$v/rustlyn-lsp$ext" --name $v --project "$project" --seed "$seed" \
          --root "$work/$v/$project" --cache "$work/cache-$v" --out "$out/$project-$v.json"
      fi
    ) > "$out/$project-$v.txt" 2>&1 &
    pids+=($!)
  done
  wait "${pids[@]}"
  tail -n 5 "$out/$project-B.txt"
  tail -n 5 "$out/$project-C.txt"
  python "$here/compare.py" "$out/$project-B.json" "$out/$project-C.json" > "$out/$project.diff.txt" 2>&1 || failed=1
  grep -a "^===\|problems" "$out/$project.diff.txt"
  [ -n "${GITHUB_STEP_SUMMARY:-}" ] && grep -a "^===\|problems\|^   " "$out/$project.diff.txt" | cut -c1-400 | head -60 >> "$GITHUB_STEP_SUMMARY"
  rm -rf "$work/B/$project" "$work/C/$project" "$work/fetched/$project"
done
exit $failed
