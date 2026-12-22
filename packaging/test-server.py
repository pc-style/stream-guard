"""Answers like the release pages on GitHub, for the installer tests.

usage: python3 test-server.py <folder>

The folder holds the files of a release under download/<tag>/. A file called "latest" names
the published release; without it, no release is published. The port is written to "port".
"""

import http.server
import pathlib
import sys

ROOT = pathlib.Path(sys.argv[1]).resolve()


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        path = self.path.removeprefix("/releases")
        latest = ROOT / "latest"
        if path == "/latest":
            self.send_response(302)
            tag = f"/tag/{latest.read_text().strip()}" if latest.exists() else ""
            self.send_header("Location", f"http://{self.headers['Host']}/releases{tag}")
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        file = ROOT / path.removeprefix("/")
        if path.startswith("/download/") and file.is_file():
            body, status = file.read_bytes(), 200
        elif path == "" or path.startswith("/tag/"):
            body, status = b"a page", 200
        else:
            body, status = b"", 404
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
(ROOT / "port").write_text(str(server.server_port))
server.serve_forever()
