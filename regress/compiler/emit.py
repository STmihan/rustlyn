#!/usr/bin/env python3
"""emit.py <adapter.py> <result.json> <label>=<build>[,threads]...

Run in the folder of a bundle. Compiles every response file of it with each build through the
adapter of the corpus, and writes what came out: the hash of the assembly, or the errors.
`threads` is what RUSTLYN_THREADS is set to. The assemblies stay in emit/<label>/.
"""
import concurrent.futures
import hashlib
import json
import os
import pathlib
import subprocess
import sys
import time

JOBS = 2
TIMEOUT_SECS = 900

adapter, result = os.path.abspath(sys.argv[1]), pathlib.Path(sys.argv[2])
builds = []
for argument in sys.argv[3:]:
    label, _, rest = argument.partition("=")
    root, _, threads = rest.partition(",")
    builds.append((label, os.path.abspath(root), threads))


def compile_one(response: pathlib.Path) -> tuple[str, dict]:
    name = response.relative_to("rsp").with_suffix("").as_posix()
    first, _, options = response.read_text(encoding="utf-8").partition("\n")
    row = {}
    for label, root, threads in builds:
        out = pathlib.Path("emit", label, name, first[1:] + ".dll")
        out.parent.mkdir(parents=True, exist_ok=True)
        given = out.with_suffix(".rsp")
        given.write_text(options + f'/out:"{out.as_posix()}"\n', encoding="utf-8", newline="\n")
        environment = dict(os.environ)
        if threads:
            environment["RUSTLYN_THREADS"] = threads
        started = time.monotonic()
        try:
            done = subprocess.run([sys.executable, adapter, root, f"@{given}"], capture_output=True, text=True,
                                  encoding="utf-8", errors="replace", timeout=TIMEOUT_SECS, env=environment)
            code, text = done.returncode, done.stdout + done.stderr
        except subprocess.TimeoutExpired:
            code, text = -1, "error: no answer"
        image = out.read_bytes() if out.exists() else b""
        errors = [line for line in text.splitlines() if "error" in line]
        row[label] = {
            "code": code, "bytes": len(image), "sha": hashlib.sha256(image).hexdigest() if image else "",
            "errors": len(errors), "first": errors[:20], "seconds": round(time.monotonic() - started, 2),
        }
        # What it says of the files, errors and warnings, has to be the same as well.
        dump = out.with_suffix(".bind.txt")
        if dump.exists():
            row[label]["said"] = hashlib.sha256(dump.read_bytes().replace(b"\r\n", b"\n")).hexdigest()
    return name, row


rows = {}
with concurrent.futures.ThreadPoolExecutor(JOBS) as pool:
    for name, row in pool.map(compile_one, sorted(pathlib.Path("rsp").rglob("*.rsp"))):
        rows[name] = row
        states = {label: (entry["sha"][:12] or "none") + ("" if entry["code"] == 0 else "!") for label, entry in row.items()}
        same = len({entry["sha"] for label, entry in row.items() if label != "A"}) == 1
        print("  " if same else "! ", name, *(f"{label}:{state}" for label, state in states.items()), flush=True)
result.write_text(json.dumps(rows, indent=1), encoding="utf-8")
