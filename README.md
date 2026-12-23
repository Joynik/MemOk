# MemOk

MemOk lets your AI assistant search and read the Markdown files you keep in local folders. It
connects to MCP clients such as Codex and Claude Code. You can search for exact text, find related
files by meaning, or do both in a single query. The browser dashboard lets you search the same
index, check service health, and rebuild the index. Markdown files remain the source of truth. You
can share them through Git and keep a separate search index on each machine.

## Install MemOk

Use Homebrew on Apple Silicon Macs or on ARM64 and x86-64 Linux.

```sh
brew install joynik/tap/memok
```

If you have a local checkout and a Rust toolchain, you can also build and install it from source.

```sh
cargo install --path . --locked
```

## Connect your MCP client

New installations from this source tree default to SQLite and multilingual E5 Small. MemOk runs both
locally without Ollama. The first model check or indexing run downloads about 480 MiB of weights.
After that, the model works offline. Upgrades preserve your current configuration.

Replace the example path with an existing Obsidian vault containing a `.obsidian` directory.

```sh
memok init --vault /absolute/path/to/vault --check
memok reindex
memok connect codex
```

Restart your client and ask it to find a phrase from a note. Replace `codex` with `claude-code`,
`claude-desktop`, `opencode`, or `pi` for other clients.

Run `memok init` to choose another backend or model. Qdrant, PostgreSQL, MiniLM and Ollama remain
available. For text-only SQLite without a model download, add `--embedding-model none` during
initial setup. Use [migration](docs/guide.md#change-a-model-or-database) to switch an existing
index. Run `memok reindex` once after upgrading to populate facts and links.

For clients with a JSON MCP configuration, you can register MemOk manually.

```json
{
  "mcpServers": {
    "memok": {
      "command": "memok",
      "args": ["run"]
    }
  }
}
```

If the client cannot find `memok`, use the absolute path printed by `command -v memok`. Clients get
read-only access by default. Add `--allow-write` to `memok connect` or to the manual `run` arguments
to grant write access.

## Terminal commands

| Command | What it does |
| --- | --- |
| `memok` | Open the interactive terminal menu. |
| `memok init` | Configure folders, indexing, and MCP clients. |
| `memok connect CLIENT`, `memok disconnect CLIENT` | Add or remove an MCP client registration. |
| `memok run`, `memok stop` | Start the MCP server on standard input and output, or stop local MCP sessions. |
| `memok status`, `memok logs` | Check service health and read the logs. |
| `memok vaults` | List the configured folders. |
| `memok open` | Open selected Markdown files in Obsidian. |
| `memok dashboard` | Open the dashboard in your browser. |
| `memok doctor` | Find missing index entries, duplicate notes and unresolved links. |
| `memok import-chats FILE --into FOLDER [--dry-run]` | Import ChatGPT or Claude JSON as Markdown. |
| `memok reindex` | Rebuild the search index. |
| `memok migrate` | Change the database backend or embedding model. |
| `memok config path`, `memok config edit` | Find or edit the configuration file. |
| `memok --version`, `memok version`, `memok update` | Print the installed version, check the latest release, or show update instructions. |

Run `memok --help` to see the available flags.

## MCP tools

The table assumes an indexed configuration. Write tools require `--allow-write`. See
[structured notes](docs/guide.md#structured-notes) for examples of facts, links and edits.

| Tool | What it does |
| --- | --- |
| `list_files` | List the files and folders in a directory. |
| `get_file`, `get_files_batch` | Read files. Single reads support sections, line ranges and checksums. |
| `simple_search` | Find exact text in the first configured folder. |
| `recent_changes` | List recently changed Markdown files in the first configured folder. |
| `search_vault` | Search indexed files by keyword, meaning, or both. |
| `get_note_connections` | Find related files through indexed Markdown wikilinks. |
| `list_indexed_notes`, `reindex_vault` | List indexed files or update the index in the background. |
| `build_context` | Collect indexed facts and links with source paths and line numbers. |
| `search_facts` | Rank individual facts by text or meaning and filter by date. |
| `changes`, `doctor` | Resume the scan journal or check vault health. |
| `infer_schema`, `validate_note` | Suggest common fields and sections, then validate a note. |
| `edit_note`, `move_note` | Replace a section or unique text, or move a Markdown file with write access. |
| `write_file`, `append_content` | Write or append to files when the client has write access. |

See the [user guide](docs/guide.md) for database setup, search settings, and index maintenance.

## License

MemOk is licensed under the [Apache License 2.0](LICENSE).
