"""A small client of rustlyn-lsp, and what the scenarios share."""
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import threading
import time

WINDOWS = os.name == "nt"
EXE = ".exe" if WINDOWS else ""
LAB = pathlib.Path(os.environ["LAB"])
results = []


def tool(version, name="cachelab"):
    return str(LAB / f"bin-{version}" / (name + EXE))


def lab(version, *args, env=None, timeout=300):
    """Runs cachelab, and gives what it printed."""
    made = dict(os.environ, **(env or {}))
    run = subprocess.run([tool(version), *map(str, args)], capture_output=True, text=True, encoding="utf-8", errors="replace", env=made, timeout=timeout)
    return run.stdout.strip() + (f" [exit {run.returncode}] {run.stderr[-600:]}" if run.returncode else "")


def field(text, name):
    found = re.search(rf"\b{name}=(\S+)", text)
    return found and found.group(1)


def say(item, name, ok, detail=""):
    results.append((item, name, ok))
    mark = {True: "PASS", False: "FAIL", None: "NOTE"}[ok]
    print(f"{mark} {item} {name}: {detail}", flush=True)


def fresh(name):
    path = LAB / "t" / name
    remove(path)
    path.mkdir(parents=True)
    return path


def remove(path):
    if os.path.lexists(path):
        shutil.rmtree(path, onexc=lambda f, p, e: (os.chmod(p, 0o700), f(p)) if os.path.lexists(p) else None)


def uri(path):
    return pathlib.Path(path).as_uri()


class Server:
    def __init__(self, version, root, base, *args, env=None, init_root=None):
        home = dict(os.environ, LOCALAPPDATA=str(base), XDG_CACHE_HOME=str(base), **(env or {}))
        self.log = []
        self.answers = {}
        self.next = 0
        self.woken = threading.Condition()
        self.root = pathlib.Path(root)
        self.process = subprocess.Popen(
            [tool(version, "rustlyn-lsp"), "--stdio", "--log-level", "debug", *map(str, args)],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=home,
        )
        threading.Thread(target=self._read, daemon=True).start()
        threading.Thread(target=self._read_log, daemon=True).start()
        self.request("initialize", {
            "processId": None,
            "rootUri": init_root or uri(self.root),
            "capabilities": {"textDocument": {"diagnostic": {"dynamicRegistration": False}}, "workspace": {}},
        }, timeout=60)
        self.notify("initialized", {})

    def _read(self):
        out = self.process.stdout
        while True:
            length = None
            while True:
                line = out.readline()
                if not line:
                    return
                if line == b"\r\n":
                    break
                if line.lower().startswith(b"content-length:"):
                    length = int(line.split(b":")[1])
            message = json.loads(out.read(length))
            with self.woken:
                if "method" in message:
                    if "id" in message:
                        self._send({"jsonrpc": "2.0", "id": message["id"], "result": None})
                else:
                    self.answers[message.get("id")] = message
                self.woken.notify_all()

    def _read_log(self):
        for line in self.process.stderr:
            with self.woken:
                self.log.append(line.decode("utf-8", "replace").rstrip())
                self.woken.notify_all()

    def _send(self, message):
        body = json.dumps(message).encode()
        try:
            self.process.stdin.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
            self.process.stdin.flush()
        except OSError:
            pass

    def notify(self, method, params):
        self._send({"jsonrpc": "2.0", "method": method, "params": params})

    def request(self, method, params, timeout=30):
        with self.woken:
            self.next += 1
            at = self.next
            self._send({"jsonrpc": "2.0", "id": at, "method": method, "params": params})
            end = time.time() + timeout
            while at not in self.answers:
                left = end - time.time()
                if left <= 0 or self.process.poll() is not None:
                    return {"lost": self.process.poll()}
                self.woken.wait(min(left, 0.5))
            answer = self.answers.pop(at)
        return answer.get("result") if "error" not in answer else {"error": answer["error"]}

    def wait(self, pattern, timeout=60, since=0):
        """The first line of the log that matches, or None."""
        end = time.time() + timeout
        with self.woken:
            while True:
                for line in self.log[since:]:
                    if re.search(pattern, line):
                        return line
                left = end - time.time()
                if left <= 0 or self.process.poll() is not None:
                    return None
                self.woken.wait(min(left, 0.5))

    def ready(self, timeout=90):
        return self.wait(r"loaded warm compilation|compiled \w+ workspace", timeout)

    def saved(self, timeout=60, since=0):
        return self.wait(r"(?i)(saved|persisted|wrote).*snapshot|snapshot.*(saved|persisted|written)", timeout, since)

    def open(self, path, text=None):
        if text is None:
            text = pathlib.Path(path).read_text(encoding="utf-8-sig")
        self.notify("textDocument/didOpen", {"textDocument": {"uri": uri(path), "languageId": "csharp", "version": 1, "text": text}})
        return text

    def save(self, path):
        self.notify("textDocument/didSave", {"textDocument": {"uri": uri(path)}})

    def watched(self, *changes):
        self.notify("workspace/didChangeWatchedFiles", {"changes": [{"uri": uri(p), "type": kind} for p, kind in changes]})

    def at(self, text, what, into=0):
        at = text.index(what) + into
        before = text[:at]
        line = before.count("\n")
        return {"line": line, "character": len(before[before.rfind("\n") + 1:].encode("utf-16-le")) // 2}

    def ask(self, method, path, position, timeout=30, **more):
        return self.request("textDocument/" + method, {"textDocument": {"uri": uri(path)}, "position": position, **more}, timeout)

    def diagnostics(self, path, timeout=60):
        answer = self.request("textDocument/diagnostic", {"textDocument": {"uri": uri(path)}}, timeout)
        if not isinstance(answer, dict) or "items" not in answer:
            return answer
        return sorted(f"{one.get('code')} {one['range']['start']['line'] + 1}:{one['range']['start']['character'] + 1} {one['message']}" for one in answer["items"])

    def stop(self, timeout=30):
        self.request("shutdown", None, timeout)
        self.notify("exit", None)
        try:
            self.process.stdin.close()
        except OSError:
            pass
        try:
            return self.process.wait(timeout)
        except subprocess.TimeoutExpired:
            self.process.kill()
            return "killed"

    def kill(self):
        self.process.kill()
        self.process.wait()


def finish():
    failed = [f"{item} {name}" for item, name, ok in results if ok is False]
    print(f"== {sum(ok is True for _, _, ok in results)} passed, {len(failed)} failed: {failed}")
    sys.stdout.flush()
