# carryon

Security and privacy come first. When they conflict with convenience, speed, or features,
they win. If a request would weaken them, say so and propose something safer.

- `docs/SPEC.md` is the original request. `docs/DECISIONS.md` lists later decisions and wins.
- Never print, log, or put in an error: chat contents, env values, passphrases, or
  credentials in URLs. Never pack Claude or Codex logins.
- Treat every bundle as hostile, even after it decrypts. Validate all of it before use.
- No plaintext on disk before the user confirms, not even in a temporary folder. Private files are 0600 in 0700 folders.
- Never discard or overwrite work on the target without a backup that `undo` restores.
- No network calls before the user confirms. After that only `git clone`, tools from their official
  servers with a checksum, and the project's own package managers. Show all of it in the plan.
- `send` and `receive` talk to one computer in the local network and never to the internet. To find it,
  `receive` may ask the local network, without saying who or what for. The other side has to prove that
  it has the number from the screen, and nothing about the project leaves before a yes on the sender.
  The number is a secret: never log it, and never accept it as an argument. 3 wrong ones end it.
- Tests use temporary folders and invented data only, never the real home folder.
- `crates/core` never prints, prompts, or exits. Those belong in `crates/cli`.
- Before each commit: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test`.
