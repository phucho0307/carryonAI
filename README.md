# carryonAI

`carryon` moves your AI coding work to another computer: Claude Code and Codex chats,
unfinished code, and `.env` files, in one encrypted file.

**Status: in development.** You can pack a project, and see on the other computer what
unpacking would do. The unpacking itself is not built yet, so do not rely on this to move real
work.

```sh
cargo install --path crates/cli

carryon scan    # show what would be moved, changes nothing
carryon pack    # write <project>.carryon and show its passphrase once

# on the other computer: check the file and show the plan, changes nothing
carryon unpack <project>.carryon --to <folder> --dry-run
```

- [What was asked for](docs/SPEC.md)
- [What was decided](docs/DECISIONS.md)
