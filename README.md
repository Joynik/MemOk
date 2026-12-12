# MemOk

MemOk lets your AI assistant search and read the Markdown files you keep in local folders. It
connects to MCP clients such as Codex and Claude Code. You can search for exact text, find related
files by meaning, or do both in a single query. The browser dashboard lets you search the same
index, check service health, and rebuild the index.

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

1. Run `memok init` and select the folders containing your Markdown files.
2. Start Ollama and either Qdrant 1.16+ or PostgreSQL with pgvector. Run `memok reindex` to build
   the search index for keyword, semantic, and hybrid search.
3. Register your client during setup or run `memok connect codex` afterward. Replace `codex` with
   your client's name. The other supported names are `claude-code`, `claude-desktop`, `opencode`,
   and `pi`.
4. Restart the client. It starts MemOk when it connects. Try asking, “Find Markdown files about
   project planning and show me where they are.”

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
| `memok open` | Open selected Markdown files in the desktop app. |
| `memok dashboard` | Open the dashboard in your browser. |
| `memok reindex` | Rebuild the search index. |
| `memok migrate` | Change the database backend or embedding model. |
| `memok config path`, `memok config edit` | Find or edit the configuration file. |
| `memok --version`, `memok version`, `memok update` | Print the installed version, check the latest release, or show update instructions. |

Run `memok --help` to see the available flags.

## MCP tools

| Tool | What it does |
| --- | --- |
| `list_files` | List the files and folders in a directory. |
| `get_file`, `get_files_batch` | Read one or more files. |
| `simple_search` | Find exact text in the first configured folder. |
| `recent_changes` | List recently changed Markdown files in the first configured folder. |
| `search_vault` | Search indexed files by keyword, meaning, or both. |
| `get_note_connections` | Find related files through indexed Markdown wikilinks. |
| `list_indexed_notes`, `reindex_vault` | List indexed files or update the index in the background. |
| `write_file`, `append_content` | Write or append to files when the client has write access. |

See the [user guide](docs/guide.md) for database setup, search settings, and index maintenance.

## License

MemOk is licensed under the [Apache License 2.0](LICENSE).
