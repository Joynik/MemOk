"""Compare binaries against the same temporary vault and deterministic embedding stub."""

import json
import sqlite3
import struct
import zlib
import os
from pathlib import Path
from statistics import median
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, HTTPServer


def vector(text):
    return [float(zlib.crc32(text.encode()) % 65536), 0.5]


class Embeddings(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        inputs = json.loads(self.rfile.read(int(self.headers["content-length"])))["input"]
        self.server.count += sum(s != "dimension probe" for s in inputs)
        time.sleep(len(inputs) * 0.001)
        body = json.dumps({"embeddings": [vector(s) for s in inputs]}).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def measure(binary):
    with tempfile.TemporaryDirectory() as home, HTTPServer(("127.0.0.1", 0), Embeddings) as server:
        server.count = 0
        threading.Thread(target=server.serve_forever, daemon=True).start()
        vault = Path(home) / "notes"
        vault.mkdir()
        base = Path(home) / ".config/memok"
        base.mkdir(parents=True)
        state = base / "index-state.json"
        (base / "config.toml").write_text(
            f'vaults=["{vault}"]\nauto_index=false\n[ollama]\nmodel="fixture"\n'
            f'url="http://127.0.0.1:{server.server_port}"\n[index]\nbackend="sqlite"\n'
        )
        sections = [f"## Part {i:03}\n" + "sentence " * 108 + "\n" for i in range(100)]
        with subprocess.Popen([binary, "run"], env=dict(os.environ, HOME=home),
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as proc:
            try:
                print(json.dumps({"jsonrpc":"2.0","id":99,"method":"tools/list"}),
                      file=proc.stdin, flush=True)
                assert "result" in json.loads(proc.stdout.readline())
                samples = []
                for i in range(8):
                    sections[45] = f"## Part 045\nRevision {i} " + "sentence " * 107 + "\n"
                    (vault / "large.md").write_text("".join(sections))
                    previous = state.read_text() if state.exists() else ""
                    before = server.count
                    start = time.perf_counter()
                    print(json.dumps({"jsonrpc": "2.0", "id": i, "method": "tools/call",
                                      "params": {"name": "reindex_vault", "arguments": {}}}),
                          file=proc.stdin, flush=True)
                    reply = json.loads(proc.stdout.readline())
                    assert not reply["result"].get("isError"), reply
                    while time.perf_counter() - start < 30:
                        raw = state.read_text() if state.exists() else ""
                        if raw and raw != previous:
                            report = json.loads(raw)
                            if report["status"] != "indexing":
                                assert report["status"] == "ready", report
                                break
                        time.sleep(0.001)
                    else:
                        raise TimeoutError("indexing")
                    samples.append((server.count - before, (time.perf_counter()-start)*1000))
                if (base / "embeddings.sqlite3").exists():
                    assert [count for count, _ in samples] == [100] + [1] * 7, samples
                    with sqlite3.connect(base / "memok.sqlite3") as db:
                        rows = db.execute("SELECT body,embedding FROM parts ORDER BY id").fetchall()
                        assert len(rows) == len(sections)
                        for (body, blob), section in zip(rows, sections):
                            assert body.strip() == section.strip()
                            assert blob == struct.pack("=ff", *vector(body))
                print(binary, "cold", samples[0], "edit medians (vectors, ms)",
                      tuple(map(median, zip(*samples[1:]))))
            finally:
                proc.stdin.close()
                server.shutdown()


if __name__ == "__main__":
    for executable in sys.argv[1:]:
        measure(executable)
