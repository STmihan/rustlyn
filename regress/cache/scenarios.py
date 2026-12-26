"""Scenarios around the files Rustlyn keeps: python scenarios.py <name>... (all without a name).

Needs LAB with bin-B, bin-C (rustlyn-lsp, cachelab), bin-A (cachelab), and writes to LAB/t.
"""
import ctypes
import os
import pathlib
import random
import re
import shutil
import stat
import subprocess
import sys
import time
import urllib.parse

from lab import LAB, WINDOWS, Server, field, finish, fresh, lab, remove, say, uri

SDK = """<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup><TargetFramework>net8.0</TargetFramework></PropertyGroup>
</Project>
"""


def put(path, text, encoding="utf-8", newline=""):
    path = pathlib.Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    if isinstance(text, bytes):
        path.write_bytes(text)
    else:
        with open(path, "w", encoding=encoding, newline=newline) as out:
            out.write(text)
    return path


def small(root, project=SDK):
    """Two files: one declares, the other uses, with one error in it."""
    put(root / "App.csproj", project)
    put(root / "Pawn.cs", "namespace Game;\npublic class Pawn\n{\n    public int Health = 3;\n    public void Hurt(int by) { Health -= by; }\n}\n")
    put(root / "Use.cs", "namespace Game;\npublic class Use\n{\n    public int Run()\n    {\n        var pawn = new Pawn();\n        pawn.Hurt(2);\n        return pawn.Health + Nothing;\n    }\n}\n")
    return root


def asks(server, root, expect_error=True):
    """Whether the three questions about `small` are answered right."""
    use = root / "Use.cs"
    text = use.read_text(encoding="utf-8")
    server.open(use, text)
    found = server.ask("definition", use, server.at(text, "Hurt"))
    hover = server.ask("hover", use, server.at(text, "Health"))
    wrong = server.diagnostics(use)
    place = str(found)
    ok = "Pawn.cs" in place and "'line': 4" in place and "Health" in str(hover) and any("CS0103" in one for one in wrong if isinstance(one, str)) and len(wrong) == 1
    return ok, f"definition={place[:160]} hover={str(hover)[:90]} diagnostics={wrong}"


def git(root, *args):
    return subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "core.autocrlf=false", *args], cwd=root, capture_output=True, text=True).stdout.strip()


def listing(path):
    path = pathlib.Path(path)
    return sorted(str(p.relative_to(path)).replace("\\", "/") for p in path.rglob("*") if p.is_file()) if path.exists() else []


# --- 3.1, 3.5: the place


def place():
    base = fresh("place-base")
    root = small(fresh("place"))
    put(root / ".gitignore", "bin/\n")
    git(root, "init", "-q")
    git(root, "add", "App.csproj", "Pawn.cs", "Use.cs", ".gitignore")
    git(root, "commit", "-qm", "one")
    caches = base / "rustlyn" / "cache" if WINDOWS else base / "rustlyn"
    # A server of before keeps it outside; so does another project's.
    other = small(fresh("place-other"))
    for one in (root, other):
        old = Server("B", one, base)
        ready = old.ready()
        old.saved(30)
        old.stop()
    before = sorted(p.name for p in caches.iterdir())
    put(caches / "somebody.txt", "not Rustlyn's")
    put(caches / "assemblies" / "kept", "shared")
    say("3.1", "B keeps its cache outside", bool(ready) and len(before) >= 2, f"{before}")
    server = Server("C", root, base)
    ready = server.ready()
    ok, detail = asks(server, root)
    server.saved(30)
    left = server.stop()
    say("3.1", "C beside the cache of B, old place", ok and "loaded warm" not in ready, f"{ready} | {detail} | exit {left}")
    time.sleep(1)
    after = sorted(p.name for p in caches.iterdir())
    gone = set(before) - set(after)
    say("3.5", "only this project's old folder goes", len(gone) == 1 and (caches / "assemblies" / "kept").exists() and (caches / "somebody.txt").exists(), f"gone {gone}, left {after}")
    home = root / "obj" / ".rustlyn"
    say("3.5", "the new place", (home / "compilation.bin").exists() and (home / "outlines.bin").exists() and (home / ".gitignore").read_text() == "*\n", f"{listing(home)}")
    say("3.5", "git status is clean", git(root, "status", "--porcelain", "--untracked-files=all") == "", git(root, "status", "--porcelain", "--untracked-files=all") or "clean")
    server = Server("C", root, base)
    ready = server.ready()
    ok, detail = asks(server, root)
    server.stop()
    say("3.5", "the second start is from the cache", ok and "loaded warm" in ready, f"{ready} | {detail}")
    # B on a cache of C, in the place of C, and C on what B left there.
    for version in "BCBC":
        server = Server(version, root, base, "--cache-dir", home)
        ready = server.ready()
        ok, detail = asks(server, root)
        server.saved(30)
        server.stop()
        say("3.1", f"{version} on the cache of the other in the new place", ok and "loaded warm" not in str(ready), f"{ready} | {detail}")
    # The folder is deleted under a server that runs, and before a start.
    server = Server("C", root, base)
    server.ready()
    remove(home)
    text = (root / "Pawn.cs").read_text()
    put(root / "Pawn.cs", text + "// more\n")
    since = len(server.log)
    server.save(root / "Pawn.cs")
    saved = server.saved(30, since)
    server.stop()
    status = git(root, "status", "--porcelain", "--untracked-files=all")
    say("3.5", "the folder deleted under a running server is made again", saved is not None and (home / "compilation.bin").exists(), f"{saved} {listing(home)}")
    say("3.5", "and is still kept out of git", ".rustlyn" not in status, f"status: {status!r}")


