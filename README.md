# carryonAI

`carryon` moves your AI coding work to another computer: Claude Code and Codex chats, unfinished
code, and `.env` files, in one encrypted file.

**Status: in development.** It passes its automatic tests on Linux, macOS, and Windows, but nobody
has tried it on real laptops yet. Keep your own copy of anything important, and see the
[checklist](docs/CHECKLIST.md).

## Quick start

You need [Rust](https://rustup.rs) and Git on both computers.

```sh
cargo install --git https://github.com/phucho0307/carryonAI carryon-cli
```

On the first computer, in your project:

```sh
carryon pack
```

It shows what it will take, asks, and then shows a passphrase once. Move the `.carryon` file any way
you like, and send the passphrase another way. On the second computer:

```sh
carryon unpack my-app.carryon --to my-app
```

It shows what it will change, asks, and then shows how to continue your chats. If you change your
mind, `carryon undo` puts everything back.

## What is moved

| Moved | Not moved |
|---|---|
| Claude Code and Codex chats of this project | Chats of other projects |
| Claude Code memory of this project | Your logins and global settings |
| Commits that you have not pushed | Stashes, submodules, and Git LFS files |
| Staged, unstaged, and new files | Ignored files, unless you add `--include` |
| `.env` and `.env.*` files | `node_modules` and other installed packages. You get the commands to install them |

Useful options:

- `carryon scan` shows what would be moved, and changes nothing.
- `carryon unpack … --dry-run` shows the plan, and changes nothing.
- `carryon unpack … --no-code` brings only chats and env files.
- `carryon unpack … --replace` replaces env files that differ, after a backup.
- `carryon pack --no-env` and `--no-sessions` leave out env files or chats.

## When both computers have something

- **A chat went on in both places:** you get both, one with a new id.
- **An env file is different:** yours stays, unless you add `--replace`.
- **The project has changes of its own:** unpacking stops. Commit them or run `git stash -u` first.

## Limits

- Both computers need the same project. New commits on both sides have to be merged by you, with Git.
- Uncommitted changes stay on the first computer too. If you bring work back to it later, commit or
  stash them there first.
- Text inside chats still mentions the old folder.
- You run it when you switch. It does not sync in the background.

## More

- [Security: what is protected and what is not](SECURITY.md)
- [File format](docs/FORMAT.md)
- [What was asked for](docs/SPEC.md) and [what was decided](docs/DECISIONS.md)

License: [AGPL-3.0-or-later](LICENSE). Parts by others are listed in [THIRD-PARTY.md](THIRD-PARTY.md).
