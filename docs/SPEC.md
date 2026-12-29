Build carryon: move an AI coding workspace to another laptop

You are building an open source Rust CLI. carryon is a placeholder name, so keep it in one constant.

Goal

A developer runs one command on laptop A, copies one encrypted file to laptop B, runs one command there, and continues coding: same Claude Code chats, same uncommitted code, same .env files, plus the exact commands to reinstall dependencies.

Success means this works when the username, project path, or operating system differs between the two laptops.

How to work

1. Before writing code, inspect the environment, then ask me every question you have in one message. After I answer, work through all milestones without stopping unless you are truly blocked.
2. Do not trust the storage details below blindly. Verify them against the installed Claude Code version and real files in ~/.claude/projects. Look at structure and field names only. Never print chat contents or secrets.
3. Never write to my real ~/.claude or my real projects. All tests use temporary directories.
4. Commit after each milestone, only when cargo fmt --check, cargo clippy --all-targets -- -D warnings, and cargo test pass.
5. If something here is wrong or unsafe, say so and propose a fix.

Scope of v0.1

In scope: Claude Code sessions, Git repositories, .env files, runtime detection, and one encrypted bundle file.

Out of scope, do not build: Codex, Cursor, LAN transfer, cloud, accounts, telemetry, GUI, databases, Docker volumes. The tool makes no network calls, except git clone during unpack after the user confirms.

Architecture

Cargo workspace:

• crates/core: all logic. No printing, no prompts, no process::exit. It returns typed plans, reports, and errors, because a Tauri app will reuse it later.
• crates/cli: argument parsing, prompts, and output only.

Put chat tools behind an AgentAdapter trait (discover, export, plan import, import), with ClaudeCodeAdapter as the only implementation. Call the system git through std::process::Command with argument arrays, never a shell string.

Suggested crates: clap, serde, serde_json (with preserve_order and arbitrary_precision), age, tar, zstd, sha2, thiserror, anyhow (CLI only), tempfile, secrecy, uuid. Check current versions and APIs before using them.

Commands

• carryon scan [PATH] [--json]: read only. Shows sessions, Git state, env file names, runtimes, estimated size, and warnings.
• carryon pack [PATH] [-o FILE] [--include GLOB] [--no-env] [--no-sessions]: shows the list, asks for confirmation, writes <project>.carryon.
• carryon unpack FILE --to PATH [--dry-run]: decrypts, validates, shows the full plan, asks, then applies it.
• carryon undo [ID]: restores what the last unpack changed.

Provide --yes and --passphrase-stdin for scripts. Never accept a passphrase as a command argument.

Claude Code sessions

Expected layout, to be verified:

• The root is ~/.claude, or CLAUDE_CONFIG_DIR when set.
• Transcripts are at projects/<encoded path>/<session uuid>.jsonl. The folder name comes from the absolute project path with special characters replaced by -.
• The project folder may also hold subagent transcripts, tool results, and memory files.

Rules:

• The encoding is lossy, so never decode a folder name back into a path. Match a project by encoding its path, then confirm with the cwd field inside the transcript.
• Handle sessions started in subdirectories of the repository.
• Stream JSONL line by line. Files can be hundreds of MB.
• Rewrite paths only in known structural fields such as cwd. Never run a global find and replace, and leave message text and tool output unchanged.
• Match whole path components, so /work/app does not match /work/app2. Convert separators between Windows and Unix.
• Preserve unknown fields. Copy malformed lines unchanged and report how many there were.
• Warn if a session changed in the last 60 seconds, because it may still be running.

If the session id already exists on the target, compare after path rewriting:

• Identical: skip.
• Local is a prefix of incoming: back up, then replace.
• Incoming is a prefix of local: keep local.
• Diverged: keep local, and import the incoming one under a new UUID with its session id fields updated.

Git state