def options():
    base = fresh("options-base")
    root = small(fresh("options"))
    elsewhere = LAB / "t" / "options-cache"
    remove(elsewhere)
    server = Server("C", root, base, "--cache-dir", elsewhere)
    server.ready()
    ok, detail = asks(server, root)
    server.saved(30)
    server.stop()
    say("3.5", "--cache-dir", ok and (elsewhere / "compilation.bin").exists() and not (root / "obj" / ".rustlyn" / "compilation.bin").exists(), f"{listing(elsewhere)}; in the project: {listing(root)}")
    # Another project with the same --cache-dir: whose answers?
    other = fresh("options-other")
    put(other / "App.csproj", SDK)
    put(other / "Lone.cs", "public class Lone { public int One; public int Two() => One; }\n")
    server = Server("C", other, base, "--cache-dir", elsewhere)
    ready = server.ready()
    symbols = server.request("workspace/symbol", {"query": "Pawn"})
    text = server.open(other / "Lone.cs")
    found = server.ask("definition", other / "Lone.cs", server.at(text, "=> One", 3))
    say("3.5", "one --cache-dir for two projects", "loaded warm" not in str(ready), f"{ready} | symbols named Pawn: {str(symbols)[:200]} | {str(found)[:200]}")
    server.wait("verified", 20)
    found = server.ask("definition", other / "Lone.cs", server.at(text, "=> One", 3))
    say("3.5", "the same, once the files were looked at", "Lone.cs" in str(found), str(found)[:200])
    server.stop()


def copied():
    base = fresh("copied-base")
    root = small(fresh("copied"))
    server = Server("C", root, base)
    server.ready()
    server.saved(30)
    server.stop()
    # The project is copied with its cache, and the copy is changed.
    twin = LAB / "t" / "copied-twin"
    remove(twin)
    shutil.copytree(root, twin)
    put(twin / "Pawn.cs", "namespace Game;\n\n\n\npublic class Pawn\n{\n    public int Health = 3;\n    public void Hurt(int by) { Health -= by; }\n}\n")
    server = Server("C", twin, base)
    ready = server.ready()
    use = twin / "Use.cs"
    text = server.open(use)
    found = str(server.ask("definition", use, server.at(text, "Hurt")))
    symbols = str(server.request("workspace/symbol", {"query": "Pawn"}))
    wrong = server.diagnostics(use)
    say("3.5", "a project copied with its cache", "copied-twin" in found or found in ("None", "[]"), f"{ready} | definition {found[:200]} | symbols {symbols[:200]} | diagnostics {wrong}")
    server.wait("verified", 20)
    found = str(server.ask("definition", use, server.at(text, "Hurt")))
    say("3.5", "the same, once the files were looked at", "copied-twin" in found and "'line': 7" in found, f"{found[:200]} {server.diagnostics(use)}")
    server.stop()


