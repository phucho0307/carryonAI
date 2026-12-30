# Decisions

`docs/SPEC.md` is the original request, kept unchanged. This file lists what was
decided afterwards. Where they differ, this file wins.

## Scope

- **Codex chats are in scope**, next to Claude Code. The original request left them out.
- **Encrypted file first, Wi-Fi later.** v0.1 makes a file that you move yourself. A later
  version sends the same file directly between two computers after you type a short code.
- **Run on demand.** You run a command on each computer when you switch. There is no
  background sync. Chats that changed on both computers are both kept.

## What is moved

- Unpushed commits of the current branch. Other branches with unpushed commits give a
  warning. `--full-history` includes every branch and tag.
- With no usable remote, every branch and tag is included.
- "Unpushed" is compared with the last fetch, because the tool makes no network calls.
- All chats started in the repository or a folder inside it, but not in other worktrees.
- For Claude Code also subagent transcripts, saved tool results, and memory files. Memory is
  listed separately because it guides new chats. It is skipped when it is not certain which
  project it belongs to.
- Every `.env` or `.env.*` file that Git does not track counts as an env file, ignored or not,
  so `--no-env` leaves all of them out. Changes to env files that Git tracks are part of the
  code changes and give a warning.
- Links are never packed.
- `scan` works without a Git repository. `pack` does not.

## Limits and storage

- At most 200,000 files and 10 GiB before compression, adjustable with flags.
- `undo` keeps the last 3 backups in a private folder outside the project (milestone 4).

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
- Claude Code resume has not been tried yet.
- `subagents`, `tool-results`, and `memory` come from the specification. This was a fresh
  machine without such files, and without any data from macOS or Windows.
- Codex `.jsonl.zst` files were found by looking at the program, not at a real file.
