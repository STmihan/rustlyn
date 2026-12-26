"""Hours of random edits and questions against two servers at once, on copies of one project.

    python soak.py --b EXE --c EXE --project NAME --hours 4 --seed 1 --work DIR --out DIR

Both get the same edits, in the same order, and the same questions. Each server has a driver
thread of its own, so one that is slow does not hold the other up; at every checkpoint both are
left to settle and the answers to the same questions are compared, with each other and with a
fresh server that has never seen the edits.
"""

import argparse
import hashlib
import json
import os
import pathlib
import random
import re
import shutil
import sys
import threading
import time
import traceback

import psutil

import projects
from lspclient import FULL_CAPS, POLITE_ERRORS, Server, load_text, uri_of

COMPILED = ("incremental compile (", "verified ")
REINDEXED = ("deferred reindex:",)
IDENT = re.compile(r"[A-Za-z_]\w*")
SKIP = {"obj", "bin", ".git"}
# A request that has no answer for this long is a hang.
HANG_SECONDS = float(os.environ.get("SOAK_HANG_SECONDS", "180"))
OPEN_AT_ONCE = 8


def sources(root):
    found = []
    for folder, names, files in os.walk(root):
        names[:] = sorted(n for n in names if n not in SKIP)
        for name in sorted(files):
            if name.endswith(".cs"):
                path = pathlib.Path(folder) / name
                if 300 < path.stat().st_size < 120_000:
                    found.append(path.relative_to(root).as_posix())
    return found