def nested():
    base = fresh("nested-base")
    top = fresh("nested")
    small(top / "src" / "One")
    small(top / "src" / "Two")
    git(top, "init", "-q")
    git(top, "add", "src")
    git(top, "commit", "-qm", "one")
    for root in (top, top / "src" / "One", top / "src" / "Two"):
        server = Server("C", root, base)
        server.ready()
        server.saved(30)
        ok = None
        if root != top:
            ok, detail = asks(server, root)
        else:
            text = server.open(top / "src" / "One" / "Use.cs")
            detail = str(server.ask("definition", top / "src" / "One" / "Use.cs", server.at(text, "Hurt")))
            ok = "One" in detail and "Two" not in detail
        server.stop()
        say("3.5", f"nested: {root.name}", ok, detail[:200])
    say("3.5", "nested: git status", git(top, "status", "--porcelain", "--untracked-files=all") == "", git(top, "status", "--porcelain", "--untracked-files=all") or "clean")
    # What the one above keeps must not be compiled by those below, nor the other way.
    server = Server("C", top, base)
    line = server.ready()
    verified = server.wait("verified", 20)
    server.stop()
    say("3.5", "nested: the caches below are not sources", "4 files" in str(verified) and "unchanged=true" in str(verified), f"{line} | {verified}")
    tree = LAB / "t" / "nested-tree"
    remove(tree)
    git(top, "worktree", "add", "-q", str(tree), "-b", "side")
    put(tree / "src" / "One" / "Pawn.cs", "namespace Game;\n\npublic class Pawn\n{\n    public int Health = 3;\n    public void Hurt(int by) { Health -= by; }\n}\n")
    server = Server("C", tree, base)
    ready = server.ready()
    use = tree / "src" / "One" / "Use.cs"
    text = server.open(use)
    found = str(server.ask("definition", use, server.at(text, "Hurt")))
    server.saved(30)
    server.stop()
    say("3.5", "a git worktree has a cache of its own", "nested-tree" in found and "'line': 5" in found and "loaded warm" not in ready, f"{ready} | {found[:200]}")
    changed = git(tree, "status", "--porcelain", "--untracked-files=all")
    say("3.5", "a git worktree: git status", changed == "M src/One/Pawn.cs", changed)


def sdk_build():
    """`obj/.rustlyn` must not get into a build by the SDK."""
    base = fresh("built-base")
    root = small(fresh("built"))
    put(root / "Use.cs", (root / "Use.cs").read_text().replace(" + Nothing", ""))
    server = Server("C", root, base)
    server.ready()
    server.saved(30)
    server.stop()
    put(root / "obj" / ".rustlyn" / "generated" / "App" / "Gen" / "Bad.g.cs", "this is not C#\n")
    for name, more in (("obj in its place", []), ("obj elsewhere", [f"-p:BaseIntermediateOutputPath={LAB.as_posix()}/t/built-obj/"])):
        for left in (root / "obj").iterdir():
            if left.name != ".rustlyn":
                remove(left) if left.is_dir() else left.unlink()
        remove(root / "bin")
        run = subprocess.run(["dotnet", "build", "-v", "q", "-p:OutputType=Library", *more], cwd=root, capture_output=True, text=True)
        say("3.5", f"a build by the SDK, {name}", run.returncode == 0, run.stdout[-300:].strip())


# --- 3.3


def locked_down():
    """A project nobody may write to: the cache goes outside."""
    base = fresh("read-base")
    root = small(fresh("read"))
    if WINDOWS:
        user = os.environ["USERNAME"]
        subprocess.run(["icacls", str(root), "/deny", f"{user}:(OI)(CI)(WD,AD,WEA,WA)"], capture_output=True)
    else:
        root.chmod(0o555)
    try:
        for start in ("first", "second"):
            server = Server("C", root, base)
            ready = server.ready()
            ok, detail = asks(server, root)
            server.saved(30)
            left = server.stop()
            warned = [line for line in server.log if "cannot write" in line]
            say("3.3", f"a read-only project, {start} start", ok and bool(warned) and left == 0 and ("loaded warm" in ready) == (start == "second"), f"{ready} | {warned[:1]} | {detail}")
        say("3.3", "a read-only project: where the cache is", any("compilation.bin" in one for one in listing(base)), f"{listing(base)}")
    finally:
        if WINDOWS:
            subprocess.run(["icacls", str(root), "/remove:d", user], capture_output=True)
        else:
            root.chmod(0o755)
    # Only the folder of the cache is closed, after it was made.
    root = small(fresh("read-cache"))
    server = Server("C", root, base)
    server.ready()
    server.saved(30)
    server.stop()
    home = root / "obj" / ".rustlyn"
    if WINDOWS:
        subprocess.run(["icacls", str(home), "/deny", f"{user}:(OI)(CI)(WD,AD,DC,DE)"], capture_output=True)
    else:
        home.chmod(0o555)
        (home / ".gitignore").chmod(0o444)
    try:
        put(root / "Pawn.cs", (root / "Pawn.cs").read_text().replace("{ Health -= by; }", "{ Health -= by + 0; }"))
        server = Server("C", root, base)
        ready = server.ready()
        ok, detail = asks(server, root)
        server.wait("failed to save|saved compilation", 15)
        left = server.stop()
        say("3.3", "a cache folder that cannot be written to", ok and left == 0, f"{ready} | {[l for l in server.log if 'WARN' in l.upper()][:3]} | {detail}")
    finally:
        if WINDOWS:
            subprocess.run(["icacls", str(home), "/remove:d", user], capture_output=True)
        else:
            home.chmod(0o755)


