"""Loopback Responses endpoint for the live Codex inline-delivery test."""

import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import sys


class InlineProvider(BaseHTTPRequestHandler):
    def reply(self, body, content_type):
        self.send_response(200)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        self.reply(b'{"object":"list","data":[]}', "application/json")

    def do_POST(self):
        request = self.rfile.read(int(self.headers["Content-Length"]))
        with (self.server.artifacts / "requests.ndjson").open("ab") as log:
            log.write(request + b"\n")

        item = {
            "id": "msg_fixture", "type": "message", "role": "assistant",
            "status": "completed",
            "content": [{"type": "output_text", "text": "Isolated fixture response.",
                         "annotations": []}],
        }
        response = {
            "id": "resp_fixture", "object": "response", "created_at": 0,
            "model": "inline-fixture", "status": "completed", "output": [item],
        }
        events = [
            ("response.created", {"response": {**response, "status": "in_progress", "output": []}}),
            ("response.output_item.added", {"output_index": 0,
                                             "item": {**item, "status": "in_progress", "content": []}}),
            ("response.output_text.delta", {"item_id": item["id"], "output_index": 0,
                                            "content_index": 0, "delta": item["content"][0]["text"]}),
            ("response.output_item.done", {"output_index": 0, "item": item}),
            ("response.completed", {"response": response}),
        ]
        body = "".join(
            f"event: {name}\ndata: {json.dumps({'type': name, **fields})}\n\n"
            for name, fields in events
        )
        self.reply(body.encode(), "text/event-stream")

    def log_message(self, *_):
        pass


if __name__ == "__main__":
    with ThreadingHTTPServer(("127.0.0.1", 0), InlineProvider) as server:
        server.artifacts = Path(sys.argv[1])
        (server.artifacts / "provider-port").write_text(str(server.server_port))
        server.serve_forever()
