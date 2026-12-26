"""A server with a planted defect: stands between the client and the real one and spoils what it says.

    python planted.py MODE EXE ARGUMENTS...

wrong    every 20th answer about a place in a file is one line off
order    lists of implementations come backwards
twice    every 50th answer is sent twice
silent   the 300th request is never answered
dies     ends after 300 requests
"""

import json
import os
import subprocess
import sys
import threading


def frames(stream):
    while True:
        length = None
        while True:
            line = stream.readline()
            if not line:
                return
            if line in (b"\r\n", b"\n"):
                break
            if line.lower().startswith(b"content-length:"):
                length = int(line.split(b":", 1)[1])
        yield stream.read(length)


def main():
    mode, exe, *arguments = sys.argv[1:]
    child = subprocess.Popen([exe, *arguments], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    asked = {}
    counts = {"answers": 0}

    def there():
        out = sys.stdout.buffer
        for body in frames(child.stdout):
            message = json.loads(body)
            copies = 1
            if "id" in message and "method" not in message:
                counts["answers"] += 1
                method = asked.pop(message["id"], "")
                result = message.get("result")
                if mode == "wrong" and counts["answers"] % 20 == 0 and method.endswith(("hover", "documentHighlight", "references")):
                    for item in result if isinstance(result, list) else [result] if result else []:
                        if isinstance(item.get("range"), dict):
                            item["range"]["start"]["line"] += 1
                if mode == "order" and method.endswith("implementation") and isinstance(result, list):
                    result.reverse()
                if mode == "twice" and counts["answers"] % 50 == 0:
                    copies = 2
                if mode == "silent" and counts["answers"] == 300:
                    copies = 0
                if mode == "dies" and counts["answers"] == 300:
                    child.kill()
                    os._exit(3)
                body = json.dumps(message, ensure_ascii=False).encode("utf-8")
            for _ in range(copies):
                out.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
            out.flush()

    reader = threading.Thread(target=there)
    reader.start()
    for body in frames(sys.stdin.buffer):
        message = json.loads(body)
        if "id" in message and "method" in message:
            asked[message["id"]] = message["method"]
        child.stdin.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
        child.stdin.flush()
    child.stdin.close()
    reader.join()
    sys.exit(child.wait())


if __name__ == "__main__":
    main()
