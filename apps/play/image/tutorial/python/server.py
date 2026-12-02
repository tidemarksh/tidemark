"""A small web server, with Python's standard library only. Run it with `python3 server.py`, then open
http://localhost:3003."""

import json
from http.server import BaseHTTPRequestHandler, HTTPServer

PORT = 3003

# How many times the page was shown.
visits = 0


class Handler(BaseHTTPRequestHandler):
    def do_GET(self) -> None:
        global visits
        if self.path == "/":
            visits += 1
            self.reply(200, "text/html; charset=utf-8", page(visits))
        elif self.path == "/api/hello":
            self.reply(200, "application/json", json.dumps({"message": "Hello from Python", "visits": visits}))
        else:
            self.reply(404, "text/plain", "Not found\n")

    def reply(self, status: int, kind: str, body: str) -> None:
        data = body.encode()
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def page(visits: int) -> str:
    return f"""<!doctype html>
<meta charset="utf-8">
<title>Hello from Python</title>
<style>body {{ font: 16px/1.5 system-ui, sans-serif; max-width: 40rem; margin: 3rem auto; padding: 0 1rem }}</style>
<h1>Hello from Python</h1>
<p>A Python program, running in the machine in your browser, made this page. Times shown: {visits}.</p>
<p>The same as JSON: <a href="/api/hello">/api/hello</a></p>
"""


if __name__ == "__main__":
    print(f"Listening on http://localhost:{PORT}", flush=True)
    HTTPServer(("0.0.0.0", PORT), Handler).serve_forever()
