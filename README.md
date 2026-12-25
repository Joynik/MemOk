# MemOk

**Ask your AI assistant about your notes, even when you can’t remember the exact words.**

MemOk helps your assistant find answers in the Markdown files you already keep. Your notes stay in
their folders. You can open them in Obsidian, edit them in any text editor, or share them through
Git.

![You ask where your travel photos are backed up. MemOk finds a note about a second copy on the blue drive in your desk.](docs/assets/recall.svg)

## What can I ask?

- **“Why did we choose this database?”** Find the decision and ask for the note that explains it.
- **“What changed while I was away?”** Catch up on recent edits across your project notes.
- **“Where did I write about the train home?”** Find a travel plan even if you called it a rail
  itinerary.

Try a question in your own language. MemOk includes multilingual search, and you can always ask for
the original passage to check an answer.

## Try it

You’ll need an existing Obsidian vault and an AI assistant such as Codex or Claude Code. On Apple
Silicon Macs and Linux (ARM64 or x86-64), install MemOk with [Homebrew](https://brew.sh/).

```sh
brew install joynik/tap/memok
memok init
```

1. Enter the full path to your Obsidian vault (the folder containing your notes). Press Enter on an
   empty line when you’ve added all your folders.
2. Press Enter to keep the suggested settings. The first model download is about 480 MiB. For
   keyword search without the download, enter `none` at the model prompt.
3. Answer `y` for your assistant. Leave editing off to start with read-only access. Restart your
   assistant and give MemOk time to read your notes.

Try asking your assistant a question you can check against a familiar note.

> Find a decision I made recently. Summarize it in one sentence and show me the file it came from.

## Use the terminal menu

Type `memok` in your terminal and press Enter to open the menu. Use **↑** and **↓** to move. Read
the hint on the right or below the list in a narrow window. Press **Enter** to select an item. Press
**Esc** or **q** to leave the main menu.

Select **Language** to switch between English and Russian, or **Theme** to switch between dark and
light colors. MemOk remembers your choices.

| I want to… | Choose | Or type |
| --- | --- | --- |
| Search my notes in a browser | Open dashboard | `memok dashboard` |
| See which folders I connected | List vaults | `memok vaults` |
| Check how many notes MemOk has indexed | Service status | `memok status` |
| Scan my notes again | Reindex vaults | `memok reindex` |

**Missing a note?** Check **List vaults** first. If the folder is missing, run **Set up MemOk** to
add it. If the folder is correct, try **Reindex vaults**, then search for the note’s title in the
dashboard.

## Connect your assistant

The optional [MemOk skill](skills/memok/SKILL.md) teaches your assistant when to search or save
memories. The MCP connection gives it access to your notes. You can set up both from the `memok`
menu or use these commands.

```sh
# Install the skill in ~/.agents/skills/memok/
memok skill install

# Connect Codex with read-only access
memok connect codex
```

Replace `codex` with `claude-code`, `claude-desktop`, `opencode`, `pi` or `antigravity`. Use `all`
to manage all six clients at once.

To let Codex save memories and edit notes, run `memok connect codex --allow-write`. To remove the
connection, run `memok disconnect codex`. Restart the assistant after changes.

## What stays private?

MemOk searches on your computer and works offline after setup. Your assistant can read notes in the
folders you connect. If you use a hosted assistant, it may send retrieved text to its provider.
Leave write access off unless you want the assistant to edit files.

## Learn more

- [Connect Codex, Claude, OpenCode, Pi or Antigravity](docs/guide.md#set-up-vaults-and-clients)
- [Review memory, restore notes and manage disk space](docs/guide.md#review-memory-and-recover-notes)
- [Choose a search model or database](docs/guide.md#configure-search-and-indexing)
- [Bring in ChatGPT and Claude conversations](docs/guide.md#import-chatgpt-and-claude-exports)
- [Install from source and explore commands and tools](docs/reference.md)
- [See what changed](CHANGELOG.md) · [Apache 2.0 license](LICENSE)
