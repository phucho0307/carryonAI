# carryonAI

`carryon` makes a project on laptop B the same as on laptop A, and ready to run: code, files,
installed libraries, `.env` files, and your Claude Code and Codex chats. If laptop B lacks the right
Node.js, Python, or packages, it gets those too. Everything of yours goes into one encrypted file
that you move yourself. There is no cloud and no account.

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

It shows what it will change, asks once, and does all of it. Then start your app as usual, with
`carryon run` in front if it says so:

```sh
cd my-app
carryon run npm run dev
```

If you change your mind, `carryon undo` puts everything back.

## What is moved

| Moved | Not moved |
|---|---|
| All code, with every commit, branch, and change | Stashes, submodules, and Git LFS files |
| New files, and files that Git ignores | Links, except in libraries |
| Libraries, such as `node_modules` | Databases and services outside the project folder, such as Docker |
| The versions of Node.js, Python, and their package managers | Other languages. You are told what is missing |
| Python environments: the same packages are installed again | Python packages from private servers, and Conda |
| `.env` files | `.claude/settings.local.json`, unless you add `--include` |
| Claude Code and Codex chats of this project, and Claude Code memory | Your logins and global settings, and chats of other projects |

## Getting it ready to run

- Libraries only work on the same kind of computer. From a Mac to Windows, for example, `carryon`
  installs them again from the project's lockfile instead of copying them.
- Tools that laptop B lacks are downloaded from nodejs.org, npmjs.com, and pypi.org into a folder of
  `carryon`. Your other projects and settings do not change.
- `carryon run <command>` uses these tools. `carryon run` alone opens a shell with them.
- If something fails, for example because you are offline, the project is still there. Run
  `carryon setup` in it to try again.
- If nothing is missing, unpacking needs no internet.

Useful options:

- `carryon scan` shows what would be moved, and changes nothing.
- `carryon unpack … --dry-run` shows the plan, and changes nothing.
- `carryon unpack … --no-setup` downloads and installs nothing, and shows the commands instead.
- `carryon unpack … --no-code` brings only chats and env files.
- `carryon unpack … --replace` replaces files that Git does not know and that differ, after a backup.
- `carryon pack --light` makes a small file without libraries, ignored files, and commits that are
  on GitHub. The other computer downloads those.
- `carryon pack --no-libraries`, `--no-env`, and `--no-sessions` leave out one thing.

## When both computers have something

- **A chat went on in both places:** you get both, one with a new id.
- **An env file or ignored file is different:** yours stays, unless you add `--replace`.
- **Libraries are different:** they are replaced, and `undo` brings yours back.
- **The project has changes of its own:** unpacking stops. Commit them or run `git stash -u` first.

## Limits

- The project has to be a Git repository. `git init` is enough.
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
