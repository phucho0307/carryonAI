# carryonAI

`carryon` moves your AI coding work to another computer: Claude Code and Codex chats,
unfinished code, and `.env` files, in one encrypted file.

**Status: in development.** You can look at a project and pack it. Opening the file on the
other computer is not built yet, so do not rely on this to move real work.

```sh
cargo install --path crates/cli

carryon scan    # show what would be moved, changes nothing
carryon pack    # write <project>.carryon and show its passphrase once
```

- [What was asked for](docs/SPEC.md)
- [What was decided](docs/DECISIONS.md)
