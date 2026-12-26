"""Snapshots damaged on purpose in the ways chance would hardly find: python crafted.py

Each is given to `cachelab check`, which has to refuse it or to answer as if it were not there.
"""
import struct
import subprocess
import sys

from lab import LAB, Server, field, fresh, lab, remove, say, tool

KINDS = ["head", "loaded", "tables", "trees", "arena", "names", "declarations"]


def parts(data):
    header = 8 + struct.unpack_from("<Q", data, 0)[0]
    found = []
    at = header + 12
    while at < len(data):
        length = struct.unpack_from("<Q", data, at + 1)[0]
        found.append((KINDS[data[at]], at, at + 9 + length))
        at += 9 + length
    return header, found


def section(kind, body):
    return bytes([KINDS.index(kind)]) + struct.pack("<Q", len(body)) + body


def with_section(data, kind, body):
    header, found = parts(data)
    out = [data[:header + 12]]
    done = False
    for name, start, end in found:
        if name == kind:
            if not done:
                out.append(section(kind, body))
            done = True
        else:
            out.append(data[start:end])
    return b"".join(out)


def main():
    root = LAB / "t" / "crafted"
    remove(root)
    lab("C", "project", root, "sdk", 1)
    clean = fresh("crafted-clean")
    good = field(lab("C", "make", root, clean), "digest")
    data = (clean / "compilation.bin").read_bytes()
    _, found = parts(data)
    arena = [data[start + 9:end] for name, start, end in found if name == "arena"]
    cases = {
        # A type inside a type inside a type: how deep does the reading go?
        "types nested 1 000": with_section(data, "loaded", b"\x01\x01" + b"\x03" * 1_000),
        "types nested 100 000": with_section(data, "loaded", b"\x01\x01" + b"\x03" * 100_000),
        "types nested 5 000 000": with_section(data, "loaded", b"\x01\x01" + b"\x03" * 5_000_000),
        "no symbols": with_section(data, "arena", b"\x00\x00"),
        "the first symbols only": with_section(data, "arena", arena[0]),
        "a magic of another format": data.replace(b"RLNCOMP\0" + struct.pack("<I", 33), b"RLNCOMP\0" + struct.pack("<I", 31)),
        "a header length past the end": struct.pack("<Q", len(data) + 1) + data[8:],
        "a header length of 2^63": struct.pack("<Q", 1 << 63) + data[8:],
        "all zeros": bytes(len(data)),
        "all ones": b"\xff" * len(data),
        "a folder in its place": None,
    }
    for name, damaged in cases.items():
        cache = fresh("crafted-cache")
        if damaged is None:
            (cache / "compilation.bin").mkdir()
        else:
            (cache / "compilation.bin").write_bytes(damaged)
        run = subprocess.run([tool("C"), "check", str(root), str(cache)], capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=120)
        ok = field(run.stdout, "digest") == good
        say("3.2", f"crafted: {name}", ok, f"exit {run.returncode} {run.stdout.strip()[:260]} {run.stderr.strip()[-200:]}".replace("\n", " "))
        if not ok and damaged is not None:
            base = fresh("crafted-base")
            home = root / "obj" / ".rustlyn"
            ends = []
            for _ in range(2):
                remove(home)
                home.mkdir(parents=True)
                (home / "compilation.bin").write_bytes(damaged)
                server = Server("C", root, base)
                ends.append((server.ready(20), server.process.poll(), (home / "compilation.bin").read_bytes() == damaged))
                server.kill()
            remove(home)
            say("3.2", f"crafted: {name}, the server", all(end[1] is None for end in ends), f"(ready, exit code, the file is still there): {ends}")


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    main()
