"""A small LSP client over stdio that also checks the protocol. Standard library only."""

import json
import os
import pathlib
import queue
import subprocess
import threading
import time
import urllib.parse

# Methods the server may send without being asked.
KNOWN_NOTIFICATIONS = {
    "experimental/serverStatus",
    "$/progress",
    "textDocument/publishDiagnostics",
    "window/logMessage",
    "window/showMessage",
}
KNOWN_SERVER_REQUESTS = {
    "client/registerCapability",
    "window/workDoneProgress/create",
    "workspace/diagnostic/refresh",
    "workspace/semanticTokens/refresh",
    "workspace/inlayHint/refresh",
    "workspace/codeLens/refresh",
}
# Errors that are a proper answer: cancelled, content modified, server cancelled, request failed.
POLITE_ERRORS = {-32800, -32801, -32802, -32803}

FULL_CAPS = {
    "window": {"workDoneProgress": True},
    "workspace": {
        "workspaceEdit": {
            "documentChanges": True,
            "resourceOperations": ["create", "rename", "delete"],
        },
        "didChangeWatchedFiles": {"dynamicRegistration": True},
        "diagnostics": {"refreshSupport": True},
        "semanticTokens": {"refreshSupport": True},
        "inlayHint": {"refreshSupport": True},
        "codeLens": {"refreshSupport": True},
        "textDocumentContent": {"dynamicRegistration": True},
    },
    "textDocument": {
        "diagnostic": {},
        "definition": {"linkSupport": True},
        "documentSymbol": {"hierarchicalDocumentSymbolSupport": True},
        "completion": {"completionItem": {"snippetSupport": True}},
        "semanticTokens": {"requests": {"range": True, "full": {"delta": True}}},
    },
    "experimental": {"serverStatusNotification": True},
}

# An old client: diagnostics are pushed, no virtual documents.
LEGACY_CAPS = {"experimental": {"serverStatusNotification": True}}


def uri_of(path):
    path = os.path.abspath(path).replace("\\", "/")
    if not path.startswith("/"):
        path = "/" + path
    return "file://" + urllib.parse.quote(path, safe="/:")


class Pending:
    __slots__ = ("method", "sent", "event", "answer", "took")

    def __init__(self, method):
        self.method = method
        self.sent = time.perf_counter()
        self.event = threading.Event()
        self.answer = None
        self.took = None


