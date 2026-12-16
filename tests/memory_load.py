"""Run with python3 tests/memory_load.py PATH_TO_RELEASE_BINARY on macOS or Linux."""

import json
import os
from pathlib import Path
import resource
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer


class IndexStub(BaseHTTPRequestHandler):
    """Isolate MemOk memory from inference and storage, with 384-dimensional vectors."""

    def log_message(self, *args):
        pass

    def respond(self, body, status=200):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        self.respond({"result": {"config": {
            "params": {"vectors": {"dense": {"size": 384, "distance": "Cosine"}},
                       "sparse_vectors": {"bm25": {"modifier": "idf"}}},
            "metadata": {"memok_model": "test", "memok_search_profile": "bm25-russian-v1"}
        }}})

    def do_POST(self):
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path == "/api/embed":
            self.respond({"embeddings": [[0.25] * 384] * len(data["input"])})
        else:
            self.respond({"result": {"points": []}})

    def do_PUT(self):
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        points = data.get("points", [])
        if len(points) > 64:
            self.send_error(413)
            return
        for point in points:
            payload = point["payload"]
            if payload["kind"] == "passage":
                if payload["passage"] != self.server.count:
                    self.send_error(400)
                    return
                self.server.count += 1
            else:
                self.server.published = self.server.count
        self.respond({"result": True})


def run(binary, size):
    with tempfile.TemporaryDirectory() as home, HTTPServer(("127.0.0.1", 0), IndexStub) as server:
        server.count = server.published = 0
        threading.Thread(target=server.serve_forever, daemon=True).start()
        vault = Path(home) / "notes"
        vault.mkdir()
        with (vault / "large.md").open("wb") as note:
            for _ in range(size):
                note.write(b"example " * 131072)
        config = Path(home) / ".config/memok/config.toml"
        config.parent.mkdir(parents=True)
        url = f"http://127.0.0.1:{server.server_port}"
        config.write_text(f'''vaults = ["{vault}"]
[ollama]
url = "{url}"
model = "test"
batch_size = 64
[index]
backend = "qdrant"
qdrant_url = "{url}"
qdrant_collection = "test"
''')
        try:
            subprocess.run([binary, "reindex"], env=dict(os.environ, HOME=home),
                           check=True, timeout=300, stdout=subprocess.DEVNULL)
            assert server.published == server.count >= size * 1024**2 // 1200
            rss = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
            mib = rss / (1024**2 if sys.platform == "darwin" else 1024)
            print(f"{size} MiB: {server.count} passages, peak RSS {mib:.1f} MiB", flush=True)
        finally:
            server.shutdown()


if __name__ == "__main__":
    if len(sys.argv) == 3:
        run(sys.argv[1], int(sys.argv[2]))
    else:
        for amount in (1, 10, 50):
            subprocess.run([sys.executable, __file__, sys.argv[1], str(amount)], check=True)