def held():
    """A cache file another program holds open, sharing less or more."""
    if not WINDOWS:
        return
    from ctypes import wintypes
    create = ctypes.windll.kernel32.CreateFileW
    create.restype = wintypes.HANDLE
    create.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, ctypes.c_void_p, wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE]
    root = LAB / "t" / "held"
    remove(root)
    lab("C", "project", root, "sdk", 2)
    good = field(lab("C", "make", root, LAB / "t" / "held-fresh"), "digest")
    for share, name in ((0, "nothing"), (1, "reading"), (3, "reading and writing"), (7, "everything")):
        for file in ("compilation.bin", "outlines.bin"):
            cache = fresh("held-cache")
            lab("C", "make", root, cache)
            handle = create(str(cache / file), 0x80000000, share, None, 3, 0, None)
            first = lab("C", "check", root, cache)
            made = lab("C", "make", root, cache)
            left = [one for one in listing(cache) if one.endswith(".partial")]
            ctypes.windll.kernel32.CloseHandle(handle)
            again = lab("C", "check", root, cache)
            ok = field(first, "digest") == good and field(again, "digest") == good
            say("3.3", f"{file} held, sharing {name}", ok, f"while: {first} | save: {made[-160:]} | partial: {left} | after: {again}".replace("\n", " "))


def held_for_a_moment():
    """A backup or a scanner has the snapshot open just when the server saves."""
    if not WINDOWS:
        return
    base = fresh("moment-base")
    root = small(fresh("moment"))
    server = Server("C", root, base)
    server.ready()
    server.saved(30)
    server.stop()
    snapshot = root / "obj" / ".rustlyn" / "compilation.bin"
    before = snapshot.read_bytes()
    put(root / "Pawn.cs", (root / "Pawn.cs").read_text() + "public class Later { }\n")
    server = Server("C", root, base)
    server.ready()
    # Python opens without sharing deletion, as many programs do.
    with open(snapshot, "rb"):
        failed = server.wait("failed to save|saved compilation", 30)
    since = len(server.log)
    retried = server.saved(15, since)
    left = server.stop()
    changed = snapshot.read_bytes() != before
    server = Server("C", root, base)
    ready = server.ready()
    verified = server.wait("verified", 20)
    server.stop()
    say("3.3", "the snapshot held for a moment is saved later", changed, f"{failed} | once it was let go: {retried} | exit {left} | next start: {ready} {verified}")


def killed():
    """The process dies in the middle of writing, again and again."""
    rounds = int(os.environ.get("KILLS", "200"))
    root = LAB / "t" / "killed"
    remove(root)
    lab("C", "project", root, "sdk", 3)
    cache = fresh("killed-cache")
    good = field(lab("C", "make", root, LAB / "t" / "killed-fresh"), "digest")
    chance = random.Random(3)
    bad, refused, during = [], 0, 0
    from lab import tool
    for at in range(rounds):
        child = subprocess.Popen([tool("C"), "saveloop", str(root), str(cache), "100"], stdout=subprocess.PIPE)
        child.stdout.readline()
        time.sleep(0.3 + chance.random() * 1.5)
        # As often as not, when a partial file is there.
        if at % 2:
            end = time.time() + 5
            while time.time() < end and not any(name.name.endswith(f"{child.pid}.partial") for name in cache.iterdir()):
                pass
        child.kill()
        child.wait()
        during += any(name.name.endswith(f"{child.pid}.partial") for name in cache.iterdir())
        if at % 5 == 0:
            answer = lab("C", "check", root, cache)
            if field(answer, "digest") != good:
                bad.append(answer)
    left = [name.name for name in cache.iterdir() if name.name.endswith(".partial")]
    size = sum((cache / name).stat().st_size for name in left)
    say("3.3", f"killed {rounds} times", not bad, f"{during} in the middle of a write; wrong answers: {bad[:2]}; {len(left)} partial files left, {size >> 10} KB")
    # A minute is how old a partial file is before the next save removes it.
    old = time.time() - 3600
    for name in ("compilation.99991.partial", "outlines.99992.partial", "generated-files.99993.partial"):
        put(cache / name, "half")
        left.append(name)
    for name in left:
        os.utime(cache / name, (old, old))
    (cache / "outlines.bin").unlink()
    lab("C", "make", root, cache)
    kinds = {}
    for name in cache.iterdir():
        if name.name.endswith(".partial"):
            kinds[name.name.split(".")[0]] = kinds.get(name.name.split(".")[0], 0) + 1
    say("3.3", "what is left of killed writes goes", not kinds, f"still there after a save an hour later: {kinds}")


