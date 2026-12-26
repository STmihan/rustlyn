"""The order of `implementation` after a file of the project was edited, on a project of five files.

    python order_after_edit.py EXE WORK
"""

import pathlib
import shutil
import sys

from lspclient import FULL_CAPS
from session import COMPILED, Session, position


class Args:
    pass


def main():
    exe, work = sys.argv[1], pathlib.Path(sys.argv[2])
    shutil.rmtree(work, ignore_errors=True)
    root = work / "P"
    root.mkdir(parents=True)
    (root / "Base.cs").write_text("public abstract class Shape { public abstract int Area(); }\n", "utf-8")
    for name in "ABCD":
        (root / f"{name}.cs").write_text(f"public class {name} : Shape {{ public override int Area() => 1; }}\n", "utf-8")
    args = Args()
    args.exe, args.root, args.cache, args.out = exe, str(root), str(work / "cache"), str(work / "o.json")
    args.name, args.project, args.genhost, args.seed = "x", "x", None, 1

    def answers(run):
        text = (root / "Base.cs").read_text("utf-8")
        shown = []
        for method, word in (("implementation", "Shape"), ("implementation", "Area")):
            params = {"textDocument": {"uri": run.uri("Base.cs")}, "position": position(text, text.index(word) + 1)}
            found = run.server.request("textDocument/" + method, params)["result"]
            shown.append(word + ": " + " ".join(item["uri"].rsplit("/", 1)[1] for item in found))
        found = run.server.request("textDocument/prepareTypeHierarchy", params | {
            "position": position(text, text.index("Shape") + 1)})["result"][0]
        found = run.server.request("typeHierarchy/subtypes", {"item": found})["result"]
        shown.append("subtypes: " + " ".join(item["name"] for item in found))
        return ", ".join(shown)

    run = Session(args)
    run.start(FULL_CAPS)
    run.server.wait_quiescent()
    run.open("Base.cs")
    print("  at first:                    ", answers(run))
    run.open("B.cs")
    for step, new in (("a body of B edited", "public class B : Shape { public override int Area() => 2; }\n"),
                      ("a method added to B", "public class B : Shape { public override int Area() => 2; int More; }\n")):
        run.change("B.cs", 0, len(run.text["B.cs"]), new)
        count = run.server.log_count(*COMPILED)
        run.save("B.cs")
        run.server.wait_log(COMPILED, count)
        print(f"  {step}:".ljust(31), answers(run))
    run.server.shutdown()
    run = Session(args)
    run.start(FULL_CAPS)
    run.server.wait_quiescent()
    run.open("Base.cs")
    print("  restarted, from the snapshot:", answers(run))
    run.server.shutdown()
    shutil.rmtree(root / "obj", ignore_errors=True)
    shutil.rmtree(work / "cache", ignore_errors=True)
    run = Session(args)
    run.start(FULL_CAPS)
    run.server.wait_quiescent()
    run.open("Base.cs")
    print("  restarted, from nothing:     ", answers(run))
    run.server.shutdown()


if __name__ == "__main__":
    main()
