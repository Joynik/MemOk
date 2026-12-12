# MemOk

MemOk is a Rust tool that gives MCP clients access to Obsidian notes. It supports keyword and
semantic search across vaults. A local dashboard lets you search notes, check service health, and
manage the index.

## Installation

Requires Rust and Cargo. MemOk targets macOS on Apple Silicon and Linux on ARM64 and x86-64. Indexed
search requires Ollama and either Qdrant 1.16+ or PostgreSQL with pgvector.

From the project directory, run:

```sh
cargo install --path . --locked
```

## Getting started

1. Run `memok init` to choose your vaults and configure the index.
2. Run `memok reindex` once Ollama and the database are running.
3. If you skipped client registration during setup, run `memok connect CLIENT`. Restart the client.

Run `memok` by itself to open the terminal menu. Use `memok status` to check services or
`memok dashboard` to open the dashboard in your browser.

See the [user guide](docs/guide.md) for supported clients, settings, search modes, and index
maintenance.

## What's next

MemOk is completing the feature port from Obsidian Semantic MCP. The remaining work focuses on
indexing throughput and verification across the supported platforms.
