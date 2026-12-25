# Changelog

## Unreleased

## 0.8.0 — 2026-12-25

### Added

- Review memory, resolve proposed facts, preview note changes and restore earlier versions.
- Explain search matches, compare local models and manage previous indexes and vector cache.
- Add `propose_memory`, `list_proposals` and `resolve_proposal` to indexed MCP sessions.

### Changed

- Share background scanning between clients, reuse unchanged file hashes, batch short SQLite notes
  for Ollama and traverse indexed SQLite links.
- Limit batch reads to 100 files and 8 MiB. Support `max_chars` and read logs from the tail.

### Fixed

- Recheck writes before replacement and reserve the memory ledger for memory tools.
- Preserve unrelated archive exclusions, CRLF edits, adjacent headings and YAML terminators.
- Verify embedding origins and staged content. Keep change events consistent across pruning, failed
  deletes, and vault configuration changes.
- Preserve dashboard diagnostics when statistics fail. Report missing vaults and distinguish
  unavailable totals from zero. Explain punctuation in search queries and show matching lines.
- Keep review filters and history pages, load memory events on demand and flag external changes.
  Keep section headings visible and controls within narrow screens.
- Reject stale decisions and unsafe index rollbacks. Preserve unrelated PostgreSQL objects during
  index cleanup. Hide confirmed proposals and disable cleanup for empty vector caches.

## 0.7.0 — 2026-12-23

### Added

- Connect or disconnect Antigravity or all supported clients from the CLI or menu.
- Install the bundled skill on request with `memok skill install`.

### Changed

- Indexed MCP sessions now advertise a smaller tool list by default. Use `--full` with `run` or
  `connect` for individual tool listings. Keep full mode for per-operation client permissions.

### Fixed

- Use a verified Homebrew link for registrations and recognize renamed MemOk executables when
  disconnecting.

## 0.6.0 — 2026-12-23

### Added

- Use the MemOk agent skill and the optional global memory rules in `skills/`.
- Adaptive terminal menu with English and Russian controls, light and dark themes, and scan
  progress.
- Request one sentence or a short overview before reading a complete note. Open indexed notes by
  permanent link and rate search results for repeated queries.
- Keep separate user, project and agent memories with sources, competing values and corrections.
- Extract marked user decisions when importing chats with `--capture-decisions`.

### Changed

- Update FastEmbed to 8.1.0 for local search.
- Hide private blocks and likely credentials from note reads, indexing and chat imports. Refresh
  existing indexes after upgrading.
- Search the dashboard with Enter, expand long results and see average and per-query search times.

## 0.5.2 — 2026-12-23

### Fixed

- Build Linux ARM64 and x86-64 packages on Ubuntu 24.04 to provide the system libraries required by
  ONNX Runtime.

## 0.5.1 — 2026-12-23

### Changed

- Run local models on the CPU on Apple Silicon to reduce peak memory. Skip model startup when
  indexing needs no new local vectors.
- Batch short SQLite notes and reuse prepared statements during indexing.
- Reduce the influence of partial word matches in E5 hybrid searches of SQLite notes and facts.

## 0.5.0 — 2026-12-23

### Changed

- New installations default to SQLite and multilingual E5 Small. Existing configurations stay
  intact.

### Added

- Heading-aware indexing with vector reuse across scans and optional local FastEmbed models.
- Partial reads, optional revision checks, schema inference and a persistent changes cursor.
- Boolean vault scans, ranked fact search, validity dates and per-vault ignore rules.
- Vault diagnostics and ChatGPT and Claude JSON imports with a dry run.
- SQLite with built-in full-text and vector search, including a text-only mode without Ollama.
- Indexed facts, typed links, filtered context with source lines and optional review flags.
- Note validation, section edits, literal replacement and moves within a vault.
- Search explanations and link traversal up to five hops.

### Fixed

- Index Markdown files regardless of extension case. Ignore wikilinks in fenced code examples.
- Keep category and relation filters separate when reviewing facts. Reject invalid date ranges.
- Preserve unnamed sibling sections during edits and reject overlapping text matches.
- Stop reading SQLite context rows when the requested result limit is reached.

