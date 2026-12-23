# MemOk memory details

## Scoped records

Check that the first vault is the intended destination. Scopes organize records without restricting
access. Reuse existing identifiers. For new keys, use lowercase letters, digits and hyphens. Use
`user/main` for the shared profile, `project/<slug>` for one project or `agent/<name>` for an agent.

Example arguments for `remember` after confirming a decision. Use the actual source and date.

```json
{"scope":"project","owner":"demo","key":"storage","value":"SQLite","source":"User, 2026-12-23"}
```

Pass only the first three fields to `recall_memory`. Add `history:true` to inspect conflicts. Keep
dates in the source. Skip duplicate evidence. Use `action:"correct"` only when a confirmed value
supersedes all alternatives. Use `action:"reject"` for one disproved value. Both retain history. Ask
if an unresolved conflict affects the task.

## Markdown notes

Preserve existing paths and permalinks. For new notes, follow vault conventions. Suggested folders
are `profile/`, `interests/`, `projects/`, `infrastructure/`, `tools/` and `practices/`. Write in
Russian unless requested otherwise. Date each changeable fact with its verification date
(YYYY-MM-DD). Preserve unrelated dates.

Read the full affected text with `get_file` and `include_checksum:true`. Pass the returned checksum
as `expected_checksum` to `edit_note`. Use `find` for unique text. Replacing a `section` also
replaces its subsections. On mismatch, reread and reassess. Check that a new path is unused before
calling `write_file`, which can overwrite an existing note.

## Focused retrieval

- Use `keyword` mode for exact names. Use `search_facts` for individual structured facts.
- Use `get_file` with `L1` for highlights and `L2` for the original note.
- Use `build_context` with a small `max_chars` budget for related notes.
- Use `validate_note` to check structure. Use `search_feedback` only on explicit feedback.
