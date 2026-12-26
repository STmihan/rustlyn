"""Defects planted by hand: every kind of check here has to catch the one made for it.

Each line says CAUGHT or MISSED. Needs LAB as scenarios.py does.
"""
import os
import re
import shutil
import subprocess
import sys

import scenarios
from generated import missing
from lab import LAB, Server, field, fresh, lab, remove, tool

missed = 0


def caught(name, ok, detail):
    global missed
    missed += not ok
    print(f"{'CAUGHT' if ok else 'MISSED'} {name}: {detail}"[:900].replace("\n", " "), flush=True)


def changed(path, old, new):
    """A snapshot with a text of the same length in place of another, wherever it is."""
    data = path.read_bytes()
    assert old in data and len(old) == len(new)
    path.write_bytes(data.replace(old, new))


def main():
    root = LAB / "t" / "planted"
    remove(root)
    lab("C", "project", root, "sdk", 1)
    cache = fresh("planted-cache")
    good = lab("C", "make", root, cache)

    # 1. `check` and its digest: the text of a file in the snapshot is another.
    twisted = fresh("planted-twisted")
    shutil.copytree(cache, twisted, dirs_exist_ok=True)
    changed(twisted / "compilation.bin", b"Missing0", b"Strange0")
    answer = lab("C", "check", root, twisted)
    caught("digest of the answers", field(answer, "unchanged") == "true" and field(answer, "digest") != field(good, "digest"), f"{good} | {answer}")

    # 2. The damage: a run of cases must count that very change as wrong. The same
    # snapshot is made the pristine one, and every case then differs from the sources.
    out = LAB / "t" / "planted.jsonl"
    lab("C", "fuzz", root, twisted, fresh("planted-work"), out, "compilation", 1, 63)
    rows = [line for line in out.read_text().splitlines() if '"loaded":true' in line]
    caught("the damages", bool(rows) and all('"wrong"' in line for line in rows), f"{len(rows)} taken, {sum('wrong' in line for line in rows)} of them counted as wrong")

    # 3. The outlines: a name in them is another.
    changed(twisted / "outlines.bin", b"Square0", b"Sphere0")
    answer = lab("C", "check", root, twisted)
    first = lab("C", "check", root, cache)
    caught("digest of the index", field(answer, "index") != field(first, "index"), f"{first} | {answer}")

    # 4. The race: somebody puts the twisted snapshot in the shared folder.
    shared = fresh("planted-shared")
    child = subprocess.Popen([tool("C"), "race", str(root), str(shared), "12", "0"], stdout=subprocess.PIPE, text=True, encoding="utf-8", errors="replace")
    while child.poll() is None:
        try:
            shutil.copy(twisted / "compilation.bin", shared / "planted.tmp")
            os.replace(shared / "planted.tmp", shared / "compilation.bin")
        except OSError:
            pass
    said = child.communicate()[0]
    caught("the race", child.returncode == 1 and "WRONG" in said, said[-300:])

    # 5. The questions to the server: the file it is asked about declares something else.
    small = scenarios.small(fresh("planted-small"))
    text = (small / "Pawn.cs").read_text()
    scenarios.put(small / "Pawn.cs", "\n" + text)
    server = Server("C", small, fresh("planted-base"))
    server.ready()
    ok, detail = scenarios.asks(server, small)
    server.stop()
    caught("the three questions to the server", not ok, detail)

    # 6. The generated code: the words of the errors decide what is there.
    errors = "".join(f"'{one}' does not contain a definition for 'Has{at}' " for one, at in (("Foo", 1), ("Foo", 3), ("Foo", 4), ("Bar", 2), ("Bar", 3), ("Bar", 4)))
    caught("the reading of errors about generated code", missing(errors) == "Foo=2 Bar=1" and missing("") == "Foo=1,2,3,4 Bar=1,2,3,4", f"{missing(errors)} | {missing('')}")

    # 7. git status: a file nobody ignores.
    scenarios.git(small, "init", "-q")
    seen = scenarios.git(small, "status", "--porcelain", "--untracked-files=all")
    caught("git status", bool(re.search("Pawn.cs", seen)) and "obj/.rustlyn" not in seen, seen)


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    main()
    print(f"== missed {missed}")
    sys.exit(bool(missed))
