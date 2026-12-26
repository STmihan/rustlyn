"""One scripted session with a server, every answer written down.

    python session.py --exe EXE --name B --project NAME --root COPY --cache DIR --out FILE [--seed 1]

The same script and seed against two servers gives two files for compare.py. Paths of the copy
are written as <ROOT>, so the copies may be anywhere.
"""

import argparse
import hashlib
import json
import os
import pathlib
import random
import re
import sys
import time
import traceback

from lspclient import FULL_CAPS, LEGACY_CAPS, POLITE_ERRORS, Server, load_text, uri_of

COMPILED = ("incremental compile (", "verified ")
REINDEXED = ("deferred reindex:",)
IDENT = re.compile(r"[A-Za-z_]\w*")
KEYWORDS = set(
    "using namespace class struct interface enum public private protected internal static void int string bool "
    "return if else for foreach while do switch case break continue new null true false get set in out ref var "
    "readonly const override virtual abstract sealed partial this base is as try catch finally throw typeof".split()
)
LIBRARY = re.compile(
    r"\b(?:Exception|IEnumerable|List|Dictionary|Task|StringBuilder|IDisposable|Math|Convert|Assert|TextWriter|Type|"
    r"ArgumentNullException|CancellationToken|Func|Action|String|Attribute|IComparable)\b"
)
SKIP = {"obj", "bin", ".git"}


