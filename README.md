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

Follow the setup prompts. Enter your vault path, keep the local search defaults, and answer `y` for
your assistant. The first model download is about 480 MiB. For keyword search without the download,
choose `none` when asked for a model.

Restart your assistant. Once MemOk has finished reading your notes, try this prompt.

> Find a decision I made recently. Summarize it in one sentence and show me the file it came from.

Prefer to browse first? Run `memok dashboard` to search your notes in a browser.

## What stays private?

MemOk searches on your computer and works offline after setup. Your assistant can read notes in the
folders you connect. If you use a hosted assistant, it may send retrieved text to its provider.
Leave write access off unless you want the assistant to edit files.

## Learn more

- [Connect Codex, Claude, OpenCode, Pi or Antigravity](docs/guide.md#set-up-vaults-and-clients)
- [Choose a search model or database](docs/guide.md#configure-search-and-indexing)
- [Bring in ChatGPT and Claude conversations](docs/guide.md#import-chatgpt-and-claude-exports)
- [Install from source and explore commands and tools](docs/reference.md)
- [See what changed](CHANGELOG.md) · [Apache 2.0 license](LICENSE)
