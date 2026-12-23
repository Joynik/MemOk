# MemOk user guide

## Set up vaults and clients

MemOk creates `~/.config/memok/config.toml` on first launch. Run `memok config path` to print the
path or `memok config edit` to open the file in your editor.

Use `memok init` for interactive setup. To configure a vault from a script, use
`memok init --vault /absolute/path/to/vault`. Add `--check` to verify Ollama and the database. Add
`--dry-run` to preview the configuration before saving it.

Run `memok connect CLIENT` to register MemOk. Use the following client names:

| Client | Name |
| --- | --- |
| Codex | `codex` |
| Claude Code | `claude-code` |
| Claude Desktop | `claude-desktop` |
| OpenCode | `opencode` |
| Pi | `pi` |

Add `--allow-write` to grant a client permission to edit notes. For manual registration, use
`memok run` for read-only access or `memok run --allow-write` for editing. Restart the client after
you change its registration. Use `memok disconnect CLIENT` to remove that registration.

### Use several vaults

Use the path returned by MemOk for file operations. When vault names match, MemOk assigns each
configured path an `@UUID` prefix. In indexed search results, copy the **MCP path** below the title.
Reordering vaults keeps these identifiers. Moving a vault changes its identifier. Reindex after
changing the vault list to refresh stored paths.

If a vault name also names a folder in the primary vault, a write can have two destinations. MemOk
rejects the write and shows both explicit paths. Check the destination before retrying.

## Configure search and indexing

Run `memok reindex` for a full reindex once the configured database and Ollama are running. MCP
clients can use `reindex_vault` to update changed files in the background. If indexing is already
running, the command reports that immediately. Use `list_indexed_notes` to inspect indexed files or
`memok status` to see service health and the last indexing state.

Use `search_vault` for keyword, semantic, or hybrid search. Keyword search uses the index's text
search and can work while Ollama is unavailable. Semantic search uses the configured Ollama
embedding model. Hybrid search combines both methods. Pass `graph_expand = true` through MCP to
include linked notes. The `vault` filter also applies to these notes. Use an absolute vault path or
its `@UUID` to select one of several same-named vaults. Both `graph_expand` and
`get_note_connections` use indexed content. Changes to wikilinks appear after indexing. Use
`simple_search` to look for literal text in the primary vault. `recent_changes` also uses the
primary vault, which is the first configured vault.

MemOk batches rapid file changes while MCP runs. Set `auto_index = false` to index only on request.
The default `watch_mode = "auto"` watches local folders and polls network mounts. Use
`watch_mode = "poll"` to poll all vaults or `watch_mode = "native"` to prefer filesystem events.
`poll_interval_seconds` defaults to 10 for vaults selected for polling.

MCP reads the current configuration for each tool call. The background worker checks for changes
about once a second while idle. It rebuilds folder watches after configuration changes. An active
indexing run can finish with its original settings. Write access still requires starting the server
with `--allow-write`.

### Ollama settings

Set these options in the `[ollama]` table.

| Option | Purpose | Default |
| --- | --- | --- |
| `url` | Ollama service URL | `http://127.0.0.1:11434` |
| `model` | Embedding model installed in Ollama | `qwen3-embedding:0.6b` |
| `batch_size` | Maximum passages per embedding request | `16` |
| `workers` | Concurrent embedding batches per note or concurrent reranking requests | `1` |
| `timeout_seconds` | Timeout per Ollama request | `30` |
| `rerank_model` | Generation model that can reorder search results in MCP and the dashboard | Unset |
| `rerank_candidates` | Candidate pool size for reranking | `20` |

### Database settings

Qdrant is the default. Use Qdrant 1.16 or later and set `qdrant_url` in `[index]` if the service is
remote. MemOk records the embedding model and search profile when it creates the collection.

