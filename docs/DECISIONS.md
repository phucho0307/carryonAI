# Decisions

`docs/SPEC.md` is the original request, kept unchanged. This file lists what was
decided afterwards. Where they differ, this file wins.

## Scope

- **Codex chats are in scope**, next to Claude Code. The original request left them out.
- **Directly over the local network, with a number of 6 digits.** The owner asked for this.
  `carryon send` shows the number, it is typed after `carryon receive`, and both people agree. It was a
  QR code first, but holding one laptop in front of the camera of the other is awkward. The encrypted
  file from before stays for computers that are not in the same network. There is no cloud and no
  server in between.
- **Run on demand.** You run a command on each computer when you switch. There is no
  background sync. Chats that changed on both computers are both kept.

## What is moved

- **Everything, so that the project is the same on both computers, without any cloud.** This is
  the default since the owner asked for it, and replaces the rule to skip `node_modules` and
  other ignored files. It includes every commit, branch, and tag, all files that Git ignores,
  installed libraries, and empty folders.
- `--light` makes the small file from the original request: only unpushed commits of the current
  branch, and no ignored files except env files. Other branches with unpushed commits give a
  warning. With no usable remote, every branch and tag is included. `--no-libraries` leaves out
  only the libraries.
- Libraries are `node_modules`, `bower_components`, `Pods`, and the `vendor` folders of Composer
  and Bundler. They are moved and replaced as a whole. When they differ on the target, they are
  replaced after a backup, unless the code there is newer.
- Libraries hold programs for one system and processor. When these differ, they are installed again.
- Always left out, with a message: caches that tools fill again, and other repositories inside the
  project. Python environments only work where they were made, so they are made again.
- "Unpushed" is compared with the last fetch, because the tool makes no network calls.
- All chats started in the repository or a folder inside it, but not in other worktrees.
- For Claude Code also subagent transcripts, saved tool results, and memory files. Memory is
  listed separately because it guides new chats. It is skipped when it is not certain which
  project it belongs to.
- Every `.env` or `.env.*` file that Git does not track counts as an env file, ignored or not,
  so `--no-env` leaves all of them out. Changes to env files that Git tracks are part of the
  code changes and give a warning.
- Links are packed only in libraries, which do not work without them. The original request refuses
  all links, so this is as strict as possible: they are in the list of contents and not in the
  archive, may only lead to a place in the project and not into `.git`, are made last, and
  nothing can be stored below one. All other links are left out.
- `scan` works without a Git repository. `pack` does not.

## Getting it ready to run

- **The project has to run on the other computer without more work.** The owner asked for this. It
  replaces the rule that install commands are only shown and never run. `--no-setup` keeps the old
  behavior.
- You are asked once. The plan lists every tool, its server, and every install command before that.
- Node.js: the one that is there is used when it has the same main version and is not older.
  Otherwise, the exact version of the first computer is downloaded. pnpm, Yarn, Bun, Poetry, PDM,
  and Pipenv follow the same rule, and the version that the project names comes first.
- Python: packing reads the names and versions of all packages in an environment, without running
  it. The other computer makes the environment at the same place, with the same Python version, and
  installs exactly these. On another system, or if that fails, it uses the files of the project,
  with these versions where possible.
- Only names and versions are packed. Packages from other places are listed by name, because their
  address can hold a password.
- Tools go into a folder of their own: `tools` in the state folder, or `~/.local/share/carryon/tools`
  on macOS. Nothing is added to `PATH` or to settings, so `carryon run` is needed to use them.
  `undo` leaves them there for other projects. You can delete the folder at any time, and
  `carryon setup` gets them again.
- Node.js is checked with the checksum from nodejs.org. This finds damage, but not a server that was
  taken over. `uv`, which brings Python, has a fixed version and checksum in the program.
- A failure while installing does not take the project back, because the code and chats are fine.
  `carryon setup` goes on from there.
- `undo` also takes back what was installed. Files that packages generated and Git ignores do not
  count as your work, and may stay in a project that was there before.

## Sending over the local network

- What is sent is the same encrypted bundle that `pack` writes, with a random secret of 128 bits as its
  passphrase. The receiver gets the secret with the bundle, after both people agreed.
- Around it is a TLS 1.3 connection with a new certificate each time. It can lead to anyone until both
  sides have shown that they know the number, so nothing else goes through it before, not even the name
  of a computer.
- **OPAQUE checks the number**, because 6 digits are easy to guess for someone who can try them alone.
  With it, every guess needs a new connection. The result only fits this one TLS connection, so nobody
  in the middle can pass it on.
- **After 3 wrong numbers everything stops, on both sides.** On the sender, a try counts as soon as it
  has answered, also when the visitor leaves then, because the answer is enough to check one guess. On
  the receiver, every answer that does not fit counts, because it can come from someone who only
  pretends to send. The cost is that anyone in the network can use up the tries. That was chosen over
  more guesses.
- It is the crate `opaque-ke`, because it is the only one found for this that outside experts have
  audited (NCC Group, 2021, for WhatsApp). The crate `spake2` would be simpler, but has no audit.
  OPAQUE is made for websites with many users, so the sender plays a website with one.
- `opaque-ke` brings an old `crypto-bigint` with a known weakness (RUSTSEC-2026-0387), for curves that
  are not used here. None of it ends up in the program, which a test checks. So `cargo audit` has an
  exception for it, until `opaque-ke` has a newer one.
