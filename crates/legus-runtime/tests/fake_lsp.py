#!/usr/bin/env python3
"""Server LSP tiruan untuk pengujian: menjawab initialize, didOpen, definition,
references, dan mengirim satu diagnostik. Tidak butuh rust-analyzer."""

import json
import sys


def read_message():
    length = 0
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        if line in (b"\r\n", b"\n"):
            break
        if line.lower().startswith(b"content-length:"):
            length = int(line.split(b":", 1)[1].strip())
    if not length:
        return None
    return json.loads(sys.stdin.buffer.read(length))


def send(msg):
    body = json.dumps(msg).encode("utf-8")
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body))
    sys.stdout.buffer.write(body)
    sys.stdout.buffer.flush()


def main():
    while True:
        msg = read_message()
        if msg is None:
            break
        method = msg.get("method", "")
        mid = msg.get("id")

        if method == "initialize":
            send({"jsonrpc": "2.0", "id": mid, "result": {"capabilities": {}}})
        elif method == "textDocument/didOpen":
            uri = msg["params"]["textDocument"]["uri"]
            send(
                {
                    "jsonrpc": "2.0",
                    "method": "textDocument/publishDiagnostics",
                    "params": {
                        "uri": uri,
                        "diagnostics": [
                            {
                                "range": {
                                    "start": {"line": 0, "character": 0},
                                    "end": {"line": 0, "character": 1},
                                },
                                "message": "unused variable: `x`",
                                "severity": 2,
                            }
                        ],
                    },
                }
            )
        elif method == "textDocument/didChange":
            uri = msg["params"]["textDocument"]["uri"]
            send(
                {
                    "jsonrpc": "2.0",
                    "method": "textDocument/publishDiagnostics",
                    "params": {"uri": uri, "diagnostics": []},
                }
            )
        elif method == "textDocument/definition":
            uri = msg["params"]["textDocument"]["uri"]
            send(
                {
                    "jsonrpc": "2.0",
                    "id": mid,
                    "result": [
                        {
                            "uri": uri,
                            "range": {
                                "start": {"line": 2, "character": 4},
                                "end": {"line": 2, "character": 5},
                            },
                        }
                    ],
                }
            )
        elif method == "textDocument/references":
            uri = msg["params"]["textDocument"]["uri"]
            send(
                {
                    "jsonrpc": "2.0",
                    "id": mid,
                    "result": [
                        {
                            "uri": uri,
                            "range": {
                                "start": {"line": 1, "character": 8},
                                "end": {"line": 1, "character": 9},
                            },
                        }
                    ],
                }
            )
        elif method == "shutdown":
            send({"jsonrpc": "2.0", "id": mid, "result": None})
        elif method == "exit":
            break
        elif mid is not None:
            send({"jsonrpc": "2.0", "id": mid, "result": None})


if __name__ == "__main__":
    main()