def full():
    """No space left, at every size of the disk. `FULL` is a list of mounted folders."""
    root = LAB / "t" / "full"
    remove(root)
    lab("C", "project", root, "sdk", 3)
    good = field(lab("C", "make", root, LAB / "t" / "full-fresh"), "digest")
    for disk in filter(None, os.environ.get("FULL", "").split(";")):
        disk = pathlib.Path(disk)
        free = shutil.disk_usage(disk).free
        cache = disk / "cache"
        remove(cache)
        first = lab("C", "check", root, cache)
        second = lab("C", "check", root, cache)
        # A good snapshot is there, and then no room for the next one.
        third = lab("C", "make", root, cache)
        fourth = lab("C", "check", root, cache)
        ok = all(field(one, "digest") == good for one in (first, second, fourth))
        say("3.3", f"a disk with {free >> 10} KB free", ok, f"{first} | {second} | {third[-200:]} | {fourth} | {listing(disk)}".replace("\n", " "))
        base = fresh("full-base")
        project = small(disk / "project") if free > 200_000 else None
        if project:
            server = Server("C", project, base)
            ready = server.ready()
            ok, detail = asks(server, project)
            saved = server.wait("saved compilation|failed to save", 20)
            left = server.stop()
            say("3.3", f"the server on a disk with {free >> 10} KB", ok and left == 0, f"{ready} | {saved} | {listing(project)}")
            remove(project)
        remove(cache)


# --- 3.2 with the real server


def rename(server, root):
    """Renames `Hurt` in `zeros`, and says what the edits make of the file of calls."""
    text = (root / "Pawn.cs").read_text()
    answer = server.request("textDocument/rename", {"textDocument": {"uri": uri(root / "Pawn.cs")}, "position": server.at(text, "Hurt"), "newName": "Harm"}, 60)
    edits = []
    if isinstance(answer, dict):
        for where, some in (answer.get("changes") or {}).items():
            edits += some if where.endswith("Calls.cs") else []
        for one in answer.get("documentChanges") or []:
            if one.get("textDocument", {}).get("uri", "").endswith("Calls.cs"):
                edits += one["edits"]
    lines = (root / "Calls.cs").read_text().split("\n")
    for one in sorted(edits, key=lambda one: (one["range"]["start"]["line"], one["range"]["start"]["character"]), reverse=True):
        line, start, end = one["range"]["start"]["line"], one["range"]["start"]["character"], one["range"]["end"]["character"]
        lines[line] = lines[line][:start] + one["newText"] + lines[line][end:]
    right = sum("pawn.Harm(" in line for line in lines)
    missed = sum("pawn.Hurt(" in line for line in lines)
    return f"{right} calls right, {missed} missed, {300 - right - missed} spoiled, such as {next((line.strip() for line in lines if 'void Call' in line and 'pawn.Harm(' not in line and 'pawn.Hurt(' not in line), None)!r}"


