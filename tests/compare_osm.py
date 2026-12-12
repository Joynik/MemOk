"""Compare MCP behavior against a local Obsidian Semantic MCP checkout.

Run with the reference project's Python environment:
    ../obsidian-semantic-mcp/.venv/bin/python -B tests/compare_osm.py \
        ../obsidian-semantic-mcp target/debug/memok
"""

import asyncio
import json
import os
import re
import subprocess
import sys
import time
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch
from urllib.parse import urlsplit

REFERENCE, MEMOK = (Path(arg).resolve() for arg in sys.argv[1:3])
sys.path.insert(0, str(REFERENCE))
del sys.argv[1:3]


def schema_shape(schema):
    """Keep validation fields and defaults while discarding help text."""
    return {
        key: schema_shape(value) if isinstance(value, dict) else value
        for key, value in schema.items()
        if key != "description"
    }


class Comparison(unittest.TestCase):
    def setUp(self):
        self.enterContext(
            patch.dict(
                os.environ,
                {
                    "PYTHON_DOTENV_DISABLED": "1",
                    "OSM_DATABASE_BACKEND": "qdrant",
                },
            )
        )

    def memok(self, home, requests, *, write=False):
        messages = [
            {
                "method": "initialize",
                "id": 0,
                "params": {"protocolVersion": "2025-11-25"},
            },
            {"method": "notifications/initialized"},
            *[
                {"method": method, "id": i, "params": params}
                for i, (method, params) in enumerate(requests, 1)
            ],
        ]
        process = subprocess.run(
            [MEMOK, "run", *(["--allow-write"] if write else [])],
            input="".join(
                json.dumps({"jsonrpc": "2.0", **msg}) + "\n" for msg in messages
            ),
            env={**os.environ, "HOME": str(home)},
            text=True,
            capture_output=True,
            timeout=15,
            check=False,
        )
        self.assertEqual(process.returncode, 0, process.stderr)
        replies = [json.loads(line) for line in process.stdout.splitlines()]
        self.assertEqual(
            [reply["id"] for reply in replies], list(range(len(requests) + 1))
        )
        return [reply["result"] for reply in replies[1:]]

    def test_vault_tools(self):
        with TemporaryDirectory() as temporary:
            home = Path(temporary).resolve()
            primary, secondary = home / "primary", home / "secondary"
            for vault in (primary, secondary):
                vault.mkdir()
            (primary / "a.md").write_bytes("Привет мир\r\n".encode())
            (primary / "b.md").write_bytes(b"Before\xff after\rLast")
            (primary / ".hidden.md").write_text("hidden", encoding="utf-8")
            (secondary / "c.md").write_text("secondary only", encoding="utf-8")
            for day, note in enumerate(
                [primary / "a.md", primary / "b.md", secondary / "c.md"]
            ):
                stamp = time.time() - (day + 1) * 86400
                os.utime(note, (stamp, stamp))

            config = home / ".config" / "memok"
            config.mkdir(parents=True)
            (config / "config.toml").write_text(
                f"vaults = {json.dumps([str(primary), str(secondary)], ensure_ascii=False)}\n"
                "auto_index = false\n"
                '[ollama]\nmodel = "unused"\nurl = "http://127.0.0.1:1"\n'
                '[index]\nbackend = "qdrant"\nqdrant_url = "http://127.0.0.1:1"\n',
                encoding="utf-8",
            )
            from src import server

            self.enterContext(patch.object(server, "VAULT_PATH", str(primary)))
            self.enterContext(
                patch.object(server, "VAULT_PATHS", [str(primary), str(secondary)])
            )
            self.enterContext(patch.object(server, "_VAULT_LIST", server.VAULT_PATHS))
            self.enterContext(patch.dict(os.environ, {"OSM_ALLOW_WRITE": "1"}))

            cases = [
                ("list_files", {}),
                ("list_files", {"dirpath": "secondary"}),
                ("list_files", {"dirpath": "a.md"}),
                ("list_files", {"dirpath": "missing"}),
                ("get_file", {"filepath": "a.md"}),
                ("get_file", {"filepath": "b.md"}),
                ("get_file", {"filepath": "missing.md"}),
                ("get_file", {"filepath": "secondary"}),
                ("get_file", {"filepath": "secondary/c.md"}),
                ("get_files_batch", {"filepaths": ["a.md", "missing.md"]}),
                ("simple_search", {"query": "ПРИВЕТ", "context_length": 3}),
                ("simple_search", {"query": "secondary only"}),
                ("recent_changes", {"days": 7}),
                ("simple_search", {"query": ""}),
                ("search_vault", {"query": ""}),
                ("append_content", {"filepath": "append.md", "content": "body"}),
                ("append_content", {"filepath": "append.md", "content": " changed"}),
                ("get_file", {"filepath": "append.md"}),
                ("write_file", {"filepath": "write.md", "content": "body"}),
                ("get_file", {"filepath": "write.md"}),
                (
                    "write_file",
                    {
                        "filepath": "update.md",
                        "content": "---\nupdated: 2020-01-01\n---\nbody",
                    },
                ),
                ("get_file", {"filepath": "update.md"}),
            ]

            async def reference():
                return [
                    (await server.call_tool(tool, args))[0].text for tool, args in cases
                ]

            expected = asyncio.run(reference())
            (primary / "append.md").unlink()
            (primary / "write.md").unlink()
            (primary / "update.md").unlink()
            actual = self.memok(
                home,
                [("tools/list", {})]
                + [
                    ("tools/call", {"name": tool, "arguments": args})
                    for tool, args in cases
                ],
                write=True,
            )
            for write, reply in [
                (True, actual[0]),
                (False, self.memok(home, [("tools/list", {})])[0]),
            ]:
                with self.subTest(write=write):
                    os.environ["OSM_ALLOW_WRITE"] = str(int(write))
                    tools = asyncio.run(server.list_tools())
                    self.assertEqual(
                        {
                            tool["name"]: schema_shape(tool["inputSchema"])
                            for tool in reply["tools"]
                        },
                        {tool.name: schema_shape(tool.input_schema) for tool in tools},
                    )

            for (tool, args), reference_text, result in zip(
                cases, expected, actual[1:], strict=True
            ):
                with self.subTest(tool=tool, args=args):
                    self.assertEqual(
                        result["content"], [{"type": "text", "text": reference_text}]
                    )
                    self.assertFalse(result.get("isError", False))

    @unittest.skipUnless(
        os.environ.get("PARITY_QDRANT_URL"), "requires disposable Qdrant and Ollama"
    )
    def test_fresh_qdrant_index(self):
        qdrant = os.environ["PARITY_QDRANT_URL"]
        self.assertTrue(qdrant.startswith(("http://127.0.0.1:", "http://localhost:")))
        self.compare_fresh_index("qdrant", qdrant)

    @unittest.skipUnless(
        os.environ.get("PARITY_POSTGRES_URL"), "requires disposable pgvector and Ollama"
    )
    def test_fresh_postgres_index(self):
        dsn = os.environ["PARITY_POSTGRES_URL"]
        parsed = urlsplit(dsn)
        self.assertIn(parsed.hostname, {"127.0.0.1", "localhost"})
        self.assertTrue(
            parsed.path.endswith("_test"), "Use a fresh database ending in _test"
        )
        self.compare_fresh_index("postgres", dsn)

    def compare_fresh_index(self, backend, url):
        from src import server

        model = "all-minilm:latest"
        ollama = os.environ.get("PARITY_OLLAMA_URL", "http://127.0.0.1:11434")
        options = (
            f'qdrant_url = {json.dumps(url)}\nqdrant_collection = "memok_parity"\n'
            if backend == "qdrant"
            else f"postgres_url = {json.dumps(url)}\n"
        )
        with TemporaryDirectory() as temporary:
            home = Path(temporary).resolve()
            vault = home / "vault"
            vault.mkdir()
            (vault / "tomatoes.md").write_text(
                "Tomatoes grow in warm soil. [[soil]]", encoding="utf-8"
            )
            (vault / "soil.md").write_text("Compost improves soil.", encoding="utf-8")
            config = home / ".config" / "memok"
            config.mkdir(parents=True)
            (config / "config.toml").write_text(
                f"vaults = {json.dumps([str(vault)], ensure_ascii=False)}\n"
                f"auto_index = false\n[ollama]\nmodel = {json.dumps(model)}\n"
                f"url = {json.dumps(ollama)}\n[index]\nbackend = {json.dumps(backend)}\n"
                + options,
                encoding="utf-8",
            )
            self.enterContext(
                patch.dict(os.environ, {"OSM_SEARCH_LANGUAGE": "russian"})
            )
            self.enterContext(
                patch.multiple(
                    server,
                    VAULT_PATH=str(vault),
                    VAULT_PATHS=[str(vault)],
                    _VAULT_LIST=[str(vault)],
                    DATABASE_BACKEND="qdrant" if backend == "qdrant" else "postgresql",
                    DATABASE_URL=url if backend == "postgres" else "",
                    _link_index={},
                    OLLAMA_URL=ollama,
                    EMBED_MODEL=model,
                    RERANK_MODEL="",
                )
            )
            if backend == "qdrant":
                self.enterContext(patch.dict(os.environ, {"QDRANT_URL": url}))
                store = server._qstore()
                self.assertIsNone(
                    store.alias_target(), "Use a fresh disposable Qdrant instance"
                )
                self.assertNotIn("memok_parity", store.collections())
            else:
                pool = server._get_pool()
                self.addCleanup(pool.closeall)
                self.addCleanup(setattr, server, "_pool", None)
                with server.db_conn() as connection, connection.cursor() as cursor:
                    cursor.execute(
                        "SELECT to_regclass('public.notes') IS NULL AND to_regnamespace('memok') IS NULL"
                    )
                    self.assertEqual(cursor.fetchone(), (True,), "Use a fresh database")
            server.init_db(server.get_embed_dim())
            server._init_search_metrics()
            server.index_vault(str(vault))
            server._set_readiness("ready")

            def reindex_memok():
                process = subprocess.run(
                    [MEMOK, "reindex"],
                    env={**os.environ, "HOME": str(home)},
                    capture_output=True,
                    text=True,
                    timeout=60,
                    check=False,
                )
                self.assertEqual(process.returncode, 0, process.stderr)

            reindex_memok()
            cases = [
                ("list_indexed_notes", {}),
                ("get_note_connections", {"filepath": "tomatoes.md"}),
                *[
                    (
                        "search_vault",
                        {"query": "Tomatoes", "mode": mode, "graph_expand": True},
                    )
                    for mode in ("keyword", "semantic", "hybrid")
                ],
            ]
            actual = self.memok(
                home,
                [
                    ("tools/call", {"name": tool, "arguments": args})
                    for tool, args in cases
                ],
            )
            for (tool, args), result in zip(cases, actual, strict=True):
                expected = asyncio.run(server.call_tool(tool, args))[0].text
                with self.subTest(tool=tool, args=args):
                    self.assertFalse(result.get("isError", False))
                    content = result["content"]
                    if tool == "list_indexed_notes":
                        self.assertEqual(len(content), 1)
                        self.assertEqual(content[0]["type"], "text")
                        # Index creation times and write order are independent.
                        self.assertEqual(
                            self.index_listing(content[0]["text"]),
                            self.index_listing(expected),
                        )
                    else:
                        self.assertEqual(content, [{"type": "text", "text": expected}])

            (vault / "tomatoes.md").write_text(
                "Tomatoes grow in warm soil.", encoding="utf-8"
            )
            (vault / "soil.md").write_text(
                "Compost improves soil. Edited on disk.", encoding="utf-8"
            )
            links = {"filepath": "tomatoes.md"}
            keyword = {"query": "Tomatoes", "mode": "keyword", "graph_expand": True}

            def compare_graph(has_neighbor):
                requests = [
                    ("get_note_connections", links),
                    ("search_vault", keyword),
                ]
                actual = self.memok(
                    home,
                    [
                        ("tools/call", {"name": tool, "arguments": args})
                        for tool, args in requests
                    ],
                )
                for (tool, args), reply in zip(requests, actual, strict=True):
                    expected = asyncio.run(server.call_tool(tool, args))[0].text
                    self.assertEqual(
                        reply["content"], [{"type": "text", "text": expected}]
                    )
                    self.assertEqual("**soil.md**" in expected, has_neighbor)
                    self.assertNotIn("Edited on disk", expected)

            compare_graph(has_neighbor=True)
            server.index_vault(str(vault))
            reindex_memok()
            compare_graph(has_neighbor=False)

    def index_listing(self, text):
        heading, entries = text.split("\n\n", 1)
        notes = []
        for entry in entries.splitlines():
            match = re.fullmatch(
                r"- (.*)  _\(indexed \d{4}-\d{2}-\d{2} \d{2}:\d{2}\)_", entry
            )
            self.assertIsNotNone(match, entry)
            notes.append(match[1])
        return heading, sorted(notes)


if __name__ == "__main__":
    unittest.main()
