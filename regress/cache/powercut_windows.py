"""What a power cut leaves of a snapshot just written, on NTFS (needs an administrator: a runner).

A small NTFS disk in a VHD holds the cache. A snapshot is saved over an older one,
and after a while the disk is read raw: what NTFS had not written yet is not
there, as after a cut. The raw bytes become another VHD, which is attached (NTFS
replays its log), and the snapshot in it is compared with both.
"""
import os
import pathlib
import shutil
import subprocess
import sys
import time

from lab import LAB, field, fresh, lab, remove

VERSION = sys.argv[1] if len(sys.argv) > 1 else "C"
PLACE = LAB / "cut"
# With `big` the project has as much text as a real one: 60 MB of it.
BIG = "big" in sys.argv
SIZE = 500 if BIG else 160


def layout(data):
    """The runs of whole pages of zeros, as `first-last` in pages."""
    runs, start = [], None
    pages = len(data) // 4096
    for page in range(pages + 1):
        empty = page < pages and not any(data[page * 4096:page * 4096 + 4096])
        if empty and start is None:
            start = page
        elif not empty and start is not None:
            runs.append(f"{start}-{page - 1}")
            start = None
    return runs


def diskpart(*lines):
    script = PLACE / "script.txt"
    script.write_text("\n".join(lines) + "\n")
    run = subprocess.run(["diskpart", "/s", str(script)], capture_output=True, text=True, errors="replace")
    return run.returncode, run.stdout


def attach(vhd, mount):
    code, said = diskpart(f'select vdisk file="{vhd}"', "attach vdisk")
    assert code == 0, said
    time.sleep(1.5)
    code, more = diskpart(f'select vdisk file="{vhd}"', "select partition 1", f'assign mount="{mount}"')
    if code and not os.path.ismount(mount):
        raise RuntimeError(more)


def detach(vhd):
    return diskpart(f'select vdisk file="{vhd}"', "detach vdisk")


def cut(older, wait, root, at):
    disk, copy = PLACE / "disk.vhd", PLACE / "copy.vhd"
    here, there = PLACE / f"here{at}", PLACE / f"there{at}"
    here.mkdir()
    there.mkdir()
    for one in (disk, copy):
        detach(one) if one.exists() else None
        one.unlink(missing_ok=True)
    code, said = diskpart(f'create vdisk file="{disk}" maximum={SIZE} type=fixed')
    assert code == 0, said
    footer = disk.read_bytes()[-512:]
    code, said = diskpart(f'select vdisk file="{disk}"', "attach vdisk", "create partition primary", "format fs=ntfs quick label=cut", f'assign mount="{here}"')
    assert code == 0, said
    cache = here / "cache"
    old = None
    if older:
        lab(VERSION, "make", root, cache)
        old = (cache / "compilation.bin").read_bytes()
    detach(disk)
    attach(disk, here)
    if older:
        assert (cache / "compilation.bin").read_bytes() == old
    use = root / "Use1.cs"
    use.write_text(use.read_text() + f"public class New{at} {{ }}\n")
    good = lab(VERSION, "make", root, cache)
    time.sleep(wait)
    number = subprocess.run(["powershell", "-NoProfile", "-Command", f"(Get-DiskImage -ImagePath '{disk}').Number"], capture_output=True, text=True).stdout.strip()
    length = disk.stat().st_size - 512
    started = time.time()
    with open(rf"\\.\PhysicalDrive{number}", "rb", buffering=0) as raw, open(copy, "wb") as out:
        left = length
        while left:
            part = raw.read(min(1 << 20, left))
            if not part:
                break
            out.write(part)
            left -= len(part)
        out.write(footer)
    took = time.time() - started
    new = (cache / "compilation.bin").read_bytes()
    detach(disk)
    attach(copy, there)
    found = there / "cache" / "compilation.bin"
    partial = [one.name for one in (there / "cache").glob("*.partial")] if (there / "cache").exists() else []
    if not found.exists():
        what = "no file"
    else:
        try:
            data = found.read_bytes()
        except OSError as error:
            data = None
            what = f"cannot be read: {error}"
        if data == new:
            what = "the new one, whole"
        elif data is not None and data == old:
            what = "the old one, whole"
        elif data is not None:
            pages = sum(1 for page in range(0, len(data), 4096) if not any(data[page:page + 4096]))
            taken = fresh("cut-taken")
            shutil.copy(found, taken / "compilation.bin")
            answer = lab(VERSION, "check", root, taken)
            verdict = "refused" if field(answer, "loaded") == "false" else "TAKEN, answers " + ("right" if field(answer, "digest") == field(good, "digest") else "WRONG")
            what = f"DAMAGED: {len(data)} of {len(new)} bytes, {pages} pages of zeros of {len(data) // 4096}, runs {layout(data)[:12]}; {verdict}"
            if "WRONG" in verdict:
                shutil.copy(found, pathlib.Path(os.environ["OUT"]) / f"cut-{at}.bin")
    print(f"older={'yes' if older else 'no'} after {wait}s (read in {took:.1f}s): {what} {partial or ''}", flush=True)
    detach(copy)


def main():
    remove(PLACE)
    PLACE.mkdir(parents=True)
    root = LAB / "t" / "cut-project"
    remove(root)
    lab(VERSION, "project", root, "sdk", 4)
    if BIG:
        digits = "".join(f"// {n:09} {n * 7919 % 1000003:09} {n * 104729 % 15485863:09}\n" for n in range(50_000))
        for n in range(30):
            (root / f"Long{n}.cs").write_text(f"public class Long{n} {{ }}\n{digits}", newline="\n")
    at = 0
    for _ in range(5 if BIG else 2):
        for older in (True,) if BIG else (True, False):
            for wait in (0.5, 1, 1.5, 2, 3, 4, 5, 7) if BIG else (0, 0.5, 1, 2, 3, 4, 6, 10):
                at += 1
                try:
                    cut(older, wait, root, at)
                except Exception as error:
                    print(f"older={older} after {wait}s: the harness failed: {error!r}"[:700], flush=True)


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    main()