def zeros():
    """A page of zeros in the text of a file: what a power cut leaves of a file that was renamed before it was on the disk."""
    root = fresh("zeros")
    put(root / "App.csproj", SDK)
    put(root / "Pawn.cs", "public class Pawn { public void Hurt(int by) { } }\n")
    calls = "".join(f"    public void Call{at}(Pawn pawn) {{ pawn.Hurt({at}); }} // call number {at} of the long file\n" for at in range(300))
    put(root / "Calls.cs", "public class Calls\n{\n" + calls + "}\n")
    good = root / "obj" / ".rustlyn" / "compilation.bin"
    for version in "CB":
        base = fresh("zeros-base")
        home = root / "obj" / ".rustlyn"
        remove(home)
        cached = ["--cache-dir", str(home)] if version == "B" else []

        def count(server):
            text = server.open(root / "Pawn.cs")
            found = server.ask("references", root / "Pawn.cs", server.at(text, "Hurt"), 60, context={"includeDeclaration": False})
            return len(found) if isinstance(found, list) else found

        server = Server(version, root, base, *cached)
        server.ready()
        server.saved(30)
        right = count(server)
        server.stop()
        bytes_ = bytearray(good.read_bytes())
        at = bytes_.rindex(b"public class Calls\n") + 100
        page = (at // 4096 + 1) * 4096
        bytes_[page:page + 4096] = bytes(4096)
        good.write_bytes(bytes_)
        server = Server(version, root, base, *cached)
        ready = server.ready()
        early = count(server)
        verified = server.wait("verified", 20)
        late = count(server)
        put(root / "Extra.cs", "public class Extra { public int More; }\n")
        since = len(server.log)
        server.watched((root / "Extra.cs", 1))
        edited = server.wait("(?i)compile", 20, since)
        server.saved(20, since)
        third = count(server)
        server.stop()
        server = Server(version, root, base, *cached)
        again = server.ready()
        server.wait("verified", 20)
        fourth = count(server)
        renamed = rename(server, root)
        server.stop()
        (root / "Extra.cs").unlink()
        say("3.2", f"{version}: a page of zeros in the text of a file", early == late == third == fourth == right, f"{right} uses; after the damage {early} ({ready}); after the files were checked {late} ({verified}); after an edit {third} ({edited}); after a restart {fourth} ({again}); renamed: {renamed}")


# --- 3.7


def paths():
    base = fresh("paths-base")
    names = {
        "spaces": "a folder with  spaces",
        "cyrillic": "Проект Ёлка",
        "signs": "a#b%20c&d+e;f'g",
        "emoji": "игра🎮",
        "long": "/".join(["long" + "x" * 46] * 6),
    }
    for name, folder in names.items():
        top = fresh("paths")
        root = pathlib.Path(("\\\\?\\" if WINDOWS and name == "long" else "") + str(top / folder)) if name == "long" else top / folder
        try:
            small(root)
        except OSError as error:
            say("3.7", f"path: {name}", None, f"could not make it: {error}")
            continue
        plain = top / folder
        for start in ("cold", "warm"):
            server = Server("C", root, base, init_root=uri(plain))
            ready = server.ready()
            use = plain / "Use.cs"
            text = (root / "Use.cs").read_text()
            server.open(use, text)
            found = server.ask("definition", use, server.at(text, "Hurt"))
            wrong = server.diagnostics(use)
            verified = server.wait("verified", 15) if start == "warm" else server.saved(30)
            left = server.stop()
            target = found[0] if isinstance(found, list) and found else found
            where = str((target or {}).get("uri") or (target or {}).get("targetUri")) if isinstance(target, dict) else str(target)
            same = urllib.parse.unquote(where).lower() == urllib.parse.unquote(uri(plain / "Pawn.cs")).lower()
            ok = same and len(wrong) == 1 and "CS0103" in wrong[0] and left == 0 and (start == "cold" or ("loaded warm" in str(ready) and "unchanged=true" in str(verified)))
            say("3.7", f"path: {name}, {start} ({len(str(plain))} characters)", ok, f"{ready} | {where} | {wrong} | {verified} | exit {left}")
    # Another spelling of the same folder.
    root = small(fresh("Spelling"))
    link = LAB / "t" / "spelling-link"
    if os.path.lexists(link):
        os.rmdir(link) if WINDOWS else os.unlink(link)
    if WINDOWS:
        subprocess.run(["cmd", "/c", "mklink", "/J", str(link), str(root)], capture_output=True)
    else:
        os.symlink(root, link)
    spellings = [("as it is", root), ("through a link", link)]
    drive = None
    if WINDOWS:
        spellings.append(("another case", pathlib.Path(str(root).upper())))
        drive = next((letter for letter in "RQYXW" if not os.path.exists(letter + ":\\")), None)
        if drive:
            subprocess.run(["subst", drive + ":", str(root.parent)], capture_output=True)
            spellings.append(("a subst drive", pathlib.Path(drive + ":\\") / root.name))
    try:
        for name, spelled, version in [(*one, version) for version in "BCC" for one in spellings]:
            server = Server(version, spelled, base)
            ready = server.ready()
            ok, detail = asks(server, spelled)
            verified = server.wait("verified", 15) if "loaded warm" in str(ready) else server.saved(30)
            again, _ = asks(server, spelled)
            server.stop()
            say("3.7", f"{version}, spelling: {name}", ok and again, f"{ready} | {verified} | {detail}")
    finally:
        if drive:
            subprocess.run(["subst", drive + ":", "/d"], capture_output=True)
        os.rmdir(link) if WINDOWS else os.unlink(link)
    # A folder of sources that is a link inside the project.
    root = small(fresh("linked"))
    shared = fresh("linked-shared")
    put(shared / "Extra.cs", "namespace Game;\npublic class Extra { public int Value; }\n")
    inside = root / "Shared"
    if WINDOWS:
        subprocess.run(["cmd", "/c", "mklink", "/J", str(inside), str(shared)], capture_output=True)
    else:
        os.symlink(shared, inside)
    put(root / "Use.cs", (root / "Use.cs").read_text().replace("Nothing", "new Extra().Value"))
    found = {}
    for version in "BC":
        server = Server(version, root, base)
        server.ready()
        server.open(root / "Use.cs")
        found[version] = server.diagnostics(root / "Use.cs")
        server.stop()
    os.rmdir(inside) if WINDOWS else os.unlink(inside)
    say("3.7", "a linked folder of sources inside the project", found["B"] == found["C"], f"errors in what uses it: {found}")


def texts():
    """Files as they come: the answers of each version, and of a warm start."""
    line = "public class {0} {{ public string Name = \"имя é\"; public int Get() => Missing{0}; }}\n"
    files = {
        "Bom.cs": b"\xef\xbb\xbf" + line.format("Bom").encode(),
        "Crlf.cs": ("// one\r\n" * 5 + line.format("Crlf")).encode(),
        "Mixed.cs": ("// one\r\n// two\n// three\r// four // five\u0085" + "\r\n" + line.format("Mixed")).encode(),
        "Cp1251.cs": "public class Cp { public string Name = \"имя\"; public int Get() => MissingCp; }\n".encode("cp1251"),
        "Utf16.cs": b"\xff\xfe" + line.format("Utf16").encode("utf-16-le"),
        "Utf16be.cs": b"\xfe\xff" + line.format("Utf16be").encode("utf-16-be"),
        "Empty.cs": b"",
        "OnlyBom.cs": b"\xef\xbb\xbf",
        "Nul.cs": b"public class Nul { \x00 public int Get() => MissingNul; }\n",
        "NoEnd.cs": b"public class NoEnd { public int Get() => MissingNoEnd; } // no end of line",
        "Long.cs": ("public class Long { public string Text = \"" + "x" * 3_000_000 + "\"; public int Get() => MissingLong; }\n").encode(),
        "Asks.cs": b"public class Asks { int A = new Bom().Get() + new Crlf().Get() + new Mixed().Get() + new Cp().Get() + new Utf16().Get() + new Utf16be().Get() + new NoEnd().Get() + new Long().Get(); }\n",
    }
    root = fresh("texts")
    put(root / "App.csproj", SDK)
    for name, text in files.items():
        put(root / name, text)
    seen = {}
    for version in "ABC":
        cache = fresh(f"texts-cache-{version}")
        out = LAB / "t" / f"texts-{version}.txt"
        cold = lab(version, "dump", root, cache, out)
        seen[version] = out.read_text(encoding="utf-8")
        lab(version, "make", root, cache)
        warm = lab(version, "check", root, cache)
        say("3.7", f"{version}: odd files, cold and warm", field(cold, "digest") == field(warm, "digest") and field(warm, "loaded") == "true" and field(warm, "unchanged") == "true", f"{cold} | {warm}".replace("\n", " "))
    say("3.7", "odd files, B and C", seen["B"] == seen["C"], "the same" if seen["B"] == seen["C"] else str([pair for pair in zip(seen["B"].splitlines(), seen["C"].splitlines()) if pair[0] != pair[1]][:3])[:900])
    differ = [pair for pair in zip(seen["A"].splitlines(), seen["C"].splitlines()) if pair[0] != pair[1]]
    say("3.7", "odd files, A and C", None if differ else True, str(differ[:3])[:900])
    for text in (one for one in seen["C"].splitlines() if one.startswith("diagnostics")):
        print("   ", text[:330])


def same_stamp():
    """A file whose text changed under the same length and time."""
    for version in "ABC":
        root = small(fresh("stamp"))
        cache = fresh("stamp-cache")
        lab(version, "make", root, cache)
        use = root / "Use.cs"
        was = use.stat()
        put(use, use.read_text().replace("Nothing", "Another"))
        os.utime(use, ns=(was.st_atime_ns, was.st_mtime_ns))
        lab(version, "dump", root, cache, LAB / "t" / "stamp.txt")
        noticed = "Another" in (LAB / "t" / "stamp.txt").read_text(encoding="utf-8")
        say("3.7", f"{version}: the same length and time, another text", None, f"noticed: {noticed}")


def changing():
    """Files written over and over while a session reads them: at rest, the answers are of what is there."""
    root = LAB / "t" / "changing"
    remove(root)
    lab("C", "project", root, "sdk", 3)
    cache = fresh("changing-cache")
    lab("C", "make", root, cache)
    use = root / "Use1.cs"
    first = use.read_bytes()
    second = first.replace(b"Missing1", b"Nowhere1")
    from lab import tool
    bad = []
    for at in range(40):
        child = subprocess.Popen([tool("C"), "check", str(root), str(cache)], stdout=subprocess.PIPE)
        while child.poll() is None:
            use.write_bytes(second)
            use.write_bytes(first)
        last = [first, second][at % 2]
        use.write_bytes(last)
        lab("C", "dump", root, cache, LAB / "t" / "changing.txt")
        text = (LAB / "t" / "changing.txt").read_text(encoding="utf-8")
        name = ["Missing1", "Nowhere1"][at % 2]
        if f"'{name}'" not in text:
            bad.append(at)
    say("3.7", "files written while they are read", not bad, f"40 rounds, wrong at rest: {bad}")


def races():
    """Sessions of several processes and servers with one cache at once."""
    from lab import tool
    rounds = int(os.environ.get("RACES", "60"))
    root = LAB / "t" / "races"
    remove(root)
    lab("C", "project", root, "sdk", 1)
    base = fresh("races-base")
    cache = root / "obj" / ".rustlyn"
    good = field(lab("C", "make", root, LAB / "t" / "races-fresh"), "digest")
    children = [subprocess.Popen([tool("C"), "race", str(root), str(cache), str(rounds), str(tag)], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace") for tag in range(4)]
    text = (root / "Use0.cs").read_text()
    starts, odd = 0, []
    while any(child.poll() is None for child in children):
        servers = [Server("C", root, base) for _ in range(2)]
        for server in servers:
            starts += 1
            ready = server.ready()
            server.open(root / "Use0.cs", text)
            found = str(server.ask("definition", root / "Use0.cs", server.at(text, "Total")))
            wrong = server.diagnostics(root / "Use0.cs")
            if "Store0.cs" not in found or [str(one)[:6] for one in wrong] != ["CS0029", "CS0103", "CS0618", "IDE000"]:
                odd.append((ready, found[:200], wrong))
        for server in servers:
            server.wait("saved compilation|unchanged=true|failed to save", 12)
        for server in servers:
            left = server.stop()
            failures = [line for line in server.log if "panic" in line or "failed" in line]
            if left != 0 or failures:
                odd.append((left, failures))
    said = [child.communicate()[0].strip() for child in children]
    last = lab("C", "check", root, cache)
    say("3.4", "four sessions and two servers", not odd and all(child.returncode == 0 for child in children) and field(last, "digest") == good, f"{[one[-400:] for one in said]} | servers started {starts}, odd {len(odd)}: {odd[:4]} | {last}")
    alone = lab("C", "threads", root, fresh("races-threads"), max(10, rounds // 3), 4, timeout=1500)
    say("3.4", "four sessions of one process", "WRONG" not in alone and not re.search("(saveFailed|refused)=[1-9]", alone) and "[exit" not in alone, alone[-1500:])


ALL = [races, place, options, copied, nested, sdk_build, locked_down, held, held_for_a_moment, killed, full, zeros, paths, texts, same_stamp, changing]

if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    wanted = sys.argv[1:]
    for one in ALL:
        if wanted and one.__name__ not in wanted:
            continue
        print(f"### {one.__name__}", flush=True)
        try:
            one()
        except Exception as error:  # a scenario that breaks is no reason to skip the rest
            import traceback

            traceback.print_exc(file=sys.stdout)
            say("harness", one.__name__, False, repr(error))
    finish()
