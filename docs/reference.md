# MemOk command and tool reference

[User guide](guide.md) · [Quick start](../README.md#try-it)

## Install from source

From a local checkout with a Rust toolchain, run the following command.

```sh
cargo install --path . --locked
```

## Terminal menu

Run `memok` in a terminal. Use ↑ and ↓ to move, Enter to select, Home and End to jump, `?` to
highlight Help, and Esc or q to exit. Narrow windows show hints below the list. Resize and press an
arrow key to refresh the layout.

Select **Language** to switch between English (default) and Russian. Select **Theme** to toggle dark
and light colors. Set `NO_COLOR` for plain text. MemOk stores these choices and the last selected
command in `~/.config/memok/menu.json`. Menu language does not change search settings or command
output. Reindexing shows notes scanned in a terminal.

## Manual MCP configuration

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
| `memok connect CLIENT`, `memok disconnect CLIENT` | Register or remove one client or `all`. Preview with `--dry-run`. |
| `memok skill install` | Install the bundled agent skill. Preview with `--dry-run`. |
| `memok run`, `memok stop` | Start the MCP server on standard input and output, or stop local MCP sessions. |
| `memok status`, `memok logs` | Check service health and read the logs. |
| `memok vaults` | List the configured folders. |
| `memok open` | Open selected Markdown files in Obsidian. |
| `memok dashboard` | [Review memory, restore notes, compare models and manage indexes](guide.md#review-memory-and-recover-notes). |
| `memok doctor` | Find missing index entries, duplicate notes and unresolved links. |
| `memok import-chats FILE --into FOLDER [--capture-decisions] [--dry-run]` | Import ChatGPT or Claude JSON as Markdown. |
| `memok reindex` | Rebuild the search index. |
| `memok migrate` | Change the database backend or embedding model. |
| `memok config path`, `memok config edit` | Find or edit the configuration file. |
| `memok --version`, `memok version`, `memok update` | Print the installed version, check the latest release, or show update instructions. |

Run `memok --help` to see the available flags.

## MCP tools

By default indexed vaults expose `search_vault`, `get_file`, `recall_memory` and `memok_read`. Write
access adds `remember`, `edit_note` and `memok_write`. Use `memok_read` and `memok_write` for
additional operations. For example, call `memok_read` with `{"operation":"search_facts"}` for its
schema, then `{"operation":"search_facts","arguments":{"query":"train"}}` to execute. Use
`arguments: {}` to run a parameterless operation. Original direct calls still work. Pass `--full` to
`run` or `connect` to advertise all operations individually. File-only configurations keep their
original catalog.

The table assumes an indexed configuration. Write tools require `--allow-write`. See
[structured notes](guide.md#structured-notes) for examples of facts, links and edits.

| Tool | What it does |
| --- | --- |
| `list_files` | List the files and folders in a directory. |
| `get_file`, `get_files_batch` | Read files. Single reads support sections, line ranges and checksums. |
| `simple_search` | Find exact text in the first configured folder. |
| `recent_changes` | List recently changed Markdown files in the first configured folder. |
| `search_vault` | Search indexed files by keyword, meaning, or both. |
| `propose_memory`, `list_proposals`, `resolve_proposal` | Queue, review and resolve proposed facts. |
| `remember`, `recall_memory` | Record and recall scoped facts with sources and correction history. |
| `search_feedback` | Promote, demote or reset a result for the same query with write access. |
| `get_note_connections` | Find related files through indexed Markdown wikilinks. |
| `list_indexed_notes`, `reindex_vault` | List indexed files or update the index in the background. |
| `build_context` | Collect indexed facts and links with source paths and line numbers. |
| `search_facts` | Rank individual facts by text or meaning and filter by date. |
| `changes`, `doctor` | Resume the scan journal or check vault health. |
| `infer_schema`, `validate_note` | Suggest common fields and sections, then validate a note. |
| `edit_note`, `move_note` | Replace a section or unique text, or move a Markdown file with write access. |
| `write_file`, `append_content` | Write or append to files when the client has write access. |

See [short answers and memory controls](guide.md#short-answers-and-memory-controls) for examples.
