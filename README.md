# carryonAI

`carryon` makes a project on laptop B the same as on laptop A, and ready to run: code, files,
installed libraries, `.env` files, and your Claude Code and Codex chats. Laptop A shows a short
number, you type it on laptop B, both of you agree, and the project goes directly over your own Wi-Fi,
encrypted. If laptop B lacks the right Node.js, Python, or packages, it gets those too. There is no
cloud and no account.

**Status: in development.** It passes its automatic tests on Linux, macOS, and Windows, but nobody
has tried it on real laptops yet. Keep your own copy of anything important, and see the
[checklist](docs/CHECKLIST.md).

## Quick start

You need [Rust](https://rustup.rs) and Git on both computers.

```sh
cargo install --git https://github.com/phucho0307/carryonAI carryon-cli
```

Connect both laptops to the same Wi-Fi. On laptop A, in your project:

```sh
carryon send
```

On laptop B, in the folder where you keep your projects:

```sh
carryon receive
```

Both open a page in your browser. Laptop A shows a number with 6 digits. Type it on laptop B, which
finds laptop A by itself. Then press **Send** on laptop A, look at the list on laptop B, and press
**Agree**.

Then start your app as usual, with `carryon run` in front if it says so:

```sh
cd my-app
carryon run npm run dev
```

If you change your mind, `carryon undo` puts everything back.

### Without a shared Wi-Fi

`carryon pack` writes the same into one encrypted file and shows a passphrase once. Move the file any
way you like, and send the passphrase another way. On the other computer, run
`carryon unpack my-app.carryon --to my-app`.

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
- `carryon receive --to <folder>` puts the project somewhere else.
- `carryon receive --from <address>` helps when laptop A is not found. Laptop A shows its address.
- `carryon send --no-browser` and `carryon receive --no-browser` stay in the terminal.
- `carryon unpack … --dry-run` shows the plan, and changes nothing.
- `carryon receive --no-setup` downloads and installs nothing, and shows the commands instead.
- `carryon receive --no-code` brings only chats and env files.
- `carryon receive --replace` replaces files that Git does not know and that differ, after a backup.
- `carryon send --light` leaves out libraries, ignored files, and commits that are on GitHub. The other
  computer downloads those.
- `carryon send --no-libraries`, `--no-env`, and `--no-sessions` leave out one thing.

`unpack` has the same options as `receive`, and `pack` the same as `send`.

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
- Some guest networks, and firewalls at work, keep laptops apart. Use a phone hotspot or a file then.

## More

- [Security: what is protected and what is not](SECURITY.md)
- [File format](docs/FORMAT.md)
- [What was asked for](docs/SPEC.md) and [what was decided](docs/DECISIONS.md)

License: [AGPL-3.0-or-later](LICENSE). Parts by others are listed in [THIRD-PARTY.md](THIRD-PARTY.md).