- The receiver finds the sender with a broadcast to its local networks on UDP ports 47815 to 47817.
  This needs no other package, and no service of the system. The answer only has a port and a random
  number, and is never longer than the question. Where broadcasts are blocked, `--from` takes the
  address that the sender shows. An address is not a secret, so it may be an argument.
- With two senders in the network, the number is tried at both. With more, the person has to choose
  with `--from`, because every try also counts at the others.
- The person at the sender is asked after the other computer has shown the number, and sees its name.
  Someone could have seen the screen. This is instead of a question at the start, so it is not one more
  click. After a no, the number is dead. It also ends after 15 minutes without use.
- The list of contents goes first, so the receiver shows the whole plan and asks before anything else
  is copied. Only when a chat is already there, the bundle is needed to compare them. Then it is copied
  first, still encrypted, into a file without a name that the system deletes.
- The receiver only connects to addresses in local networks, so nobody can send it to the internet. The
  sender only listens on its own local addresses, at a random port, and only while `carryon send` runs.
- The number and the buttons are on a page in the browser, which is easier to read than a terminal. A
  small server on this computer shows it. It only answers `localhost`, its link works once, and pages
  from elsewhere are refused. If the link is opened a second time, everything stops.
- When no folder was given, the project goes into a folder with its name in the current one. Hidden
  names are refused, because the name comes from the other computer.
- Only IPv4 for now.

## Unpacking

- **Nothing from the bundle is written to disk before you agree**, not even to a temporary
  folder. So the plan only uses the list of contents and the target itself. Whether the
  changes really apply is tried in a private folder right after you agree, still before the
  target is touched.
- The passphrase only proves who made the file, not that it is harmless. Every part of it is
  checked, and the checks when packing and unpacking are the same code.
- Install commands are used only when they are on a short list of known ones. A bundle cannot
  suggest its own. Names and versions of packages can only hold letters, digits, and a few signs.
- Only known path fields in chats are changed. Text inside messages keeps the old paths.
- An existing target must be the same repository, without changes of its own. Its branch may
  only move forward. If it has other commits, unpacking stops, and `--no-code` brings the rest.
- Env files, memory, and other files that differ on the target stay as they are. `--replace`
  backs them up and replaces them.
- A chat that went on differently on both computers is added as a copy with a new id. The id
  depends on the contents, so unpacking twice does not add it twice.
- `.claude/settings.local.json` needs `--local-settings`. There is a warning for other files
  that can make programs run commands, such as `.vscode/tasks.json`.
- Nothing is read or written through links in the target.
- Order after you agree: take everything out into a private folder, try the code changes in a
  separate Git store, make backups, write a journal, and only then change the target. New
  projects are prepared next to their place and moved there in one step.
- A failure takes everything back. After a crash, the next unpack stops and asks for `undo`.
- `undo` first checks every file. If one was changed since the unpack, it lists them and changes
  nothing. In a project that the unpack made, new files, commits, branches, or settings also
  stop it. Installed packages, such as `node_modules`, do not.
- Text in a chat that you continued after unpacking counts as a change, so `undo` then refuses.
- Replaced libraries are kept in `.git/carryon` of the project until 3 newer unpacks were made,
  because only a move on the same disk is quick and safe.
- After `undo`, unused commit data stays in the target's Git store until Git cleans it up.

### Known limit: going back and forth

Packing does not clean up the first computer. If you moved uncommitted changes from A to B, and
then pack on B, unpacking on A stops because A still has its old uncommitted changes. Commit
them or run `git stash -u` on A first. Committing before you switch avoids this.

## Limits and storage

- At most 200,000 files and 10 GiB before compression, adjustable with flags.
- The same limits count for the files that come out of the packed Git history. A few kilobytes of
  history can describe billions of files. This is counted before any of them is written.
- Names that some systems treat as another name are refused, or treated as that other name: Windows
  short names such as `CLAUDE~1`, and names with invisible characters.
- `undo` keeps the last 3 backups in a private folder outside the project: `CARRYON_STATE_DIR`,
  or `~/.local/state/carryon` on Linux, `~/Library/Application Support/carryon` on macOS, and
  `%LOCALAPPDATA%\carryon` on Windows. Backups of env files and chats are not encrypted.

## Verified storage formats

Checked by running each tool, looking only at structure:

| | Claude Code 2.1.358 | Codex 0.180.0 |
|---|---|---|
| Root | `~/.claude` or `CLAUDE_CONFIG_DIR` | `~/.codex` or `CODEX_HOME` |
| Chats | `projects/<folder>/<id>.jsonl` | `sessions/YYYY/MM/DD/rollout-<time>-<id>.jsonl` |
| Project found by | folder name, then `cwd` | `cwd` in the first line |
| Also | `<id>/subagents`, `<id>/tool-results`, `memory` | `archived_sessions`, `.jsonl.zst` |

- Claude Code folder names: each UTF-16 unit that is not an ASCII letter or digit becomes `-`.
  Names over 200 characters are cut there and get `-` and a hash of the path.
- Codex resumed a chat that was copied to an empty `CODEX_HOME` with its paths rewritten, on
  Linux, against a fake local model server. Its databases were not copied.
- Both tools resumed a chat that `carryon` moved to another home folder and a renamed project,
  on Linux, against a fake local model server. The earlier messages reached the model.
- Permission settings planted in a chat had no effect in `claude -p --resume` and
  `codex exec resume`. The interactive screens were not checked.
- `subagents`, `tool-results`, and `memory` come from the specification. This was a fresh
  machine without such files, and without any data from macOS or Windows.
- Codex `.jsonl.zst` files were found by looking at the program, not at a real file.