## 0.4.0 — 2026-12-23

### Added

- Same-named vaults now have distinct MCP paths. Use the returned `@UUID` to select a vault in
  search.

### Changed

- Qdrant scans index pages incrementally during cleanup. PostgreSQL embeds long notes in batches of
  up to 64 passages and commits each note in one transaction.

### Fixed

- MCP rejects ambiguous writes when a vault name overlaps a folder in the primary vault.
- Linked search results respect the selected vault.
- The dashboard reserves the index before confirming a job and refreshes counts after indexing.

## 0.3.0 — 2026-12-16

### Changed

- MCP reloads folder, exclusion and indexing settings while it runs.
- Large notes use less memory during passage splitting and Qdrant indexing.
- Keyword previews reuse normalized text. Recent file queries keep only the requested results.

### Fixed

- File operations now follow the current folder configuration and stop on invalid settings.
- Literal search handles Greek final sigma consistently.

## 0.2.0 — 2026-12-12

### Added

- Remove stale index entries from the dashboard with confirmation.

### Fixed

- Use the active index after a rebuild and hide disconnected vaults from index listings.
- Preserve directory exclusions during interactive setup.
- Reduce Qdrant transfers, store compact PostgreSQL links and use less memory for text search.
- Show matching text in keyword previews and keep dashboard results tied to the latest query.

## 0.1.2 — 2026-12-12

### Fixed

- Update only changed files when MCP requests reindexing, and report when indexing is already
  running.

## 0.1.1 — 2026-12-12

### Fixed

- Preserve existing notes when a replacement write fails.
- Keep indexed notes when a previously indexed vault unexpectedly appears empty.
- Return distinct Qdrant search results when a long note has many matching passages.
- Bound Qdrant responses for graphs and search, and reuse completed work after indexing errors.
- Remove incomplete migration indexes and reduce repeated dashboard inventory scans.
- Fix dashboard vault selection, index coverage, and language changes after an empty search.

## 0.1.0 — 2026-12-12

### Added

- Create a default MemOk configuration on first launch.
- Open the configuration in the configured terminal editor.
- Serve MCP tools for vault browsing, literal search, wikilinks, and recent changes.
- Allow MCP clients to write and append notes when explicitly enabled.
- Probe the configured Ollama embedding model with `memok status`.
- Build and inspect a Qdrant index with overlapping passages from configured vaults.
- Search indexed notes by meaning, keywords, or both, with optional linked-note expansion.
- Optionally reorder search results with an Ollama generation model.
- Update the index automatically while MCP is running and retry after service failures.
- Report indexing state to CLI and MCP clients.
- Store and search the note index in PostgreSQL with pgvector.
- Create, verify, and activate a separate index when changing database or embedding model.
- Serve a local dashboard for search, index management, and aggregate search metrics.
- Start, restart, and stop the dashboard independently of MCP sessions.
- Stop local MCP sessions, inspect logs, list vaults, and open existing notes in Obsidian.
- Configure vaults, services, and MCP clients through the setup wizard or command-line flags.
- Connect or disconnect supported MCP clients with per-client write permission.
- Check for releases and display update instructions.
- Select a command from an interactive menu when running `memok` in a terminal.
- Detect network mounts on macOS and Linux and use configurable polling for those vaults.
- Notify macOS users when Ollama has not answered the startup probe for two minutes.
- Configure Ollama embedding batch size, parallel requests, and request timeout.

### Fixed

- Use indexed note content for wikilinks in MCP connections and search results.
- Match Obsidian Semantic MCP when reading notes with CRLF or invalid UTF-8.
- Match Obsidian Semantic MCP by limiting literal search and recent changes to the primary vault.
- Match the reference MCP output for indexed search and the list of indexed notes.
- Match the reference YAML header for newly written notes that have no metadata.
- Keep search results from distinct vaults when their displayed paths match. Resolve wikilinks only
  when the target is unique.
- Prevent Qdrant searches and indexing with a model that differs from the collection profile.
- Continue indexing other vaults when one vault fails and report the failed vaults.
- Continue after an individual note fails and report the failed path, including during safe
  rebuilds.
