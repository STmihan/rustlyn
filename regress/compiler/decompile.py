#!/usr/bin/env python3
"""decompile.py <net> <builds> <result folder> [<shard> <shards>]

Run in the folder of a bundle. Decompiles every assembly of this .NET, and of the corpus as csc and
as C made it, with A, B and C. B and C have to write the same text. The texts of A and C are compiled
again by csc: what worked with A has to work with C. The ten largest are timed at the end.
"""
import collections
import concurrent.futures
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import time

JOBS = 4
TIMEOUT_SECS = 300
TIMES = 5
LARGEST = 10

net, builds, result = sys.argv[1], pathlib.Path(sys.argv[2]).resolve(), pathlib.Path(sys.argv[3])
shard, shards = (int(sys.argv[4]), int(sys.argv[5])) if len(sys.argv) > 4 else (0, 1)
result.mkdir(parents=True, exist_ok=True)
HOME = pathlib.Path(os.environ["DOTNET"]).parent
FRAMEWORK = pathlib.Path("refs/framework").resolve()
SDK = sorted((HOME / "sdk").glob(f"{net}.*"), key=lambda path: [int(n) for n in re.findall(r"\d+", path.name)])[-1]
CSC = [os.environ["DOTNET"], str(SDK / "Roslyn/bincore/csc.dll")]


def tool(version: str) -> str:
    return str(builds / version / "target/release/decompile")


def merged(name: str, paths: list[pathlib.Path]) -> pathlib.Path:
    """A folder of references: the framework's and these."""
    folder = pathlib.Path("merged", name)
    folder.mkdir(parents=True, exist_ok=True)
    for path in [*FRAMEWORK.glob("*.dll"), *paths]:
        link = folder / path.name
        if not link.exists():
            try:
                link.symlink_to(path.resolve())
            except OSError:
                shutil.copyfile(path, link)
    return folder


def inputs() -> list[tuple[str, pathlib.Path, pathlib.Path, bool]]:
    """Name, assembly, references, and whether to compile it again."""
    found = [(f"framework/{path.stem}", path, FRAMEWORK, True) for path in sorted(FRAMEWORK.glob("*.dll"))]
    asp = sorted((HOME / "shared/Microsoft.AspNetCore.App").glob(f"{net}.*"))
    if asp:
        own = sorted(asp[-1].glob("Microsoft.*.dll")) + sorted(asp[-1].glob("System.*.dll"))
        folder = merged("aspnet", own)
        found += [(f"aspnet/{path.stem}", path, folder, False) for path in own]
    for made in ("csc", "emit/C"):
        for path in sorted(pathlib.Path(made).rglob("*.dll")):
            identity = path.parent.relative_to(made).as_posix()
            lines = pathlib.Path("rsp", identity + ".rsp").read_text(encoding="utf-8").splitlines()
            others = [pathlib.Path(line[4:-1]) for line in lines if line.startswith('/r:"') and "refs/framework/" not in line]
            folder = merged(identity.replace("/", "-"), others) if others else FRAMEWORK
            found.append((f"{made.replace('/', '-')}/{identity}", path, folder, True))
    return found


def decompile(version: str, assembly: pathlib.Path, references: pathlib.Path) -> tuple[int, bytes, str]:
    try:
        done = subprocess.run([tool(version), str(assembly), "--references", str(references)],
                              capture_output=True, timeout=TIMEOUT_SECS)
        return done.returncode, done.stdout, done.stderr.decode("utf-8", "replace")
    except subprocess.TimeoutExpired:
        return -1, b"", "no answer"


def compile_again(assembly: pathlib.Path, references: pathlib.Path, text: pathlib.Path) -> dict:
    out = text.with_suffix(".dll")
    lines = ["/nologo", "/nostdlib+", "/unsafe+", "/langversion:preview", "/warn:0", "/target:library", f'/out:"{out}"']
    lines += [f'/r:"{path}"' for path in sorted(references.glob("*.dll")) if path.name != assembly.name]
    response = text.with_suffix(".rsp")
    response.write_text("\n".join([*lines, f'"{text}"']), encoding="utf-8")
    try:
        done = subprocess.run([*CSC, "/noconfig", f"@{response}"], capture_output=True, text=True,
                              encoding="utf-8", errors="replace", timeout=TIMEOUT_SECS)
    except subprocess.TimeoutExpired:
        return {"ok": False, "errors": -1, "codes": {}, "first": ["no answer"]}
    errors = [line for line in done.stdout.splitlines() if ": error " in line or line.startswith("error")]
    codes = collections.Counter(match.group(1) for match in map(re.compile(r"error (\w+)").search, errors) if match)
    out.unlink(missing_ok=True)
    return {"ok": done.returncode == 0, "errors": len(errors), "codes": dict(codes.most_common(12)), "first": errors[:12]}


