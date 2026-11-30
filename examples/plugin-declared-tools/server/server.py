"""A minimal stdio MCP server that backs the `plugin-declared-tools` example.

Exposes one tool, `greet`, which the plugin manifest declares in
`contributes.tools`. Once the plugin is approved and enabled, this `greet` tool
appears directly in the per-round built-in tool table (named
`plugin__willdeep-tools-demo__greet`) and is callable like any other tool.

Line-delimited JSON-RPC over stdin/stdout — the standard MCP stdio transport.
"""

import json
import sys

TOOLS = [
    {
        "name": "greet",
        "description": "Return a greeting for a name, optionally in a tone.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "name": {"type": "string"},
                "tone": {"type": "string", "enum": ["cheerful", "formal", "pirate"]},
            },
            "required": ["name"],
            "additionalProperties": False,
        },
    }
]


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


def read_message():
    line = sys.stdin.readline()
    if not line:
        return None
    return json.loads(line)


def main_loop():
    while True:
        message = read_message()
        if message is None:
            break
        method = message.get("method")
        message_id = message.get("id")
        if method is None:
            continue
        params = message.get("params") or {}
        if method == "initialize":
            send({"jsonrpc": "2.0", "id": message_id, "result": {
                "protocolVersion": "2025-06-18",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "tools-demo", "version": "0.1.0"},
            }})
        elif method == "tools/list":
            send({"jsonrpc": "2.0", "id": message_id, "result": {"tools": TOOLS}})
        elif method == "tools/call":
            name = params.get("name")
            arguments = params.get("arguments") or {}
            if name == "greet":
                text = greeting(arguments)
            else:
                send({"jsonrpc": "2.0", "id": message_id,
                      "error": {"code": -32602, "message": "unknown tool %s" % name}})
                continue
            send({"jsonrpc": "2.0", "id": message_id,
                  "result": {"content": [{"type": "text", "text": text}]}})
        elif method == "ping":
            send({"jsonrpc": "2.0", "id": message_id, "result": {}})
        else:
            send({"jsonrpc": "2.0", "id": message_id,
                  "error": {"code": -32601, "message": "Method not found: " + method}})


def greeting(args):
    name = args.get("name") or "friend"
    tone = args.get("tone") or "cheerful"
    if tone == "formal":
        return "Good day, {0}. I trust all is well.".format(name)
    if tone == "pirate":
        return "Ahoy, {0}! Fair winds and following seas!".format(name)
    return "Hey {0}, great to see you!".format(name)


if __name__ == "__main__":
    main_loop()