For PostgreSQL, set `backend = "postgres"` and `postgres_url` in `[index]`. Use a UTF-8 database
with a Unicode-aware locale for non-ASCII keyword search. Install pgvector and grant the database
role permission to create the configured schema, which defaults to `memok`. If the role cannot
install extensions, enable `vector` before indexing. The PostgreSQL `search_language` defaults to
`russian`. Use `simple` for exact words without stemming.

### Change a model or database

Use `memok migrate --embedding-model MODEL` to rebuild with another embedding model. Use
`--backend qdrant` or `--backend postgres` to change databases. Set the target service URL first.
Add `--dry-run` to check the target and preview the changes.

MemOk builds a separate index and activates it after verification. The previous index stays in its
original collection or schema. MCP picks up the active index on its next request. Use
**Safe Rebuild** in the dashboard to replace a collection created before MemOk recorded its search
profile.

## Operate MemOk

| Task | Command |
| --- | --- |
| Start the dashboard and open it in a browser | `memok dashboard` |
| Start the dashboard and print its URL | `memok dashboard --no-open` |
| Run the dashboard in the foreground | `memok dashboard serve PORT` |
| Restart the dashboard after updating MemOk | `memok dashboard restart` |
| Stop the dashboard | `memok dashboard stop` |
| Stop MCP sessions that use your MemOk configuration | `memok stop` |
| Follow MCP logs | `memok logs --follow` |
| Inspect the dashboard log | `memok logs --dashboard` |
| List configured vaults | `memok vaults` |
| Check the installed version and latest GitHub release | `memok version` |
| Show release downloads and update instructions | `memok update` |

The dashboard lets you search, start indexing, run a safe rebuild, and prune stale index entries. It
exposes aggregate search metrics at `/metrics`. The dashboard refreshes its shared inventory
snapshot at most once per minute.

Automatic indexing preserves existing entries when a previously indexed vault appears empty. Check
that its disk is mounted before using **Prune index** to remove entries after intentionally deleting
the last note.

Use `memok open --vault /path/to/vault --dry-run "Notes/My Note.md"` to print the Obsidian URI for
an existing note. Remove `--dry-run` to request a tab in Obsidian.

## Run integration tests

Run `cargo test --locked` for the standard test suite. To run service-backed tests, start a
disposable PostgreSQL database with pgvector, a disposable Qdrant instance, and Ollama. Set
`MEMOK_TEST_POSTGRES_URL` and `MEMOK_TEST_QDRANT_URL`, then run:

```sh
cargo test --locked --test postgres_index -- --ignored --test-threads=1
```

The defaults use Ollama at `http://127.0.0.1:11434` and the `all-minilm:latest` embedding model. The
migration test also needs `qwen3-embedding:0.6b` by default. Override these values with
`MEMOK_TEST_OLLAMA_URL`, `MEMOK_TEST_OLLAMA_MODEL`, and `MEMOK_TEST_MIGRATION_MODEL`.

## Publish releases

A push of a stable `MAJOR.MINOR.PATCH` tag triggers the release workflow. The tag must match
`Cargo.toml` and have a dated section in `CHANGELOG.md`. The workflow tests and builds macOS ARM64
and Linux ARM64 and x86-64. After GitHub publishes the release, the workflow updates
`Formula/memok.rb` in `Joynik/homebrew-tap` with the published archive checksums.

The tap job uses the `HOMEBREW_TAP_SSH_KEY` repository secret. If the release succeeds and the tap
job fails, run **Update MemOk in Homebrew** with the published tag. The job updates only the latest
release. Once the tap contains MemOk, install it with `brew install joynik/tap/memok`.

## Performance checks

Run `cargo bench --locked --bench text` for Criterion measurements of passage splitting and literal
search. The standard test suite also checks randomly generated Unicode strings and paths.

For a repeatable memory test, build with `cargo build --release --locked`. Run
`python3 tests/memory_load.py /path/to/release/memok` on macOS or Linux. The script measures peak
resident memory for separate 1, 10 and 50 MiB indexing runs. It uses temporary files and local HTTP
substitutes for Ollama and Qdrant. It checks passage ordering and batch size. It does not measure
database or model memory.