def one(entry: tuple[str, pathlib.Path, pathlib.Path, bool]) -> tuple[str, dict]:
    name, assembly, references, again = entry
    row: dict = {"bytes": assembly.stat().st_size}
    texts = {}
    folder = pathlib.Path("texts", name)
    folder.mkdir(parents=True, exist_ok=True)
    for version in "ABC":
        code, text, err = decompile(version, assembly, references)
        texts[version] = text
        row[version] = {"code": code, "chars": len(text), "err": err[-400:]}
        (folder / f"{version}.cs").write_bytes(text)
    row["same"] = texts["B"] == texts["C"] and row["B"]["code"] == row["C"]["code"]
    kept = not row["same"]
    if again and row["C"]["code"] == 0:
        row["C"] |= compile_again(assembly, references, folder / "C.cs")
        if row["A"]["code"] == 0:
            row["A"] |= row["C"] if texts["A"] == texts["C"] else compile_again(assembly, references, folder / "A.cs")
            kept = kept or (row["A"]["ok"] and not row["C"]["ok"]) or 0 <= row["A"]["errors"] < row["C"]["errors"]
    if kept:
        for version in "ABC":
            place = result / "kept" / name / f"{version}.cs"
            place.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(folder / f"{version}.cs", place)
    shutil.rmtree(folder)
    return name, row


def timed(version: str, assembly: pathlib.Path, references: pathlib.Path) -> tuple[float, int]:
    """Seconds and the peak of memory in MB, from `time`."""
    command = ["/usr/bin/time", "-f", "%e %M", tool(version), str(assembly), "--references", str(references)]
    done = subprocess.run(command, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
    seconds, kilobytes = done.stderr.strip().splitlines()[-1].split()
    return float(seconds), int(kilobytes) // 1024


everything = inputs()
rows = {}
with concurrent.futures.ThreadPoolExecutor(JOBS) as pool:
    # The large ones are spread evenly.
    for name, row in pool.map(one, sorted(everything, key=lambda entry: -entry[1].stat().st_size)[shard::shards]):
        rows[name] = row
        a, c = row["A"], row["C"]
        note = [] if row["same"] else ["B AND C DIFFER"]
        if a.get("ok") and not c.get("ok"):
            note.append("LOST")
        if c.get("ok") and not a.get("ok"):
            note.append("gained")
        print(name, "A", a["code"], a.get("errors", "-"), "C", c["code"], c.get("errors", "-"), *note, flush=True)

times = []
# One version of .NET is enough to time.
if net != "10" or shard or not pathlib.Path("/usr/bin/time").exists():
    TIMES = 0
largest = sorted(everything, key=lambda entry: -entry[1].stat().st_size)
seen = set()
for name, assembly, references, _ in largest:
    if assembly.name in seen or len(seen) == LARGEST or not TIMES:
        continue
    seen.add(assembly.name)
    taken = {version: [] for version in "ABC"}
    for turn in range(TIMES):
        for version in ("ABC", "BCA", "CAB")[turn % 3]:
            taken[version].append(timed(version, assembly, references))
    times.append({"name": name, "bytes": assembly.stat().st_size, "times": taken})
    print(name, {version: (sorted(t for t, _ in runs)[TIMES // 2], max(m for _, m in runs)) for version, runs in taken.items()}, flush=True)

(result / "rows.json").write_text(json.dumps({"rows": rows, "times": times}, indent=1), encoding="utf-8")
compiled = [row for row in rows.values() if "ok" in row["C"]]
print(f"{len(rows)} assemblies; B and C differ on {sum(not row['same'] for row in rows.values())}")
for version in "AC":
    print(version, sum(bool(row[version].get("ok")) for row in compiled), "of", len(compiled), "compile again")
print("lost:", [name for name, row in rows.items() if row["A"].get("ok") and not row["C"].get("ok")])
