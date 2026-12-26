#!/usr/bin/env python3
"""roundtrip.py <tests> <builds> <framework> <result.json> <shard> <shards>

The CompileAndVerify programs that work with C, read back by the decompiler, compiled again and run:
A's text with A's compiler, C's text with C's, and A's text with C's, which tells the decompiler from
the compiler. Programs with libraries of their own are left out.
"""
import concurrent.futures
import json
import os
import pathlib
import shutil
import subprocess
import sys

JOBS = 4
BUILD_SECS, RUN_SECS = 60, 20

tests, builds, framework = (pathlib.Path(argument).resolve() for argument in sys.argv[1:4])
result, shard, shards = pathlib.Path(sys.argv[4]), int(sys.argv[5]), int(sys.argv[6])
DOTNET = os.environ["DOTNET"]
VERSION = framework.name
MAJOR = VERSION.split(".")[0]
DEFINES = f"NET;NETCOREAPP;NET{MAJOR}_0"
CONFIG = json.dumps({"runtimeOptions": {"tfm": f"net{MAJOR}.0", "framework": {"name": "Microsoft.NETCore.App", "version": VERSION}}})


def run(command: list, timeout: int) -> tuple[int, str]:
    try:
        done = subprocess.run([str(part) for part in command], capture_output=True, stdin=subprocess.DEVNULL, timeout=timeout)
        return done.returncode, (done.stdout + done.stderr).decode("utf-8", "replace")
    except subprocess.TimeoutExpired:
        return 124, "no answer"
    except ValueError as error:  # A test may have a zero byte in its options.
        return 125, str(error)


def lines_of(path: pathlib.Path) -> list[str]:
    return path.read_text(encoding="utf-8").splitlines() if path.exists() else []


def build(version: str, source: pathlib.Path, out: pathlib.Path, options: list[str]) -> tuple[int, str]:
    tool = builds / version / "target/release/examples/build"
    return run([tool, source, out, "--references", framework, "--define", DEFINES, *options], BUILD_SECS)


def works(name: str, assembly: pathlib.Path) -> tuple[bool, str]:
    """Whether a program prints what its test expects, compared as tools/cav/run.sh does."""
    assembly.with_suffix(".runtimeconfig.json").write_text(CONFIG, encoding="utf-8")
    code, text = run([DOTNET, assembly, *lines_of(tests / f"{name}.args")], RUN_SECS)
    wanted = tests / f"{name}.exitcode"
    if wanted.exists() and str(code) != wanted.read_text(encoding="utf-8").strip():
        return False, f"exit code {code}\n{text}"
    expected = (tests / f"{name}.expected").read_text(encoding="utf-8")
    return text.split() == expected.split(), text


def one(name: str) -> tuple[str, dict]:
    folder = pathlib.Path("work", name)
    shutil.rmtree(folder, ignore_errors=True)
    folder.mkdir(parents=True)
    options = lines_of(tests / f"{name}.options")
    part = 1
    given = list(options)
    while (tests / f"{name}.part{part}.cs").exists():
        given += ["--source", str(tests / f"{name}.part{part}.cs")]
        part += 1
    if "--langversion" not in given:
        given += ["--langversion", "preview"]
    row: dict = {}
    try:
        code, _ = build("C", tests / f"{name}.cs", folder / "first", given)
        assembly = folder / "first" / f"{name}.dll"
        if code != 0 or not assembly.exists() or not works(name, assembly)[0]:
            return name, {"first": False}
        row["first"] = True
        again = ["--langversion", "preview", "--unsafe"]
        if "--main" in options:
            again += ["--main", options[options.index("--main") + 1]]
        texts = {}
        for version in "AC":
            code, text = run([builds / version / "target/release/decompile", assembly, "--references", framework], BUILD_SECS)
            source = folder / f"text{version}" / f"{name}.cs"
            source.parent.mkdir()
            source.write_text(text, encoding="utf-8")
            texts[version] = source if code == 0 else None
        for label, text, compiler in (("A", "A", "A"), ("C", "C", "C"), ("AC", "A", "C")):
            if texts[text] is None:
                row[label], row[label + "-why"] = "decompile", ""
                continue
            out = folder / f"again{label}"
            code, log = build(compiler, texts[text], out, again)
            if code != 0:
                row[label], row[label + "-why"] = "compile", log[-600:]
                continue
            good, printed = works(name, out / f"{name}.dll")
            row[label] = "pass" if good else "output"
            if not good:
                row[label + "-why"] = printed[-600:]
        if row["A"] == "pass" and row["C"] != "pass":
            kept = result.parent / "lost" / name
            kept.mkdir(parents=True, exist_ok=True)
            for version in "AC":
                if texts[version]:
                    shutil.copyfile(texts[version], kept / f"{version}.cs")
        return name, row
    finally:
        shutil.rmtree(folder, ignore_errors=True)


names = sorted(path.stem for path in tests.glob("*.expected"))
names = [name for name in names if (tests / f"{name}.cs").exists()
         and not (tests / f"{name}.ref0.cs").exists() and not (tests / f"{name}.ref0.il").exists()][shard::shards]
result.parent.mkdir(parents=True, exist_ok=True)
rows = {}
with concurrent.futures.ThreadPoolExecutor(JOBS) as pool:
    for name, row in pool.map(one, names):
        rows[name] = row
        if len(rows) % 200 == 0:
            print(len(rows), "of", len(names), flush=True)
result.write_text(json.dumps(rows, indent=1), encoding="utf-8")
read = [row for row in rows.values() if row["first"]]
print(f"{len(names)} programs, {len(read)} work to begin with")
for label in ("A", "C", "AC"):
    print(label, sum(row[label] == "pass" for row in read))
print("lost:", *(name for name, row in rows.items() if row.get("A") == "pass" and row["C"] != "pass"))
