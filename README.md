# carryonAI

`carryon` moves your AI coding work to another computer: Claude Code and Codex chats,
unfinished code, and `.env` files, in one encrypted file.

**Status: in development.** Packing, unpacking, and undo work in automatic tests, but have not
been tried on real laptops yet. Keep your own copy of anything important.

```sh
cargo install --path crates/cli

carryon scan    # show what would be moved, changes nothing
carryon pack    # write <project>.carryon and show its passphrase once

# on the other computer
carryon unpack <project>.carryon --to <folder> --dry-run   # show the plan, changes nothing
carryon unpack <project>.carryon --to <folder>             # show the plan, ask, then do it
carryon undo                                               # take the last unpack back
```

- [What was asked for](docs/SPEC.md)
- [What was decided](docs/DECISIONS.md)