def position(text, offset):
    before = text[:offset]
    line = before.count("\n")
    start = before.rfind("\n") + 1
    return {"line": line, "character": len(before[start:].encode("utf-16-le")) // 2}


def offset_of(text, at):
    start = 0
    for _ in range(at["line"]):
        start = text.index("\n", start) + 1
    units = 0
    while units < at["character"]:
        units += 2 if ord(text[start]) > 0xFFFF else 1
        start += 1
    return start


def sources(root):
    found = []
    for folder, names, files in os.walk(root):
        names[:] = sorted(n for n in names if n not in SKIP)
        for name in sorted(files):
            if name.endswith(".cs"):
                path = pathlib.Path(folder) / name
                if 1500 < path.stat().st_size < 60_000:
                    found.append(path.relative_to(root).as_posix())
    return found


class Session:
    def __init__(self, args):
        self.args = args
        self.root = pathlib.Path(args.root).resolve()
        self.random = random.Random(args.seed)
        self.answers = {}
        self.times = {}
        self.notes = {}
        self.problems = []
        self.stage = ""
        self.server = None
        self.versions = {}
        self.text = {}
        self.virtual = {}
        self.log = args.out + ".log"
        spelled = str(self.root)
        self.spellings = [
            (re.compile(re.escape(uri_of(self.root)).replace(":", "(?::|%3[Aa])"), re.I), "<ROOT>"),
            (re.compile(re.escape(json.dumps(spelled, ensure_ascii=False)[1:-1]), re.I), "<ROOT>"),
            (re.compile(re.escape(spelled), re.I), "<ROOT>"),
        ]

    # Running

    def start(self, caps, args=()):
        env = {"XDG_CACHE_HOME": self.args.cache, "LOCALAPPDATA": self.args.cache}
        extra = list(args)
        if self.args.genhost:
            extra += ["--genhost", self.args.genhost]
        self.server = Server(self.args.exe, ["--log-level", "info", *extra], env, self.log)
        self.versions = {}
        answer = self.server.initialize(self.root, caps)
        return answer

    def finish(self):
        code, took = self.server.shutdown()
        self.notes[f"{self.stage} exit"] = {"code": code, "seconds": round(took, 2)}
        if code != 0:
            self.problems.append(f"{self.stage}: exit code {code}")
        self.collect()

    def collect(self):
        for text in self.server.problems:
            self.problems.append(f"{self.stage}: protocol: {text}")
        for text in self.server.panics():
            self.problems.append(f"{self.stage}: panic: {text}")

    def uri(self, rel):
        return rel if "://" in rel else uri_of(self.root / rel)

    def normal(self, value):
        text = json.dumps(value, sort_keys=True, ensure_ascii=False)
        for pattern, name in self.spellings:
            text = pattern.sub(name, text)
        return text

    def record(self, key, value):
        key = f"{self.stage} | {key}"
        text = self.normal(value)
        if key in self.answers:
            key += " #2"
        self.answers[key] = text if len(text) < 4000 else text[:1500] + f"... {len(text)} " + hashlib.sha1(text.encode()).hexdigest()
        # What a long answer was is found in the full file.
        if len(text) >= 4000:
            self.full.write(json.dumps([key, text], ensure_ascii=False) + "\n")

    def ask(self, key, method, params, keep=True):
        for _ in range(20):
            answer = self.server.request(method, params, 300)
            if (answer.get("error") or {}).get("code") in (-32801, -32802):
                time.sleep(0.25)
                continue
            break
        error = answer.get("error")
        if error is not None and error.get("code") not in POLITE_ERRORS and not key.startswith("bad"):
            self.problems.append(f"{self.stage}: {method} {key}: {json.dumps(error)[:300]}")
        if keep:
            self.record(f"{method.split('/', 1)[-1]} {key}", answer["result"] if "result" in answer else {"error": error})
        return answer.get("result")

    # Documents

    def open(self, rel, text=None):
        self.text[rel] = load_text(self.root / rel) if text is None else text
        self.versions[rel] = 1
        self.server.notify(
            "textDocument/didOpen",
            {"textDocument": {"uri": self.uri(rel), "languageId": "csharp", "version": 1, "text": self.text[rel]}},
        )

    def change(self, rel, start, end, new):
        before = self.text[rel]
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
        self.text[rel] = before[:start] + new + before[end:]

    def write(self, rel, text):
        path = self.root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        data = text.encode("utf-8")
        if path.exists() and path.read_bytes().startswith(b"\xef\xbb\xbf"):
            data = b"\xef\xbb\xbf" + data
        path.write_bytes(data)

    def save(self, *rels):
        for rel in rels:
            self.write(rel, self.text[rel])
            self.server.notify("textDocument/didSave", {"textDocument": {"uri": self.uri(rel)}})

    def settled(self, action):
        """Does what makes the server compile, and waits for the compilation and the index."""
        compiled = self.server.log_count(*COMPILED)
        action()
        self.server.wait_log(COMPILED, compiled, 600)
        indexed = self.server.log_count(*REINDEXED)
        self.server.wait_log(REINDEXED, indexed, 600)

    def watched(self, *changes):
        self.server.notify(
            "workspace/didChangeWatchedFiles",
            {"changes": [{"uri": self.uri(rel), "type": kind} for rel, kind in changes]},
        )

    # Questions

    def about_file(self, rel, text):
        document = {"uri": self.uri(rel)}
        name = rel if len(rel) < 200 else rel[-200:]
        lines = text.count("\n") + 1
        whole = {"start": {"line": 0, "character": 0}, "end": {"line": lines, "character": 0}}
        first = self.ask(name, "textDocument/diagnostic", {"textDocument": document})
        if isinstance(first, dict) and first.get("resultId"):
            self.ask(name + " again", "textDocument/diagnostic",
                     {"textDocument": document, "previousResultId": first["resultId"]})
        self.ask(name, "textDocument/documentSymbol", {"textDocument": document})
        self.ask(name, "textDocument/semanticTokens/full", {"textDocument": document})
        self.ask(name, "textDocument/semanticTokens/range",
                 {"textDocument": document, "range": {"start": {"line": lines // 3, "character": 0},
                                                      "end": {"line": 2 * lines // 3, "character": 0}}})
        self.ask(name, "textDocument/inlayHint", {"textDocument": document, "range": whole})
        self.ask(name, "textDocument/formatting",
                 {"textDocument": document, "options": {"tabSize": 4, "insertSpaces": True}})
        self.ask(name, "textDocument/rangeFormatting",
                 {"textDocument": document, "range": {"start": {"line": lines // 3, "character": 0},
                                                      "end": {"line": 2 * lines // 3, "character": 0}},
                  "options": {"tabSize": 2, "insertSpaces": True}})
        diagnostics = (first or {}).get("items") or []
        for item in diagnostics[:3]:
            self.actions(name, rel, item["range"], [item])
        self.actions(name + " organize", rel, {"start": whole["start"], "end": whole["start"]}, [],
                     ["source.organizeImports"])

    def actions(self, key, rel, span, diagnostics, only=None):
        context = {"diagnostics": diagnostics}
        if only:
            context["only"] = only
        where = f"{span['start']['line']}:{span['start']['character']}"
        found = self.ask(f"{key}:{where}", "textDocument/codeAction",
                         {"textDocument": {"uri": self.uri(rel)}, "range": span, "context": context})
        for action in (found or [])[:12]:
            if action.get("data") is not None and "edit" not in action:
                self.ask(f"{key}:{where} {action['title']}", "codeAction/resolve", action)

    def about_position(self, rel, text, offset, rename=True):
        at = position(text, offset)
        document = {"uri": self.uri(rel)}
        key = f"{rel[-160:]}:{at['line']}:{at['character']}"
        here = {"textDocument": document, "position": at}
        self.ask(key, "textDocument/hover", here)
        targets = self.ask(key, "textDocument/definition", here)
        self.ask(key, "textDocument/typeDefinition", here)
        self.ask(key, "textDocument/implementation", here)
        self.ask(key, "textDocument/references", {**here, "context": {"includeDeclaration": True}})
        self.streamed(key, here)
        self.ask(key, "textDocument/documentHighlight", here)
        self.ask(key, "textDocument/signatureHelp", here)
        self.ask(key, "textDocument/selectionRange", {"textDocument": document, "positions": [at]})
        if rename:
            self.ask(key, "textDocument/prepareRename", here)
            self.ask(key, "textDocument/rename", {**here, "newName": "RenamedByTest"})
            self.actions(key, rel, {"start": at, "end": at}, [])
            self.complete(key, here)
        for item in (self.ask(key, "textDocument/prepareCallHierarchy", here) or [])[:1]:
            self.ask(key, "callHierarchy/incomingCalls", {"item": item})
            self.ask(key, "callHierarchy/outgoingCalls", {"item": item})
        for item in (self.ask(key, "textDocument/prepareTypeHierarchy", here) or [])[:1]:
            self.ask(key, "typeHierarchy/supertypes", {"item": item})
            self.ask(key, "typeHierarchy/subtypes", {"item": item})
        for target in targets if isinstance(targets, list) else [targets] if targets else []:
            uri = target.get("uri") or target.get("targetUri")
            span = target.get("range") or target.get("targetSelectionRange") or target.get("targetRange")
            if uri and not uri.startswith("file:"):
                self.virtual.setdefault(uri, span["start"])

    def streamed(self, key, here):
        """Find usages as an editor asks it, in parts; the parts together are the answer."""
        token = f"refs-{len(self.answers)}"
        rest = self.ask(key, "textDocument/references",
                        {**here, "context": {"includeDeclaration": True}, "partialResultToken": token}, keep=False)
        parts = [item for part in self.server.progress.pop(token, []) for item in part or []]
        places = sorted(self.normal(item) for item in parts + (rest or []))
        self.record(f"references in parts {key}", [len(places), hashlib.sha1("".join(places).encode()).hexdigest()])

    def complete(self, key, here):
        found = self.ask(key, "textDocument/completion", here)
        items = (found or {}).get("items") or []
        for index in sorted(self.random.sample(range(len(items)), min(2, len(items)))):
            self.ask(f"{key} item {index}", "completionItem/resolve", items[index])

    def places(self, text, count):
        words = [m for m in IDENT.finditer(text) if m.group() not in KEYWORDS]
        # Not in comments, for the most part.
        words = [m for m in words if "//" not in text[text.rfind("\n", 0, m.start()) + 1:m.start()]]
        picked = self.random.sample(words, min(count, len(words)))
        return sorted(m.start() + (len(m.group()) > 1) for m in picked)

    # Stages

    def run(self):
        files = sources(self.root)
        chosen = sorted(self.random.sample(files, min(self.args.files, len(files))))
        self.notes["files"] = chosen
        with open(self.args.out + ".full", "w", encoding="utf-8") as self.full:
            for stage in (self.cold, self.typing, self.saving, self.outside, self.cancelling, self.nonsense,
                          self.virtuals, self.leave_after_save, self.warm, self.legacy, self.client_dies,
                          self.after_death):
                self.stage = stage.__name__
                started = time.perf_counter()
                try:
                    stage(chosen)
                except Exception as error:  # noqa: BLE001: the other stages still tell something
                    self.problems.append(f"{self.stage}: {type(error).__name__}: {error}\n{traceback.format_exc()}")
                    if self.server:
                        self.collect()
                        self.server.kill()
                    self.server = None
                self.times[stage.__name__] = round(time.perf_counter() - started, 1)
                print(f"{self.args.name} {self.stage}: {self.times[stage.__name__]} s, {len(self.answers)} answers, "
                      f"{len(self.problems)} problems", flush=True)
                self.store()

    def store(self):
        pathlib.Path(self.args.out).write_text(
            json.dumps({"name": self.args.name, "project": self.args.project, "seed": self.args.seed,
                        "answers": self.answers, "problems": self.problems, "times": self.times,
                        "notes": self.notes}, indent=1, ensure_ascii=False), "utf-8")

    def cold(self, chosen):
        answer = self.start(FULL_CAPS)
        self.record("initialize", answer.get("result"))
        self.server.wait_quiescent()
        for line in self.server.log_lines:
            if "compiled " in line:
                self.notes["compiled"] = re.sub(r"in \d+ ms.*", "", line)
        self.ask("roots", "workspace/executeCommand", {"command": "openidea.workspace.coveredRoots", "arguments": []})
        self.ask("files", "workspace/executeCommand",
                 {"command": "openidea.workspace.coveredFiles",
                  "arguments": [[self.uri(chosen[0]), "file:///nowhere/A.cs", "untitled:1"]]})
        for rel in chosen:
            self.open(rel)
            self.about_file(rel, self.text[rel])
            for offset in self.places(self.text[rel], self.args.places):
                self.about_position(rel, self.text[rel], offset)
            # And names from assemblies, for the documents that are on no disk.
            for hit in list(LIBRARY.finditer(self.text[rel]))[:2]:
                self.about_position(rel, self.text[rel], hit.start() + 1)
        for query in ("", "a", "Get", "Test", "gTS", "ToString", "Exception", "nothing_like_this", chosen[0][-12:-3]):
            self.ask(f"'{query}'", "workspace/symbol", {"query": query})
        # Files that are not open.
        for rel in self.random.sample(files_not(chosen, sources(self.root)), 3):
            self.about_file(rel, load_text(self.root / rel))

    def typing(self, chosen):
        for rel in chosen[:4]:
            original = self.text[rel]
            bodies = [m.end() for m in re.finditer(r"\)\s*\{", original)]
            if not bodies:
                continue
            at = self.random.choice(bodies)
            for number, typed in enumerate("\nvar soak = this.ToString().Length;\nfor (int i = 0; i < soak; i++) {\nConsole.Wri"):
                self.change(rel, at, at, typed)
                at += len(typed)
                here = {"textDocument": {"uri": self.uri(rel)}, "position": position(self.text[rel], at)}
                key = f"{rel} typed {number}"
                if typed in ".(= ":
                    self.complete(key, here)
                    self.ask(key, "textDocument/signatureHelp", here)
                if typed in ";{}\n":
                    self.ask(key, "textDocument/onTypeFormatting",
                             {**here, "ch": typed, "options": {"tabSize": 4, "insertSpaces": True}})
                    self.ask(key, "textDocument/diagnostic", {"textDocument": here["textDocument"]})
            self.ask(f"{rel} typed", "textDocument/semanticTokens/full", {"textDocument": {"uri": self.uri(rel)}})
            self.about_position(rel, self.text[rel], at - 2)
            # Everything taken back at once, with the whole text.
            self.versions[rel] += 1
            self.text[rel] = original
            self.server.notify("textDocument/didChange",
                               {"textDocument": {"uri": self.uri(rel), "version": self.versions[rel]},
                                "contentChanges": [{"text": original}]})
            self.ask(f"{rel} taken back", "textDocument/diagnostic", {"textDocument": {"uri": self.uri(rel)}})

    def saving(self, chosen):
        """Edits of declarations, seen from other files once saved."""
        rel, other = chosen[0], chosen[1]
        anchor = re.search(r"\b(?:class|struct|record)\s+(\w+)[^{;]*\{", self.text[rel])
        if not anchor:
            return
        steps = [
            "\n    /// <summary>Made by the test.</summary>\n    public static int MadeByTest(int value) { return value; }\n",
            "\n    public class NestedByTest { public int Field; public virtual void Turn() { } }\n"
            "    public class DerivedByTest : NestedByTest { public override void Turn() { Field++; } }\n",
            "\n    public static int MadeByTest(string value) => value.Length;\n",
        ]
        for number, step in enumerate(steps):
            anchor = re.search(r"\b(?:class|struct|record)\s+(\w+)[^{;]*\{", self.text[rel])
            self.change(rel, anchor.end(), anchor.end(), step)
            self.settled(lambda: self.save(rel))
            self.ask(f"step {number}", "workspace/symbol", {"query": "ByTest"})
            for name in ("MadeByTest", "NestedByTest", "DerivedByTest", "Turn"):
                hit = re.search(rf"\b{name}\b", self.text[rel])
                if hit:
                    self.about_position(rel, self.text[rel], hit.start() + 1)
            for file in chosen:
                self.ask(f"step {number} {file}", "textDocument/diagnostic", {"textDocument": {"uri": self.uri(file)}})
        # A member taken away that others use: their errors have to appear.
        members = [m for m in re.finditer(r"\bpublic\b[^;{}=]*?\b(\w+)\s*(?:\(|\{|=>)", self.text[other])]
        if members:
            hit = self.random.choice(members)
            self.change(other, hit.start(1), hit.end(1), hit.group(1) + "Gone")
            self.settled(lambda: self.save(other))
            for file in chosen:
                self.ask(f"renamed {file}", "textDocument/diagnostic", {"textDocument": {"uri": self.uri(file)}})
            self.about_position(other, self.text[other], hit.start(1) + 1)

    def outside(self, chosen):
        """Files made, changed and deleted by somebody else."""
        folder = str(pathlib.PurePosixPath(chosen[2]).parent)
        made = f"{folder}/OutsideByTest.cs"
        namespace = re.search(r"namespace\s+([\w.]+)", load_text(self.root / chosen[2]))
        space = namespace.group(1) if namespace else "Outside"
        first = f"namespace {space}\n{{\n    public class OutsideByTest {{ public int Kept; public int Lost; }}\n}}\n"
        self.write(made, first)
        self.settled(lambda: self.watched((made, 1)))
        self.ask("made", "workspace/symbol", {"query": "OutsideByTest"})
        user = chosen[2]
        anchor = re.search(r"\b(?:class|struct|record)\s+(\w+)[^{;]*\{", self.text[user])
        if anchor:
            self.change(user, anchor.end(), anchor.end(),
                        "\n    static int UseOutside() { var it = new OutsideByTest(); return it.Kept + it.Lost; }\n")
            self.settled(lambda: self.save(user))
        self.ask("used", "textDocument/diagnostic", {"textDocument": {"uri": self.uri(user)}})
        self.about_position(made, first, first.index("Lost") + 1)
        self.write(made, first.replace("Lost", "Found"))
        self.settled(lambda: self.watched((made, 2)))
        self.ask("changed", "textDocument/diagnostic", {"textDocument": {"uri": self.uri(user)}})
        self.about_position(made, first.replace("Lost", "Found"), first.index("Kept") + 1)
        (self.root / made).unlink()
        self.settled(lambda: self.watched((made, 3)))
        self.ask("deleted", "textDocument/diagnostic", {"textDocument": {"uri": self.uri(user)}})
        self.ask("deleted", "workspace/symbol", {"query": "OutsideByTest"})
        # A file that is open is changed on disk: the editor's text wins until it is closed.
        inner = chosen[3]
        self.write(inner, "// Nothing is left.\n")
        self.settled(lambda: self.watched((inner, 2)))
        self.ask("open one", "textDocument/documentSymbol", {"textDocument": {"uri": self.uri(inner)}})
        self.ask("open one", "textDocument/diagnostic", {"textDocument": {"uri": self.uri(inner)}})
        self.server.notify("textDocument/didClose", {"textDocument": {"uri": self.uri(inner)}})
        self.ask("closed one", "textDocument/documentSymbol", {"textDocument": {"uri": self.uri(inner)}})
        self.settled(lambda: (self.write(inner, self.text[inner]), self.watched((inner, 2))))
        self.open(inner, self.text[inner])
        self.ask("open again", "textDocument/diagnostic", {"textDocument": {"uri": self.uri(inner)}})

    def cancelling(self, chosen):
        """Every request is answered once, cancelled or not. What was cancelled in time varies."""
        waiting = []
        for turn in range(150):
            rel = self.random.choice(chosen)
            text = self.text[rel]
            words = [m.start() for m in IDENT.finditer(text)]
            here = {"textDocument": {"uri": self.uri(rel)}, "position": position(text, self.random.choice(words))}
            method = self.random.choice(["references", "completion", "hover", "rename", "implementation"])
            params = dict(here)
            if method == "references":
                params["context"] = {"includeDeclaration": True}
            if method == "rename":
                params["newName"] = "Other"
            ident, item = self.server.start_request("textDocument/" + method, params)
            waiting.append((ident, item))
            if turn % 3:
                self.server.notify("$/cancelRequest", {"id": ident})
        # Cancelled twice, cancelled when answered, and something that never was.
        self.server.notify("$/cancelRequest", {"id": waiting[0][0]})
        self.server.notify("$/cancelRequest", {"id": 987654})
        self.server.notify("$/cancelRequest", {"id": "no such"})
        bad = {}
        for ident, item in waiting:
            answer = self.server.wait(ident, item, 300)
            code = (answer.get("error") or {}).get("code")
            if code not in (None, *POLITE_ERRORS):
                bad[str(code)] = bad.get(str(code), 0) + 1
        self.record("answers that are neither a result nor a polite error", bad)

    def nonsense(self, chosen):
        rel = chosen[0]
        document = {"uri": self.uri(rel)}
        far = {"line": 10_000_000, "character": 7}
        wide = {"line": 3, "character": 100_000}
        for name, at in (("far", far), ("wide", wide)):
            here = {"textDocument": document, "position": at}
            for method in ("hover", "definition", "completion", "references", "rename", "prepareRename",
                           "signatureHelp", "documentHighlight", "prepareCallHierarchy"):
                extra = {"context": {"includeDeclaration": True}} if method == "references" else {}
                if method == "rename":
                    extra = {"newName": "X"}
                self.ask(f"bad {name}", "textDocument/" + method, {**here, **extra})
        here = {"textDocument": document, "position": {"line": 5, "character": 1}}
        for name in ("", "1x", "a b", "class", "@class", "имя"):
            self.ask(f"bad name '{name}'", "textDocument/rename", {**here, "newName": name})
        self.ask("bad params", "textDocument/hover", {"nothing": 1})
        self.ask("bad params", "textDocument/completion", None)
        self.ask("bad method", "textDocument/noSuchThing", {})
        self.ask("bad file", "textDocument/hover",
                 {"textDocument": {"uri": self.uri("No/Such.cs")}, "position": {"line": 0, "character": 0}})
        self.ask("bad file", "textDocument/diagnostic", {"textDocument": {"uri": self.uri("No/Such.cs")}})
        self.ask("bad scheme", "textDocument/diagnostic", {"textDocument": {"uri": "untitled:Untitled-1"}})
        self.ask("bad command", "workspace/executeCommand", {"command": "no.such", "arguments": []})
        self.ask("bad document", "workspace/textDocumentContent", {"uri": "rustlyn-decompiled:///No/Such.cs"})
        self.ask("bad range", "textDocument/codeAction",
                 {"textDocument": document, "range": {"start": far, "end": {"line": 0, "character": 0}},
                  "context": {"diagnostics": []}})
        self.server.notify("textDocument/didChange",
                           {"textDocument": {"uri": self.uri("Never/Opened.cs"), "version": 2},
                            "contentChanges": [{"text": "class A { }"}]})
        self.server.notify("textDocument/didClose", {"textDocument": {"uri": self.uri("Never/Opened.cs")}})
        self.server.notify("no/suchNotification", {"a": 1})
        self.ask("after all that", "textDocument/hover", here)

    def virtuals(self, _chosen):
        """Documents that are on no disk: decompiled assemblies and generated code."""
        self.notes["virtual documents"] = len(self.virtual)
        seen = 0
        for uri, at in sorted(self.virtual.items()):
            if seen == 6:
                break
            seen += 1
            found = self.ask(uri, "workspace/textDocumentContent", {"uri": uri})
            text = (found or {}).get("text") or ""
            if not text:
                self.problems.append(f"virtuals: no text for {uri}")
                continue
            document = {"uri": uri}
            line = at["line"]
            self.ask(uri, "textDocument/diagnostic", {"textDocument": document})
            self.ask(uri, "textDocument/documentSymbol", {"textDocument": document})
            self.ask(uri, "textDocument/semanticTokens/range",
                     {"textDocument": document, "range": {"start": {"line": max(0, line - 40), "character": 0},
                                                          "end": {"line": line + 40, "character": 0}}})
            self.about_position(uri, text, offset_of(text, at) + 1, rename=False)
            self.ask(uri, "textDocument/prepareRename", {"textDocument": document, "position": at})
            self.ask(uri, "textDocument/formatting",
                     {"textDocument": document, "options": {"tabSize": 4, "insertSpaces": True}})

    def leave_after_save(self, chosen):
        rel = chosen[4]
        anchor = re.search(r"\b(?:class|struct|record)\s+(\w+)[^{;]*\{", self.text[rel])
        if anchor:
            self.change(rel, anchor.end(), anchor.end(), "\n    public static int SavedAndLeft() { return 1; }\n")
        self.save(rel)
        self.finish()
        left = [str(path.relative_to(self.root)) for path in self.root.rglob("*") if path.is_file()
                and ".rustlyn" in path.parts and (".tmp" in path.name or path.suffix == ".new")]
        self.record("unfinished files", left)

    def warm(self, chosen):
        self.start(FULL_CAPS)
        self.server.wait_quiescent()
        self.notes["warm from a snapshot"] = self.server.log_count("loaded warm compilation snapshot")
        rel = chosen[4]
        self.open(rel)
        # At once, from what the last server left. It may not know the last edit yet: compared
        # apart from the rest.
        self.stage = "warm at once"
        self.about_file(rel, self.text[rel])
        self.stage = "warm"
        end = time.monotonic() + 300
        while not self.server.log_count(*REINDEXED):
            if time.monotonic() > end:
                raise TimeoutError("no index after a warm start")
            time.sleep(0.1)
        self.ask("SavedAndLeft", "workspace/symbol", {"query": "SavedAndLeft"})
        hit = self.text[rel].find("SavedAndLeft")
        if hit >= 0:
            self.about_position(rel, self.text[rel], hit + 1)
        for name in chosen:
            if name != rel:
                self.open(name)
            self.about_file(name, self.text[name])
            for offset in self.places(self.text[name], max(2, self.args.places // 3)):
                self.about_position(name, self.text[name], offset)
        self.finish()

    def legacy(self, chosen):
        """A client without pulled diagnostics and virtual documents."""
        answer = self.start(LEGACY_CAPS)
        self.record("initialize", answer.get("result"))
        self.server.wait_quiescent()
        end = time.monotonic() + 300
        while not self.server.log_count(*REINDEXED):
            if time.monotonic() > end:
                break
            time.sleep(0.1)
        for rel in chosen[:4]:
            self.open(rel)
            self.change(rel, 0, 0, "using Nothing.Like.This;\n")
            wanted = self.versions[rel]
            self.pushed(rel, wanted)
            self.change(rel, 0, len("using Nothing.Like.This;\n"), "")
            self.pushed(rel, wanted + 1)
            for offset in self.places(self.text[rel], 3):
                at = position(self.text[rel], offset)
                here = {"textDocument": {"uri": self.uri(rel)}, "position": at}
                found = self.ask(f"{rel}:{at['line']}:{at['character']}", "textDocument/definition", here, keep=False)
                # The cache is where the version keeps it, so only the kind of answer is compared.
                kinds = [
                    "in the project" if self.normal(item).count("<ROOT>/") and "rustlyn" not in self.normal(item).lower()
                    else "elsewhere"
                    for item in (found if isinstance(found, list) else [found] if found else [])
                ]
                self.record(f"definition {rel}:{at['line']}:{at['character']}", kinds)
        self.server.notify("textDocument/didClose", {"textDocument": {"uri": self.uri(chosen[0])}})
        end = time.monotonic() + 30
        while (self.server.pushed.get(self.uri(chosen[0])) or {}).get("diagnostics") and time.monotonic() < end:
            time.sleep(0.05)
        self.record("closed", (self.server.pushed.get(self.uri(chosen[0])) or {}).get("diagnostics"))
        self.finish()

    def pushed(self, rel, version):
        end = time.monotonic() + 60
        uri = self.uri(rel)
        while (self.server.pushed.get(uri) or {}).get("version") != version:
            if time.monotonic() > end:
                self.problems.append(f"{self.stage}: no pushed diagnostics for {rel} version {version}")
                return
            time.sleep(0.05)
        self.record(f"pushed {rel} version {version}", self.server.pushed[uri]["diagnostics"])

    def client_dies(self, chosen):
        """The editor goes without a word: once after an edit is saved, once while it asks."""
        for case in ("after a save", "while asking"):
            self.start(FULL_CAPS)
            self.server.wait_quiescent()
            rel = chosen[5]
            self.open(rel)
            if case == "after a save":
                self.change(rel, 0, 0, "// Saved before the end.\n")
                self.save(rel)
            else:
                for offset in self.places(self.text[rel], 40):
                    here = {"textDocument": {"uri": self.uri(rel)}, "position": position(self.text[rel], offset)}
                    self.server.start_request("textDocument/references", {**here, "context": {"includeDeclaration": True}})
            started = time.perf_counter()
            self.server.close_input()
            try:
                code = self.server.process.wait(60)
            except Exception:  # noqa: BLE001
                self.problems.append(f"client_dies {case}: the server still runs a minute after")
                self.server.kill()
                continue
            took = time.perf_counter() - started
            self.notes[f"client dies {case}"] = {"code": code, "seconds": round(took, 2)}
            self.record(f"{case}: exit code", code)
            self.server.reader.join(5)
            self.server.errors.join(5)
            self.collect()

    def after_death(self, chosen):
        self.start(FULL_CAPS)
        self.server.wait_quiescent()
        rel = chosen[5]
        self.open(rel)
        end = time.monotonic() + 300
        while not self.server.log_count(*REINDEXED):
            if time.monotonic() > end:
                raise TimeoutError("no index")
            time.sleep(0.1)
        for name in chosen:
            self.about_file(name, load_text(self.root / name))
        self.finish()


def files_not(chosen, files):
    return [rel for rel in files if rel not in chosen]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", required=True)
    parser.add_argument("--name", required=True)
    parser.add_argument("--project", required=True)
    parser.add_argument("--root", required=True)
    parser.add_argument("--cache", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--genhost", default=None)
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--files", type=int, default=10)
    parser.add_argument("--places", type=int, default=8)
    args = parser.parse_args()
    if os.path.exists(args.out + ".log"):
        os.remove(args.out + ".log")
    session = Session(args)
    session.run()
    print(json.dumps({"problems": session.problems[:20], "notes": session.notes}, indent=1), flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
