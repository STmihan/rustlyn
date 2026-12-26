"""Whether lists of places come in the same order: asked again, in a fresh server, and after an edit.

    python order.py EXE ROOT WORK
"""

import collections
import hashlib
import json
import pathlib
import shutil
import sys

from lspclient import FULL_CAPS, load_text
from session import COMPILED, IDENT, Session, position, sources


class Args:
    pass


def main():
    exe, root, work = sys.argv[1:4]
    results = collections.defaultdict(list)
    for turn in range(3):
        args = Args()
        args.exe, args.root, args.cache = exe, root, str(pathlib.Path(work) / f"cache-{turn}")
        args.name, args.project, args.genhost, args.seed = "order", "order", None, 3
        args.out, args.files, args.places = str(pathlib.Path(work) / "order.json"), 12, 0
        shutil.rmtree(pathlib.Path(root) / "obj" / ".rustlyn", ignore_errors=True)
        shutil.rmtree(args.cache, ignore_errors=True)
        pathlib.Path(work).mkdir(parents=True, exist_ok=True)
        run = Session(args)
        run.start(FULL_CAPS)
        run.server.wait_quiescent()
        files = run.random.sample(sources(run.root), 12)
        places = []
        for rel in files:
            run.open(rel)
            words = [m for m in IDENT.finditer(run.text[rel]) if m.group()[0].isupper()]
            places += [(rel, position(run.text[rel], m.start())) for m in run.random.sample(words, min(8, len(words)))]

        def ask(when):
            for rel, at in places:
                for method in ("references", "implementation"):
                    params = {"textDocument": {"uri": run.uri(rel)}, "position": at,
                              "context": {"includeDeclaration": True}}
                    found = run.server.request("textDocument/" + method, params).get("result")
                    if isinstance(found, list) and len(found) > 1:
                        texts = [run.normal(item) for item in found]
                        results[method, rel, at["line"], at["character"]].append(
                            (when, hashlib.sha1("".join(texts).encode()).hexdigest()[:8],
                             hashlib.sha1("".join(sorted(texts)).encode()).hexdigest()[:8], len(texts)))

        ask("first")
        ask("again")
        # A declaration added at the end of some files and taken back: the project is as it was.
        for rel in files[:6]:
            text = run.text[rel]
            for new in (text + "\nclass AddedForOrder { }\n", text):
                run.change(rel, 0, len(run.text[rel]), new)
                count = run.server.log_count(*COMPILED)
                run.save(rel)
                run.server.wait_log(COMPILED, count)
        ask("after edits")
        run.server.shutdown()
    kinds = collections.Counter()
    for (method, *_), answers in results.items():
        firsts = {order for when, order, _, _ in answers if when == "first"}
        kinds[method, "asked"] += 1
        kinds[method, "varies between servers"] += len(firsts) > 1
        for turn in range(len(answers) // 3):
            first, again, after = answers[3 * turn:3 * turn + 3]
            kinds[method, "varies when asked again"] += first[1] != again[1]
            kinds[method, "other order after edits (of 3 servers)"] += first[1] != after[1]
            kinds[method, "other places after edits"] += first[2] != after[2]
    print(json.dumps({" ".join(key): value for key, value in sorted(kinds.items())}, indent=1))
    for key, answers in results.items():
        if key[0] == "implementation" and len({order for _, order, _, _ in answers}) > 1:
            print(key, answers)


if __name__ == "__main__":
    main()
    del load_text