• Record the branch, HEAD, and remote URL with any embedded credentials removed.
• Put commits that no remote has into a git bundle. With no remote, bundle the full history. Handle the empty bundle case.
• Save staged and unstaged changes as two separate binary patches, and copy untracked files that are not ignored. Staged and unstaged state must survive the round trip.
• Refuse to pack during a merge, rebase, or cherry pick. Warn about submodules, Git LFS, and stashes, which v0.1 does not transfer.
• If the target is missing, clone the remote or restore from the bundle. If the target exists, require the same repository and a clean working tree. Never discard work on the target.

Env files and runtimes

• Find ignored files named .env or .env.*, plus --include matches. Skip node_modules, virtual environments, and build folders.
• Show file names, never values.
• Detect Node and Python versions, package managers, and lockfiles. On the target, report what is missing and print the install commands. Never run them.

Security requirements

• Pipeline: tar, then zstd, then age passphrase encryption. Do not write custom cryptography.
• Generate a strong passphrase by default and show it once. If the user picks one, require at least 12 characters.
• Treat every bundle as hostile, even after decryption. Reject absolute paths, .., symlinks, hard links, device files, Windows reserved names, duplicate entries, and paths that differ only by case.
• Never write through an existing symlink on the target.
• Enforce limits on entry count and total extracted size.
• Allow only https, ssh, and git@host:path remotes. Reject ext::, file://, and any URL starting with -.
• Never import Git hooks or Git config. Skip .claude/settings.local.json by default and explain that it can contain hooks that run commands.
• Never pack Claude or Codex login credentials.
• On Unix, create bundles, env files, transcripts, and backups with mode 0600, and directories holding them with 0700.
• Warn on pack that chats may contain secrets.
• Never log chat contents, env values, or passphrases.

Bundle format

Include manifest.json with format version, tool version, creation time, source OS, source project path, Git metadata, and each entry's path, kind, size, and SHA 256. Reject newer format versions with a clear message. Document the format in docs/FORMAT.md.

Safe writes

Unpack runs in this order: decrypt, validate everything, build the plan, confirm, stage in a private temporary directory, back up, then move into place with atomic renames. Write a journal so that a failure halfway rolls back automatically. undo uses the same journal, and must refuse to overwrite files the user has edited since the unpack.

Tests

Use synthetic fixtures only. Cover at least:

1. Full round trip with a different home directory and project path.
2. Windows path to Unix path, and the reverse.
3. Staged, unstaged, untracked, binary, deleted, and unpushed changes.
4. All four session conflict cases.
5. Malformed JSONL, unknown fields, Unicode, and paths with spaces.
6. Wrong passphrase, corrupted file, and truncated file.
7. Every hostile bundle rule listed above.
8. A failure injected halfway through unpack leaves the target unchanged.
9. undo restores the original state.
10. Output never contains a planted fake secret.

Add GitHub Actions for Linux, macOS, and Windows.

Milestones

1. Workspace, CI, error types, and Claude Code discovery with scan.
2. Git and env capture, manifest, and pack.
3. Validation, path rewriting, and unpack --dry-run.
4. Real unpack, backup, rollback, and undo.
5. Hostile input tests, README, docs/FORMAT.md, SECURITY.md, and an AGPL 3.0 license.

Definition of done

• All checks pass locally. Report CI honestly if it has not run on every system.
• The README has a 30 second quick start, what is and is not transferred, and known limits.
• Give me a short manual checklist to confirm on two real laptops that claude --resume opens a transferred chat. Do not claim this works until I have tested it.
• End with what you built, what you could not verify, and the three biggest remaining risks.

Start by inspecting the environment, then send me all your questions.

## Extra context

* The repo is named carryonAI. Keep the command name `carryon`.
* First, save this whole prompt as docs/SPEC.md, commit and push it.
* You are in a cloud VM and I have no laptop right now. There is no
  real chat history of mine here. Check the transcript format using
  this VM's own session files, structure only, and use synthetic
  fixtures for tests.
* Commit and push after every milestone.
* Stop after milestone 2 and give me a short summary.
* List everything that still needs testing on real laptops.