class Server:
    """One running server. `problems` collects everything that is not proper protocol."""

    def __init__(self, exe, args=(), env=None, log=None):
        self.problems = []
        self.lock = threading.Lock()
        self.pending = {}
        self.done = set()
        self.next_id = 1
        self.progress = {}
        self.pushed = {}
        self.push_count = 0
        self.refreshes = 0
        self.quiescent = threading.Event()
        self.log_lines = []
        self.log_file = open(log, "ab") if log else None
        self.closed = threading.Event()
        full_env = dict(os.environ)
        full_env.update(env or {})
        self.process = subprocess.Popen(
            [*str(exe).split("|"), "--stdio", *map(str, args)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=full_env,
        )
        # Written by a thread of its own: a client that writes where it reads stops both sides
        # as soon as both pipes are full.
        self.outgoing = queue.Queue()
        self.writer = threading.Thread(target=self._write, daemon=True)
        self.writer.start()
        self.reader = threading.Thread(target=self._read, daemon=True)
        self.reader.start()
        self.errors = threading.Thread(target=self._read_log, daemon=True)
        self.errors.start()

    # Reading

    def _problem(self, text):
        with self.lock:
            self.problems.append(text[:600])

    def _read_log(self):
        for raw in self.process.stderr:
            if self.log_file:
                self.log_file.write(raw)
                self.log_file.flush()
            line = raw.decode("utf-8", "replace").rstrip()
            with self.lock:
                self.log_lines.append(line)

    def _read(self):
        out = self.process.stdout
        try:
            while True:
                length = None
                saw_header = False
                while True:
                    line = out.readline()
                    if not line:
                        if saw_header:
                            self._problem("stdout ended inside a header")
                        return
                    if line in (b"\r\n", b"\n"):
                        break
                    saw_header = True
                    if line.lower().startswith(b"content-length:"):
                        length = int(line.split(b":", 1)[1])
                    elif not line.lower().startswith(b"content-type:"):
                        self._problem(f"not a header: {line!r}")
                if length is None:
                    self._problem("a frame without Content-Length")
                    return
                body = out.read(length)
                if len(body) != length:
                    self._problem("stdout ended inside a message")
                    return
                try:
                    message = json.loads(body.decode("utf-8"))
                except ValueError as error:
                    self._problem(f"not JSON: {error}: {body[:200]!r}")
                    continue
                self._take(message)
        finally:
            self.closed.set()
            with self.lock:
                waiting = list(self.pending.values())
            for item in waiting:
                item.event.set()

    def _take(self, message):
        if message.get("jsonrpc") != "2.0":
            self._problem(f"no jsonrpc 2.0: {str(message)[:200]}")
        method = message.get("method")
        if method is not None and "id" in message:
            if method not in KNOWN_SERVER_REQUESTS:
                self._problem(f"unknown request of the server: {method}")
            if method.endswith("/refresh"):
                self.refreshes += 1
            self._send({"jsonrpc": "2.0", "id": message["id"], "result": None})
            return
        if method is not None:
            params = message.get("params") or {}
            if method not in KNOWN_NOTIFICATIONS:
                self._problem(f"unknown notification: {method}")
            elif method == "experimental/serverStatus":
                if params.get("quiescent"):
                    self.quiescent.set()
            elif method == "$/progress":
                self.progress.setdefault(str(params.get("token")), []).append(params.get("value"))
            elif method == "textDocument/publishDiagnostics":
                self.pushed[params.get("uri")] = params
                self.push_count += 1
            return
        ident = message.get("id")
        with self.lock:
            item = self.pending.pop(ident, None)
            repeated = ident in self.done
            self.done.add(ident)
        if item is None:
            self._problem(f"{'second' if repeated else 'unasked'} answer to {ident}")
            return
        if ("result" in message) == ("error" in message):
            self._problem(f"{item.method}: neither or both of result and error: {str(message)[:200]}")
        item.took = time.perf_counter() - item.sent
        item.answer = message
        item.event.set()

    # Writing

    def _send(self, message):
        body = json.dumps(message, ensure_ascii=False).encode("utf-8")
        self.outgoing.put(b"Content-Length: %d\r\n\r\n" % len(body) + body)

    def _write(self):
        while True:
            frame = self.outgoing.get()
            if frame is None:
                break
            try:
                self.process.stdin.write(frame)
                self.process.stdin.flush()
            except (OSError, ValueError):
                break
        try:
            self.process.stdin.close()
        except OSError:
            pass

    def close_input(self):
        """Closes the server's input after what is waiting to be written."""
        self.outgoing.put(None)
        self.writer.join(30)

    def notify(self, method, params):
        self._send({"jsonrpc": "2.0", "method": method, "params": params})

    def start_request(self, method, params):
        item = Pending(method)
        with self.lock:
            ident = self.next_id
            self.next_id += 1
            self.pending[ident] = item
        self._send({"jsonrpc": "2.0", "id": ident, "method": method, "params": params})
        return ident, item

    def request(self, method, params, timeout=180):
        ident, item = self.start_request(method, params)
        return self.wait(ident, item, timeout)

    def wait(self, ident, item, timeout=180):
        if not item.event.wait(timeout):
            raise TimeoutError(f"{item.method} (id {ident}) had no answer in {timeout} s")
        if item.answer is None:
            raise ConnectionError(f"the server went away before it answered {item.method}")
        return item.answer

    # The life of a session

    def initialize(self, root, caps, extra=None):
        params = {
            "processId": os.getpid(),
            "rootUri": uri_of(root),
            "workspaceFolders": [{"uri": uri_of(root), "name": "workspace"}],
            "capabilities": caps,
        }
        params.update(extra or {})
        answer = self.request("initialize", params)
        self.notify("initialized", {})
        return answer

    def wait_quiescent(self, timeout=600):
        if not self.quiescent.wait(timeout):
            raise TimeoutError("the server did not become ready")

    def log_count(self, *needles):
        with self.lock:
            return sum(1 for line in self.log_lines if any(n in line for n in needles))

    def wait_log(self, needles, more_than, timeout=300):
        """Waits until the log has more than `more_than` lines with one of `needles`."""
        end = time.monotonic() + timeout
        while self.log_count(*needles) <= more_than:
            if self.closed.is_set():
                raise ConnectionError("the server went away")
            if time.monotonic() > end:
                raise TimeoutError(f"no {needles} in the log")
            time.sleep(0.05)

    def shutdown(self, timeout=60):
        """The proper way out. Returns the exit code and the seconds it took."""
        started = time.perf_counter()
        self.request("shutdown", None, timeout)
        self.notify("exit", None)
        code = self.process.wait(timeout)
        self.reader.join(5)
        self.errors.join(5)
        return code, time.perf_counter() - started

    def kill(self):
        if self.process.poll() is None:
            self.process.kill()
            self.process.wait()
        self.outgoing.put(None)

    def panics(self):
        with self.lock:
            return [line for line in self.log_lines if "panic" in line.lower()]


def load_text(path):
    data = pathlib.Path(path).read_bytes()
    if data.startswith(b"\xef\xbb\xbf"):
        data = data[3:]
    return data.decode("utf-8", "replace")
