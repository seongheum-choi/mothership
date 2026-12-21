"""A stand-in for the Anthropic Messages API that plays a scripted list of tool calls.

Usage: mock-api.py <port> <steps.json>. The steps are [tool name, input] pairs; a request
gets the step after the tool results it already carries, then a closing text answer.
"""

import json
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

STEPS = json.load(open(sys.argv[2]))


def tool_results(messages):
    return sum(
        1
        for m in messages
        if isinstance(m.get("content"), list)
        for b in m["content"]
        if isinstance(b, dict) and b.get("type") == "tool_result"
    )


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.reply({})

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers.get("content-length", 0))) or b"{}")
        if "count_tokens" in self.path:
            return self.reply({"input_tokens": 1})
        n = tool_results(body.get("messages", []))
        # Only the main loop offers Bash; side requests such as a title just get text.
        tools = [t.get("name") for t in body.get("tools", [])]
        if "Bash" in tools and n < len(STEPS):
            name, given = STEPS[n]
            block, stop = {"type": "tool_use", "id": f"toolu_{n}", "name": name, "input": given}, "tool_use"
        else:
            block, stop = {"type": "text", "text": "done"}, "end_turn"
        message = {
            "id": "msg_1",
            "type": "message",
            "role": "assistant",
            "model": body.get("model", "model"),
            "content": [],
            "stop_reason": None,
            "stop_sequence": None,
            "usage": {"input_tokens": 1, "output_tokens": 1},
        }
        if not body.get("stream"):
            return self.reply({**message, "content": [block], "stop_reason": stop})
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.end_headers()

        def event(kind, data):
            self.wfile.write(f"event: {kind}\ndata: {json.dumps({'type': kind, **data})}\n\n".encode())

        event("message_start", {"message": message})
        if block["type"] == "tool_use":
            event("content_block_start", {"index": 0, "content_block": {**block, "input": {}}})
            delta = {"type": "input_json_delta", "partial_json": json.dumps(block["input"])}
        else:
            event("content_block_start", {"index": 0, "content_block": {"type": "text", "text": ""}})
            delta = {"type": "text_delta", "text": block["text"]}
        event("content_block_delta", {"index": 0, "delta": delta})
        event("content_block_stop", {"index": 0})
        event("message_delta", {"delta": {"stop_reason": stop, "stop_sequence": None}, "usage": {"output_tokens": 1}})
        event("message_stop", {})

    def reply(self, data):
        body = json.dumps(data).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), Handler).serve_forever()
