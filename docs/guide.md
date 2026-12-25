# MemOk user guide

[Quick start](../README.md#try-it) · [Commands and MCP tools](reference.md)

## Set up vaults and clients

MemOk creates `~/.config/memok/config.toml` on first launch. Run `memok config path` to print the
path or `memok config edit` to open the file in your editor.

Use `memok init` for interactive setup. To configure a vault from a script, use
`memok init --vault /absolute/path/to/vault`. The folder must contain `.obsidian`. Add `--check` to
verify the configured model and database. Add `--dry-run` to preview the configuration before saving
it.

Run `memok connect CLIENT` to register MemOk. Use the following client names:

| Client | Name |
| --- | --- |
| Codex | `codex` |
| Claude Code | `claude-code` |
| Claude Desktop | `claude-desktop` |
| OpenCode | `opencode` |
| Pi | `pi` |
| Antigravity | `antigravity` |

Use **Connect client** or **Disconnect client** in the terminal menu, or run the commands below.
Choose one client or `all` for all six, including Claude Desktop. Bulk registration creates
configuration files even for absent clients. Each file is updated independently. Use `--dry-run` to
preview. Antigravity uses `~/.gemini/config/mcp_config.json`.

```sh
memok connect all --dry-run
memok connect codex --allow-write
memok disconnect codex
```

Compact mode is the default. To show every tool separately, use `memok connect codex --full` or
`memok run --full`. Repeat `--allow-write` when changing modes to retain write access. Use
`memok disconnect all` to remove MemOk from all supported clients.

If your client restricts individual tools, use `--full` to keep their names visible. MemOk detects
individual operation rules in the Codex user configuration for the `memok` server. Do not mix group
rules (`memok_read`, `memok_write`) with rules for operations inside those groups. Check workspace
and other client policies separately.

Choose **Install agent skill** or run `memok skill install` to copy the bundled skill to
`~/.agents/skills/memok/`. Preview with `--dry-run`. Installation leaves existing custom skills and
global instructions untouched. Review [Global Memory](../skills/GLOBAL_MEMORY.md) separately.
Registering MCP and installing the skill are independent, opt-in actions.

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

### Share notes through Git

Track Markdown in Git. Keep the configuration and index local to each machine. After a pull, resolve
any conflicts before indexing. If automatic indexing is off, call `reindex_vault` to refresh changed
files. MemOk does not run Git commands.

MemOk indexes `.md` files regardless of extension case. It skips hidden entries and folders named in
`excluded_directories` (default `["Archive"]`). Vault scans respect `.gitignore` and `.memokignore`.
If your vault contains a checkout under `tmp/`, add `"tmp"` to the exclusion list. Exclusions
control scanning. Clients can still read files by explicit path.

Use `memok init --archive NAME` to add a folder. Use `--include-archive` to remove just `Archive`.
Only use `--clear-exclusions` when you intend to clear the entire list.

## Configure search and indexing

Run `memok reindex` after setting up your search backend. MCP clients can use `reindex_vault` to
update changed files in the background. If indexing is already running, the command reports that
immediately. Use `list_indexed_notes` to inspect indexed files or `memok status` to see service
health and the last indexing state.

Use `search_vault` for keyword, semantic, or hybrid search. Keyword search uses the index's text
search and can work while Ollama is unavailable. Semantic search uses the configured embedding
model. Hybrid search combines both methods. Pass `graph_expand = true` through MCP to include direct
neighbors. Use `explain = true` for the mode, matching words, term coverage, vote and source line
when the excerpt still matches the file. Semantic searches can report passage similarity. The
`vault` filter also applies to linked notes. Use an absolute vault path or its `@UUID` to select one
of several same-named vaults. Both `graph_expand` and `get_note_connections` use indexed content.
Changes to wikilinks appear after indexing. Use `simple_search` to look for literal text in the
primary vault. `recent_changes` also uses the primary vault, which is the first configured vault.

MemOk batches rapid file changes while MCP runs. Set `auto_index = false` to index only on request.
The default `watch_mode = "auto"` watches local folders and polls network mounts. Use
`watch_mode = "poll"` to poll all vaults or `watch_mode = "native"` to prefer filesystem events.
`poll_interval_seconds` defaults to 10 for vaults selected for polling.

One MCP process watches each configuration. Other clients can request scans and take over when the
owner exits. The worker compares file identity, size and timestamps on repeat scans. It rechecks the
contents after five minutes. A full reindex bypasses these checks.

MCP reads the current configuration for each tool call. The background worker checks for changes
about once a second while idle. It rebuilds folder watches after configuration changes. An active
indexing run can finish with its original settings. Write access still requires starting the server
with `--allow-write`.

### SQLite

New configurations use SQLite and multilingual E5 Small. Run `memok init --vault /path/to/vault` and
then `memok reindex`. SQLite uses FTS5 for keyword search and bundled sqlite-vec for cosine search.
Keep the index beside the configuration file outside Git. Sync only the Markdown files.

For text-only search, add `--embedding-model none` during initial setup. Hybrid queries then use
FTS5 only. To switch an existing installation to the new defaults, run
`memok migrate --backend sqlite --embedding-model local:e5-small`. Upgrades keep your settings.

Use `memok migrate` to change the model of an existing SQLite index. MemOk rejects incompatible
model changes through `init`. New SQLite files have owner-only permissions. The `status` command
reports the configured local model without downloading weights. Use `memok init --check` with a
configured vault to test inference.

### Local models and incremental indexing

FastEmbed downloads about 480 MiB for `local:e5-small` on first use, including `init --check`. After
the download, inference runs offline. Use `--embedding-model local:minilm` for a smaller English
model or pass the name of an installed Ollama model. Local models skip Ollama reranking.

MemOk splits notes at Markdown hash headings outside code fences and subdivides long sections.
Automatic scans and `reindex_vault` reuse vectors for identical passages under the same model,
endpoint and dimension. A full `memok reindex` bypasses cache reads. Rebuild after replacing a model
under the same name. Keep the index, vector cache (`embeddings.sqlite3`) and journal
(`changes.sqlite3`) private and outside Git. Removing a note does not erase its cached vectors or
historical paths.

Use `changes` after indexing. Save `next_after` and pass it as `after` on the next call. The first
scan reports additions. Later scans report additions, updates and removals. Intermediate edits
between scans are invisible. Run `memok doctor` to compare live and indexed paths, detect duplicate
content and malformed notes, and check indexed links.

### Search examples

- `search_vault` with `{"mode":"boolean","query":"tag:rust AND SQLite NOT legacy","folder":"Plans"}`
  scans current Markdown. Uppercase AND, OR, NOT and quoted phrases are supported. Adjacent terms
  imply AND. Folder filtering uses this scan without semantic ranking or graph expansion.
- `search_facts` with `{"query":"storage","category":"decision","valid_at":"2026-12-15"}` ranks
  individual facts. Choose `keyword`, `semantic` or `hybrid`. The first semantic or hybrid query
  embeds matching facts on demand. Narrow large searches by vault, folder or tag.
- Add `from:2026-12-01 until:2026-12-31` to a fact to specify inclusive validity. Both bounds are
  optional. Undated facts match any `valid_at` date in `search_facts` and `build_context`.

### Short answers and memory controls

Start with `search_vault` and `{"query":"train","level":"L0","max_chars":800}`. Follow a path with
`get_file`. Both tools accept the same optional levels. The default stays L2.

| Level | What the assistant receives |
| --- | --- |
| L0 | One sentence, up to 180 characters. Search favors a literal match when available. |
| L1 | The sentence plus up to six headings or marked facts from the selected text. |
| L2 | The original search passage or the requested note, section or lines. |

These are extracts. They need no extra model. A short extract may miss a qualification. Open L2
before quoting or editing. `max_chars` limits the combined search response or the selected file
content after extraction. It counts Unicode characters, not model tokens. It can cut a result short.

Use `get_files_batch` for 1–100 files. The combined text limit is 8 MiB including headers. Set
`max_chars` to stop early. Use `get_file` with a line range for larger files.

Add `permalink: main/trains` to YAML and refresh the index. Use
`{"filepath":"memory://main/trains"}` with `get_file`. Keep that field unchanged when moving a note.
Duplicate or stale links require a refresh or a unique value.

For separate memories, call `remember` with write access. Use a single-valued key for each decision.

```json
{"scope":"project","owner":"travel","key":"station","value":"Central","source":"plans.md"}
```

Call `recall_memory` with the same scope, owner and key. Set `history:true` for the complete
timeline. Scopes are `user`, `project` and `agent`. Owner and key accept letters, numbers,
underscores and hyphens. They are lowercased. Equal values share sources. Different values raise a
conflict until you confirm a replacement with `action:correct` or remove one with `action:reject`.
Comparisons use exact values for the same key. They do not infer contradictions in prose.

The first vault holds append-only Markdown records under `.memok-memory/<scope>/<owner>/<key>.md`.
Keep that hidden folder in Git if you want to synchronize it. MemOk excludes the memory folder from
vault scans even if an ignore rule includes it. Scopes organize information. Anyone with direct
vault access can still read the files. Ordinary MCP file tools cannot change the memory folder.

For unconfirmed facts, use `propose_memory` with the same fields as the example above.
`list_proposals` shows pending items and current values. With write access, use `resolve_proposal`
after approval. Pass `id` and a decision of `accept`, `correct` or `reject`. Accept keeps
alternative values. Correct retires them and requires the reviewed `revision` from `list_proposals`.
Reject discards only the proposal. To accept nonconflicting proposals automatically, set
`memory_auto_accept = true` above the first TOML section. The default is false. Direct `remember`
calls still save confirmed facts.

Use `search_feedback` with write access and `{"query":"train","filepath":"plans.md","rating":"up"}`.
Use `down` or `clear` to demote or reset. Votes reorder existing candidates for the same trimmed,
case-folded query in indexed search. They preserve filters and the configured reranking budget.
Votes use hashed queries and paths in the local `search-feedback.sqlite3` file. A path change
requires a new vote.

### Private text

Wrap sensitive passages in literal `<private>` and `</private>` tags. An unmatched opening tag hides
the rest. MemOk also filters lines resembling passwords, API keys and bearer tokens. This heuristic
can miss secrets or hide legitimate text. Keep real credentials outside the vault. Edit protected
notes locally. MemOk blocks whole-file replacement and section edits on these notes.

Run `memok reindex` after upgrading, before serving searches. Filtering does not erase source files,
Git history, old vector caches or copies already sent elsewhere. Imported chats omit hidden content
from new files. Existing imports are never overwritten.

### Import ChatGPT and Claude exports

Preview with `memok import-chats conversations.json --into Chats --dry-run`. Remove `--dry-run` to
create Markdown files. MemOk imports user and assistant text from the active ChatGPT branch or
Claude messages. It skips existing destinations. Check your Git and embedding settings first.
Imported text can reach a Git remote or a configured remote embedding service.

Add `--capture-decisions` to extract unique user lines starting with `Decision:`, `Решение:` or
`- [decision]` into a Decisions section. It skips code fences and assistant suggestions. The next
index refresh makes them available to `search_facts`. MemOk does not monitor live chats.

### Structured notes

Run `memok reindex` once after upgrading to populate facts and links in an existing index. A note
such as `Decisions.md` can use ordinary Markdown with optional YAML fields.

```markdown
---
type: project
tags: [rust]
updated: "2026-12-01"
---

# Storage
- [decision] database=SQLite
- depends_on [[Storage]]
```

Pass these arguments to `build_context` to return matching decisions with source paths and lines.

```json
{"category":"decision","tag":"rust","metadata":{"type":"project"},"since":"2026-12-01","review":true}
```

- `category` selects facts. `relation` selects typed links. With both filters, a note must match
  both. Code samples in fenced blocks do not create facts or graph links.
- `query` matches text in facts, typed links, paths and the first 300 characters of a note. Use
  `search_vault` to search the entire indexed text.
- `filepath` starts at one note. Set `hops` to 0 for that note alone, or 1–5 for incoming and
  outgoing links (default 1). MemOk skips ambiguous targets. Use `vault` to narrow the scope.
- `since` and `until` include both endpoints. They use the YAML `updated` date (YYYY-MM-DD). Notes
  without a valid date do not match. `stale_before` flags older dated notes.
- `review` flags different values for the same category and key among matching facts written as
  `key=value`. Review these differences manually. The tool does not interpret prose.
- `limit` defaults to 10 notes (maximum 100). `max_chars` defaults to 4,000 (maximum 64,000).
  `max_tokens` adds a conservative UTF-8 byte cap. It does not count model tokens.

### Validate and edit notes

Use `infer_schema` with `filepaths` (1–100 samples). It reports common fields and unique sections
from valid samples. Pass `required_fields` and `required_sections` to `validate_note`.

Read `get_file` with `{"filepath":"Decisions.md","section":"Storage","include_checksum":true}`. The
result contains the section body and the SHA-256 checksum of the entire file. Optional `start_line`
and `end_line` count from 1 within the selection. Set `max_chars` to limit output. Pass the checksum
as `expected_checksum` to `edit_note`, `write_file`, `append_content` or `move_note`. If the file
changed, read it again and review the difference. MemOk serializes MCP writers sharing a
configuration. External editors do not take this lock.

`validate_note` reads the file directly. It checks YAML, code fences, required fields and unique
section titles. For the example above, pass the following arguments.

```json
{"filepath":"Decisions.md","required_fields":["type","updated"],"required_sections":["Storage"]}
```

Read the latest file before writing. Validation is optional and does not block a write.

- `edit_note` takes `filepath`, `content` and exactly one selector. Use `find` for a unique literal
  match or `section` for a unique heading. Replacing a section also replaces its subsections.
- `write_file` replaces the file, adds a missing `created` date and sets `updated`. Neither
  `edit_note` nor `append_content` automatically refreshes these dates.
- `move_note` takes `filepath` and `destination` in one vault. The destination directory must exist
  and the filename must be unused. The filesystem must support atomic moves without replacement.
  Update wikilinks separately.

### Embedding settings

Set the model in `[ollama]` for both local and Ollama models. Only Ollama uses the service URL.

| Option | Purpose | Default |
| --- | --- | --- |
| `url` | Ollama service URL | `http://127.0.0.1:11434` |
| `model` | Ollama name, local model ID or SQLite `none` | `local:e5-small` |
| `batch_size` | Maximum passages per embedding request | `16` |
| `workers` | Concurrent embedding batches per note or concurrent reranking requests | `1` |
| `timeout_seconds` | Timeout per Ollama request | `30` |
| `rerank_model` | Generation model that can reorder search results in MCP and the dashboard | Unset |
| `rerank_candidates` | Candidate pool size for reranking | `20` |

### Database settings

SQLite is the default. For Qdrant, set `backend = "qdrant"` in `[index]`. Use Qdrant 1.16 or later
and set `qdrant_url` in `[index]` if the service is remote. MemOk records the embedding model and
search profile when it creates the collection.

For PostgreSQL, set `backend = "postgres"` and `postgres_url` in `[index]`. Use a UTF-8 database
with a Unicode-aware locale for non-ASCII keyword search. Install pgvector and grant the database
role permission to create the configured schema, which defaults to `memok`. If the role cannot
install extensions, enable `vector` before indexing. The PostgreSQL `search_language` defaults to
`russian`. Use `simple` for exact words without stemming.

### Change a model or database

Use `memok migrate --embedding-model MODEL` to rebuild with another embedding model. Use
`--backend sqlite`, `--backend qdrant` or `--backend postgres` to change databases. Configure the
service URL for remote databases first. Add `--dry-run` to check the target and preview the changes.

MemOk builds a separate index and activates it after verification. The previous index stays in its
original SQLite file, Qdrant collection or PostgreSQL schema. MCP picks up the active index on its
next request. Use **Safe Rebuild** in the dashboard to build a replacement index with the current
settings. If notes change during verification, retry the rebuild. Run **Safe Rebuild** after
changing the Ollama endpoint or when an older index lacks its embedding profile.

## Review memory and recover notes

Open `memok dashboard`. Live updates flag changes from other clients without closing open previews.
Select **Refresh** to load them. Use **Re-index** for routine updates. Open **Maintenance** to
rebuild or prune an index.

1. **Memory** shows proposed and confirmed facts, sources and corrections. Filter by scope, owner or
   key. Select **Conflict** to resolve competing values. Expand **History** to load events for one
   fact. MemOk flags records without activity for 90 days. If another client changes the record or
   the primary vault, review the refreshed values before confirming.
2. **History** lists changes made through MCP and dashboard restores. Search by path or group the
   current page by note. Use **Older** and **Newer** to navigate. Select **Preview** to see the
   client name, time and affected lines. Review the current file before restoring. MemOk checks the
   revision again and saves the displaced version for undo. Restoring a move recreates the old path
   and keeps the destination. New files have no prior version.
3. **Search** offers **Explain results** and **Compare local models**. Comparison scores the same
   returned passages with E5 Small and MiniLM. The first comparison may download both models. It
   leaves the active index unchanged. Passage scores can differ from search scores.
4. **Storage** shows local disk usage and previous indexes. Activate a compatible index to switch
   back, then refresh indexing for recent edits. The dashboard can clear the vector cache and delete
   eligible inactive indexes after confirmation. Remote sizes appear as a dash. Activation checks
   the current vault paths and exclusions. Rebuild if an old index contains unavailable notes.

```text
Proposal → review → accept, correct or reject
MCP write → local revision → preview → restore → undo
```

MemOk keeps proposals and revisions in `review-data.sqlite3` beside the configuration. Keep this
file and `index-history.json` private. Cleanup runs after successful writes and retains up to 30
days and 256 MiB of revision text. Older pages in SQLite may still occupy disk space. The original
note limit is 128 MiB. MemOk stores the edited preview up to 8 MiB. The dashboard limits previews to
1 MiB or 20,000 lines per version. Restore uses the full original. MemOk excludes detected sensitive
content from snapshots. History cannot recover edits made only in other apps. Keep separate backups.
External editors can still save during the final file replacement.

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

Press Enter to search. Expand a long passage to read the entire match. The time beside the result
count includes the local HTTP request. Average search time measures server searches over the current
and previous 23 UTC hours.

The dashboard lets you search, start indexing, run a safe rebuild, and prune stale index entries. It
exposes aggregate search metrics at `/metrics`. The dashboard refreshes its shared inventory
snapshot at most once per minute. Use `memok logs -n 10` to read the last ten lines. MemOk keeps one
previous log at rotation. It checks the 8 MiB threshold on MCP log writes and dashboard startup.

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

The integration tests use Ollama at `http://127.0.0.1:11434` and the `all-minilm:latest` embedding
model. The migration test also needs `qwen3-embedding:0.6b` by default. Override these values with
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

Run `python3 tests/index_reuse.py BEFORE AFTER` with two MemOk binaries to compare incremental
SQLite indexing. A local stub waits 1 ms per input. The script times a first scan and seven
single-section edits, then checks stored vectors against all 100 sections in the new index.