def position(text, offset):
    before = text[:offset]
    line = before.count("\n")
    start = before.rfind("\n") + 1
    return {"line": line, "character": len(before[start:].encode("utf-16-le")) // 2}


class Editor:
    """Makes the edits. Its state is the same for every server."""

    def __init__(self, seed, files, texts):
        self.random = random.Random(seed)
        self.files = files
        self.original = dict(texts)
        self.text = dict(texts)
        self.added = []
        self.counter = 0

    def edit(self, rel):
        """One edit: the span taken out and what goes in."""
        rng = self.random
        text = self.text[rel]
        self.counter += 1
        kind = rng.choice(
            ["type", "type", "type", "method", "field", "delete_line", "garbage", "rename", "comment",
             "brace", "restore", "restore", "using", "duplicate"]
        )
        number = self.counter
        start = end = rng.randrange(len(text) + 1)
        new = ""
        if kind == "restore":
            start, end, new = 0, len(text), self.original.get(rel, text)
        elif kind in ("method", "field"):
            places = [m.end() for m in re.finditer(r"(?:class|struct)\s+\w+[^{;()]*\{", text)]
            if places:
                start = end = rng.choice(places)
                if kind == "method":
                    new = f"\n        public int Soak{number}(int a) {{ var b = a + {number}; return b.GetHashCode(); }}\n"
                else:
                    new = f"\n        internal static readonly string soak{number} = \"{number}\";\n"
        elif kind == "delete_line":
            start = text.rfind("\n", 0, start) + 1
            end = text.find("\n", start)
            end = len(text) if end < 0 else end + 1
        elif kind == "duplicate":
            first = text.rfind("\n", 0, start) + 1
            last = text.find("\n", first)
            last = len(text) if last < 0 else last + 1
            new = text[first:last]
            start = end = first
        elif kind == "garbage":
            new = rng.choice(["{", "}", "(", "\"", "/*", "#if X\n", "=>", "é", "\U0001f600", "<", "$\"{", "@", "'"])
        elif kind == "rename":
            words = list(IDENT.finditer(text))
            if words:
                word = rng.choice(words)
                start, end, new = word.start(), word.end(), f"{word.group()}{rng.randrange(10)}"
        elif kind == "comment":
            start = end = text.rfind("\n", 0, start) + 1
            new = f"// soak {number}\n"
        elif kind == "brace":
            hits = [m.start() for m in re.finditer(r"[{}();]", text)]
            if hits:
                start = rng.choice(hits)
                end = start + 1
        elif kind == "using":
            start = end = 0
            new = rng.choice(["using System.Linq;\n", "using System.Text;\n", "using Nowhere;\n"])
        else:
            words = list(IDENT.finditer(text))
            if words:
                start = end = rng.choice(words).end()
                new = rng.choice([".", ".To", "()", "x", ";", " ", "\n", "[0]", "?", "!"])
        # Never inside a surrogate pair or between CR and LF.
        while 0 < start < len(text) and text[start - 1:start + 1] == "\r\n":
            start -= 1
        end = max(end, start)
        if len(new) - (end - start) + len(text) > 200_000:
            start, end, new = 0, len(text), self.original.get(rel, "class Empty { }\n")
        self.text[rel] = text[:start] + new + text[end:]
        return kind, start, end, new


class Side:
    """One server with its copy of the project."""

    def __init__(self, name, exe, root, out, genhost):
        self.name = name
        self.exe = exe
        self.root = pathlib.Path(root)
        self.out = pathlib.Path(out)
        self.genhost = genhost
        self.env = {
            "XDG_CACHE_HOME": str(self.root.parent / f"cache-{name}"),
            "LOCALAPPDATA": str(self.root.parent / f"cache-{name}"),
        }
        self.server = None
        self.versions = {}
        self.latency = {}
        self.outcomes = {}
        self.failures = []
        self.asked = 0
        self.queue = []
        self.cancelled = 0
        self.starts = 0

    def start(self):
        self.starts += 1
        args = ["--log-level", "info"]
        if self.genhost:
            args += ["--genhost", self.genhost]
        self.server = Server(self.exe, args, self.env, self.out / f"server-{self.name}.log")
        self.server.initialize(self.root, FULL_CAPS)
        self.server.wait_quiescent()
        self.versions = {}

    def uri(self, rel):
        return uri_of(self.root / rel)

    def fail(self, text):
        self.failures.append(f"{time.strftime('%H:%M:%S')} {text}")
        print(f"!! {self.name}: {text}", flush=True)

    def open(self, rel, text):
        self.versions[rel] = 1
        self.server.notify(
            "textDocument/didOpen",
            {"textDocument": {"uri": self.uri(rel), "languageId": "csharp", "version": 1, "text": text}},
        )

    def close(self, rel):
        self.versions.pop(rel, None)
        self.server.notify("textDocument/didClose", {"textDocument": {"uri": self.uri(rel)}})

    def change(self, rel, before, start, end, new):
        self.versions[rel] += 1
        self.server.notify(
            "textDocument/didChange",
            {
                "textDocument": {"uri": self.uri(rel), "version": self.versions[rel]},
                "contentChanges": [
                    {"range": {"start": position(before, start), "end": position(before, end)}, "text": new}
                ],
            },
        )

    def write(self, rel, text):
        path = self.root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(text.encode("utf-8"))

    def ask(self, method, params, cancel):
        ident, item = self.server.start_request(method, params)
        self.asked += 1
        self.queue.append((ident, item))
        if cancel:
            self.cancelled += 1
            self.server.notify("$/cancelRequest", {"id": ident})

    def drain(self, at_most=0):
        """Takes in the answers until no more than `at_most` are awaited."""
        while len(self.queue) > at_most:
            ident, item = self.queue.pop(0)
            try:
                answer = self.server.wait(ident, item, HANG_SECONDS)
            except TimeoutError as error:
                self.fail(f"HANG {error}")
                raise
            self.latency.setdefault(item.method, []).append(item.took)
            error = answer.get("error")
            key = "ok" if error is None else str(error.get("code"))
            self.outcomes[key] = self.outcomes.get(key, 0) + 1
            if error is not None and error.get("code") not in POLITE_ERRORS:
                self.fail(f"{item.method}: {json.dumps(error)[:400]}")

    def settle(self):
        """Has the server compile what is on disk, and waits for the index too."""
        self.drain()
        compiled = self.server.log_count(*COMPILED)
        self.server.notify(
            "workspace/didChangeWatchedFiles",
            {"changes": [{"uri": uri_of(self.root / ".editorconfig"), "type": 2}]},
        )
        self.server.wait_log(COMPILED, compiled, 600)
        # The index is made some seconds after the last compilation, whichever that is.
        indexed = self.server.log_count(*REINDEXED)
        self.server.wait_log(REINDEXED, indexed, 600)

    def normal(self, value):
        text = json.dumps(value, sort_keys=True, ensure_ascii=False)
        root = uri_of(self.root)
        for spelled in {root, root.replace(":", "%3A"), str(self.root), str(self.root).replace("\\", "\\\\")}:
            text = text.replace(spelled, "<ROOT>")
            text = text.replace(spelled[:1].lower() + spelled[1:], "<ROOT>")
        text = re.sub(r"file:///[a-z]:", lambda m: m.group().upper(), text)
        # The generation of the compilation and the version of a document are the session's own.
        text = re.sub(r'"version": \d+', '"version": 0', text)
        return re.sub(r'"resultId": "[^"]*"', '"resultId": "-"', text)


def questions(rng, texts, count):
    """Questions as (key, method, function of the side giving the parameters)."""
    result = []
    names = sorted(texts)
    for _ in range(count):
        rel = rng.choice(names)
        text = texts[rel]
        words = list(IDENT.finditer(text))
        if not words:
            continue
        word = rng.choice(words)
        at = position(text, rng.choice([word.start(), (word.start() + word.end()) // 2, word.end()]))
        line = at["line"]
        method = rng.choice(
            ["hover", "definition", "typeDefinition", "implementation", "references", "documentHighlight",
             "completion", "completion", "signatureHelp", "semanticTokens/range", "inlayHint", "codeAction",
             "prepareRename", "rename", "diagnostic", "diagnostic", "documentSymbol", "formatting",
             "prepareCallHierarchy", "prepareTypeHierarchy", "selectionRange", "symbol"]
        )
        result.append((f"{method} {rel}:{line}:{at['character']}", method, rel, at, word.group()))
    return result


def parameters(side, method, rel, at, word):
    document = {"uri": side.uri(rel)}
    span = {
        "start": {"line": max(0, at["line"] - 20), "character": 0},
        "end": {"line": at["line"] + 20, "character": 0},
    }
    full = "textDocument/" + method
    if method == "symbol":
        return "workspace/symbol", {"query": word}
    if method in ("diagnostic", "documentSymbol"):
        return full, {"textDocument": document}
    if method == "formatting":
        return full, {"textDocument": document, "options": {"tabSize": 4, "insertSpaces": True}}
    if method in ("semanticTokens/range", "inlayHint"):
        return full, {"textDocument": document, "range": span}
    if method == "codeAction":
        return full, {"textDocument": document, "range": {"start": at, "end": at}, "context": {"diagnostics": []}}
    if method == "selectionRange":
        return full, {"textDocument": document, "positions": [at]}
    params = {"textDocument": document, "position": at}
    if method == "references":
        params["context"] = {"includeDeclaration": True}
    if method == "rename":
        params["newName"] = "Renamed"
    return full, params


def percentile(values, share):
    values = sorted(values)
    return values[min(len(values) - 1, int(len(values) * share))] if values else 0


class Sampler(threading.Thread):
    """Writes memory, threads and handles of both servers down, every ten seconds."""

    def __init__(self, sides, path):
        super().__init__(daemon=True)
        self.sides = sides
        self.path = path
        self.stop = threading.Event()
        self.started = time.monotonic()

    def run(self):
        with open(self.path, "w") as out:
            out.write("seconds,side,pid,rss_mb,private_mb,threads,handles,cpu_seconds,children,asked\n")
            while not self.stop.wait(10):
                for side in self.sides:
                    server = side.server
                    if server is None or server.process.poll() is not None:
                        continue
                    try:
                        process = psutil.Process(server.process.pid)
                        memory = process.memory_info()
                        handles = process.num_handles() if os.name == "nt" else process.num_fds()
                        cpu = process.cpu_times()
                        own = getattr(memory, "private", None)
                        if own is None:
                            own = memory.data
                        out.write(
                            f"{time.monotonic() - self.started:.0f},{side.name},{process.pid},"
                            f"{memory.rss / 1e6:.1f},{own / 1e6:.1f},{process.num_threads()},{handles},"
                            f"{cpu.user + cpu.system:.1f},{len(process.children(True))},{side.asked}\n"
                        )
                    except psutil.Error:
                        continue
                out.flush()


def both(sides, action):
    """Runs `action` for every side at the same time, and raises what one of them raised."""
    errors = []

    def one(side):
        try:
            action(side)
        except Exception as error:  # noqa: BLE001: reported with its side below
            errors.append((side, error))
            side.fail(f"{type(error).__name__}: {error}")

    threads = [threading.Thread(target=one, args=(side,)) for side in sides]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    if errors:
        raise RuntimeError("; ".join(f"{side.name}: {error}" for side, error in errors))


def unordered(text):
    """The answer without the order of its lists, to tell a different order from a different answer."""

    def walk(value):
        if isinstance(value, dict):
            return {key: walk(item) for key, item in value.items()}
        if isinstance(value, list) and value and not isinstance(value[0], (int, float)):
            return sorted((walk(item) for item in value), key=lambda item: json.dumps(item, sort_keys=True))
        return value

    return json.dumps(walk(json.loads(text)), sort_keys=True)


def answers(side, asked):
    result = {}
    for key, method, rel, at, word in asked:
        name, params = parameters(side, method, rel, at, word)
        for _ in range(40):
            answer = side.server.request(name, params, HANG_SECONDS)
            if (answer.get("error") or {}).get("code") in (-32801, -32802):
                time.sleep(0.25)
                continue
            break
        body = answer.get("result") if "result" in answer else {"error": answer.get("error")}
        result[key] = side.normal(body)
    return result


def checkpoint(number, sides, editor, opened, rng, out, summary, fresh_root):
    """Lets both settle, asks both the same, and a fresh server as well."""
    print(f"== checkpoint {number}", flush=True)

    def settle(side):
        for rel in opened:
            side.write(rel, editor.text[rel])
            side.server.notify("textDocument/didSave", {"textDocument": {"uri": side.uri(rel)}})
        side.settle()

    both(sides, settle)
    texts = {rel: editor.text[rel] for rel in opened}
    others = rng.sample(editor.files, min(6, len(editor.files)))
    texts.update({rel: editor.text[rel] for rel in others if rel in editor.text})
    asked = questions(rng, texts, 150)
    asked += [(f"diagnostic {rel}", "diagnostic", rel, {"line": 0, "character": 0}, "") for rel in sorted(texts)]
    got = {}
    both(sides, lambda side: got.__setitem__(side.name, answers(side, asked)))

    # A third server, of C, that starts from nothing on the same files.
    model = sides[-1]
    fresh = Side("fresh", model.exe, fresh_root, out, None)
    fresh.queue = []
    try:
        # Byte for byte what the others have on disk.
        for rel in editor.text:
            path, theirs = fresh.root / rel, (model.root / rel).read_bytes()
            if not path.exists() or path.read_bytes() != theirs:
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(theirs)
        for extra in list(summary["removed"]):
            path = fresh.root / extra
            if path.exists():
                path.unlink()
        home = fresh.root / "obj" / ".rustlyn"
        if home.exists():
            shutil.rmtree(home)
        fresh.start()
        for rel in opened:
            fresh.open(rel, editor.text[rel])
        got["fresh"] = answers(fresh, asked)
        fresh.server.shutdown()
    except Exception as error:  # noqa: BLE001
        model.fail(f"fresh server at checkpoint {number}: {type(error).__name__}: {error}")
        if fresh.server:
            fresh.server.kill()

    first, second = got[sides[0].name], got[sides[1].name]
    differ = [key for key in first if first[key] != second[key]]
    stale = [key for key in second if "fresh" in got and got["fresh"].get(key) != second[key]]
    stale_b = [key for key in first if "fresh" in got and got["fresh"].get(key) != first[key]]
    beyond = lambda keys, one, two: sum(unordered(one[key]) != unordered(two[key]) for key in keys)  # noqa: E731
    summary["checkpoints"].append(
        {
            "number": number,
            "asked": len(first),
            "b_vs_c": len(differ),
            "b_vs_c_beyond_order": beyond(differ, first, second),
            "c_vs_fresh": len(stale),
            "c_vs_fresh_beyond_order": beyond(stale, second, got.get("fresh", {})),
            "b_vs_fresh": len(stale_b),
            "b_vs_fresh_beyond_order": beyond(stale_b, first, got.get("fresh", {})),
        }
    )
    print(summary["checkpoints"][-1], flush=True)
    if differ or stale or stale_b:
        detail = {
            key: {name: values.get(key) for name, values in got.items()} for key in sorted(set(differ) | set(stale) | set(stale_b))
        }
        (out / f"differences-{number:03}.json").write_text(json.dumps(detail, indent=1, ensure_ascii=False), "utf-8")
        texts_file = out / f"texts-{number:03}.json"
        if number <= 40:
            changed = {rel: text for rel, text in editor.text.items() if text != editor.original.get(rel)}
            texts_file.write_text(json.dumps(changed, ensure_ascii=False), "utf-8")


def report(sides, summary, out, seconds):
    summary["seconds"] = round(seconds)
    summary["sides"] = {}
    for side in sides:
        summary["sides"][side.name] = {
            "asked": side.asked,
            "cancelled": side.cancelled,
            "outcomes": side.outcomes,
            "starts": side.starts,
            "failures": side.failures[:50],
            "failure_count": len(side.failures),
            "protocol": side.server.problems[:50] if side.server else [],
            "panics": side.server.panics()[:20] if side.server else [],
            "latency_ms": {
                method: {
                    "n": len(values),
                    "p50": round(percentile(values, 0.5) * 1000, 1),
                    "p95": round(percentile(values, 0.95) * 1000, 1),
                    "p99": round(percentile(values, 0.99) * 1000, 1),
                    "max": round(max(values) * 1000, 1),
                }
                for method, values in sorted(side.latency.items())
            },
        }
    (out / "summary.json").write_text(json.dumps(summary, indent=1), "utf-8")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--b", required=True)
    parser.add_argument("--c", required=True)
    parser.add_argument("--project", required=True)
    parser.add_argument("--hours", type=float, default=4)
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--work", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--checkpoint-minutes", type=float, default=12)
    args = parser.parse_args()

    work = pathlib.Path(args.work)
    out = pathlib.Path(args.out)
    work.mkdir(parents=True, exist_ok=True)
    out.mkdir(parents=True, exist_ok=True)
    source = projects.fetch(args.project, work / "fetched")
    sides = []
    for name, exe in (("B", args.b), ("C", args.c)):
        root = projects.copy(args.project, source, work / name / args.project)
        sides.append(Side(name, exe, root, out, None))
    fresh_root = projects.copy(args.project, source, work / "F" / args.project)

    files = sources(sides[0].root)
    texts = {rel: load_text(sides[0].root / rel) for rel in files}
    editor = Editor(args.seed, files, texts)
    rng = random.Random(args.seed + 1)
    summary = {"project": args.project, "files": len(files), "seed": args.seed, "checkpoints": [], "removed": []}
    print(f"{len(files)} files", flush=True)

    sampler = Sampler(sides, out / "samples.csv")
    started = time.monotonic()
    ok = True
    try:
        both(sides, Side.start)
        sampler.start()
        opened = []
        rounds = checks = 0
        next_check = time.monotonic() + args.checkpoint_minutes * 60
        while time.monotonic() - started < args.hours * 3600:
            rounds += 1
            # Open and close.
            if len(opened) < 3 or (len(opened) < OPEN_AT_ONCE and rng.random() < 0.2):
                rel = rng.choice(files)
                if rel not in opened and rel in editor.text:
                    opened.append(rel)
                    both(sides, lambda side: side.open(rel, editor.text[rel]))
            elif len(opened) > 3 and rng.random() < 0.15:
                rel = opened.pop(rng.randrange(len(opened)))
                # Closed without saving: what is on disk is what the editor has from now on.
                editor.text[rel] = load_text(sides[0].root / rel)
                both(sides, lambda side: side.close(rel))

            # A burst of typing, with questions between the strokes.
            rel = rng.choice(opened)
            plan = []
            for _ in range(rng.randrange(1, 8)):
                before = editor.text[rel]
                _, start, end, new = editor.edit(rel)
                asked = questions(rng, {name: editor.text[name] for name in opened}, rng.randrange(0, 4))
                plan.append((before, start, end, new, [(q, rng.random() < 0.12) for q in asked]))
            save = rng.random() < 0.3
            texts_now = editor.text[rel]

            def play(side):
                for before, start, end, new, asked in plan:
                    side.change(rel, before, start, end, new)
                    for (_, method, where, at, word), cancel in asked:
                        name, params = parameters(side, method, where, at, word)
                        side.ask(name, params, cancel)
                    side.drain(6)
                if save:
                    side.write(rel, texts_now)
                    side.server.notify("textDocument/didSave", {"textDocument": {"uri": side.uri(rel)}})
                side.drain()

            both(sides, play)

            # Now and then a file made, changed or deleted by somebody else.
            chance = rng.random()
            if chance < 0.03:
                number = rounds
                folder = pathlib.PurePosixPath(rng.choice(files)).parent
                name = (folder / f"Soak_{number}.cs").as_posix()
                text = f"namespace Soak {{ public class Made{number} {{ public int Value => {number}; }} }}\n"
                editor.text[name] = text
                editor.added.append(name)

                def make(side):
                    side.write(name, text)
                    side.server.notify(
                        "workspace/didChangeWatchedFiles", {"changes": [{"uri": side.uri(name), "type": 1}]}
                    )

                both(sides, make)
            elif chance < 0.05 and editor.added:
                name = editor.added.pop(rng.randrange(len(editor.added)))
                editor.text.pop(name, None)
                summary["removed"].append(name)

                def drop(side):
                    (side.root / name).unlink()
                    side.server.notify(
                        "workspace/didChangeWatchedFiles", {"changes": [{"uri": side.uri(name), "type": 3}]}
                    )

                both(sides, drop)

            for side in sides:
                if side.server.process.poll() is not None:
                    raise RuntimeError(f"{side.name} ended by itself with {side.server.process.returncode}")

            if rounds % 200 == 0:
                report(sides, summary, out, time.monotonic() - started)
                print(f"round {rounds}, {time.monotonic() - started:.0f} s, asked {sides[0].asked}", flush=True)
            if time.monotonic() > next_check:
                checks += 1
                checkpoint(checks, sides, editor, opened, rng, out, summary, fresh_root)
                report(sides, summary, out, time.monotonic() - started)
                next_check = time.monotonic() + args.checkpoint_minutes * 60
        summary["rounds"] = rounds
        for side in sides:
            code, took = side.server.shutdown()
            summary[f"exit_{side.name}"] = {"code": code, "seconds": round(took, 2)}
    except Exception:  # noqa: BLE001: the report has to be written whatever happens
        ok = False
        summary["ended_by"] = traceback.format_exc()
        print(summary["ended_by"], flush=True)
    finally:
        sampler.stop.set()
        report(sides, summary, out, time.monotonic() - started)
        for side in sides:
            if side.server:
                side.server.kill()
    print(json.dumps(summary, indent=1)[:20000], flush=True)
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
