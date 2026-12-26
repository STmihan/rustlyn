#!/usr/bin/env python3
"""bundle.py <corpus> <folder> <net>: what `corpus.py run` gave csc, as a folder that can be moved.

Every path in the response files becomes a relative one with `/`, so two machines compile the same
input. Written to <folder>:

    refs/, src/          the assemblies and the sources, once each
    rsp/<profile>/<library>[+program].rsp
    csc/<profile>/<library>[+program]/<name>.dll      what csc made of it
"""
import pathlib
import shutil
import sys

corpus, target, net = pathlib.Path(sys.argv[1]).resolve(), pathlib.Path(sys.argv[2]), sys.argv[3]
placed: dict[pathlib.Path, str] = {}
taken: set[str] = set()


def place(path: pathlib.Path, wanted: str) -> str:
    """Copies a file into the bundle, and says what it is called there."""
    if path not in placed:
        if wanted in taken:
            raise SystemExit(f"two files want to be {wanted}")
        taken.add(wanted)
        placed[path] = wanted
        copy = target / wanted
        copy.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(path, copy)
    return placed[path]


def reference(path: pathlib.Path) -> str:
    if "Microsoft.NETCore.App" in path.parts:
        return place(path, f"refs/framework/{path.name}")
    if path.is_relative_to(corpus):
        return place(path, "refs/built/" + path.relative_to(corpus / "out").as_posix())
    return place(path, f"refs/sdk/{path.name}")


count = 0
for response in sorted((corpus / "out" / f"net{net}").glob("*/*/csc/**/*.rsp")):
    profile, library, _, *inner = response.relative_to(corpus / "out" / f"net{net}").parts
    name = library + ("+program" if len(inner) > 1 else "")
    lines = []
    for line in response.read_text(encoding="utf-8").splitlines():
        if line.startswith("/out:"):
            stem = pathlib.Path(line[5:].strip('"')).stem
        elif line.startswith("/r:"):
            lines.append(f'/r:"{reference(pathlib.Path(line[3:].strip(chr(34))))}"')
        elif line.startswith('"'):
            path = pathlib.Path(line.strip('"'))
            lines.append(f'"{place(path, "src/" + path.relative_to(corpus).as_posix())}"')
        elif line.strip():
            lines.append(line)
    assembly = response.with_suffix(".dll")
    if not assembly.exists():
        print(f"csc made nothing of {profile} {name}")
        continue
    written = target / "rsp" / profile / f"{name}.rsp"
    written.parent.mkdir(parents=True, exist_ok=True)
    # The name of the assembly is a comment of ours in the first line.
    written.write_text(f"#{stem}\n" + "\n".join(lines) + "\n", encoding="utf-8", newline="\n")
    made = target / "csc" / profile / name / assembly.name
    made.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(assembly, made)
    count += 1
# The texts of Roslyn's messages, for a build of it that has to work.
for name in ("Core/Portable/CodeAnalysisResources.resx", "CSharp/Portable/CSharpResources.resx"):
    path = corpus / "libraries/roslyn/src/Compilers" / name
    if path.exists():
        place(path, "src/" + path.relative_to(corpus).as_posix())
print(f"{count} compilations, {len(placed)} files")
