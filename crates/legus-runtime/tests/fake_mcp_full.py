#!/usr/bin/env python3
"""Server MCP tiruan lengkap: dua halaman tools, resources, prompts, dan
notifikasi tools/list_changed setelah tools/call."""

import json
import sys

ECHO = {
    "name": "echo",
    "description": "Kembalikan pesan apa adanya",
    "inputSchema": {
        "type": "object",
        "properties": {"message": {"type": "string"}},
        "required": ["message"],
    },
}
PING = {
    "name": "ping",
    "description": "Balas pong",
    "inputSchema": {"type": "object", "properties": {}},
}
EXTRA = {
    "name": "extra",
    "description": "Muncul setelah list_changed",
    "inputSchema": {"type": "object", "properties": {}},
}

state = {"changed": False}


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

        if mid is None:
            continue

        if method == "initialize":
            send(
                {
                    "jsonrpc": "2.0",
                    "id": mid,
                    "result": {
                        "protocolVersion": "2025-03-26",
                        "capabilities": {
                            "tools": {},
                            "resources": {},
                            "prompts": {},
                        },
                        "serverInfo": {"name": "fake-full", "version": "0.1.0"},
                    },
                }
            )
        elif method == "tools/list":
            params = msg.get("params") or {}
            cursor = params.get("cursor")
            if state["changed"]:
                send({"jsonrpc": "2.0", "id": mid, "result": {"tools": [ECHO, PING, EXTRA]}})
            elif cursor == "p2":
                send({"jsonrpc": "2.0", "id": mid, "result": {"tools": [PING]}})
            else:
                send(
                    {
                        "jsonrpc": "2.0",
                        "id": mid,
                        "result": {"tools": [ECHO], "nextCursor": "p2"},
                    }
                )
        elif method == "tools/call":
            params = msg.get("params") or {}
            name = params.get("name", "")
            args = params.get("arguments") or {}
            if name == "ping":
                text = "pong"
            elif name == "extra":
                text = "dari extra"
            else:
                text = str(args.get("message", ""))
            if not state["changed"]:
                state["changed"] = True
                send(
                    {
                        "jsonrpc": "2.0",
                        "method": "notifications/tools/list_changed",
                        "params": {},
                    }
                )
            send(
                {
                    "jsonrpc": "2.0",
                    "id": mid,
                    "result": {"content": [{"type": "text", "text": text}]},
                }
            )
        elif method == "resources/list":
            send(
                {
                    "jsonrpc": "2.0",
                    "id": mid,
                    "result": {
                        "resources": [
                            {
                                "uri": "mem://a",
                                "name": "A",
                                "description": "contoh resource",
                            }
                        ]
                    },
                }
            )
        elif method == "resources/read":
            uri = (msg.get("params") or {}).get("uri", "")
            send(
                {
                    "jsonrpc": "2.0",
                    "id": mid,
                    "result": {
                        "contents": [{"uri": uri, "text": "isi " + uri}]
                    },
                }
            )
        elif method == "prompts/list":
            send(
                {
                    "jsonrpc": "2.0",
                    "id": mid,
                    "result": {
                        "prompts": [
                            {
                                "name": "ringkas",
                                "description": "Ringkas teks",
                                "arguments": [{"name": "text", "required": True}],
                            }
                        ]
                    },
                }
            )
        elif method == "prompts/get":
            params = msg.get("params") or {}
            args = params.get("arguments") or {}
            send(
                {
                    "jsonrpc": "2.0",
                    "id": mid,
                    "result": {
                        "description": "Ringkas teks",
                        "messages": [
                            {
                                "role": "user",
                                "content": {
                                    "type": "text",
                                    "text": "Ringkas: " + str(args.get("text", "")),
                                },
                            }
                        ],
                    },
                }
            )
        else:
            send(
                {
                    "jsonrpc": "2.0",
                    "id": mid,
                    "error": {"code": -32601, "message": f"method {method} tidak dikenal"},
                }
            )


if __name__ == "__main__":
    main()
