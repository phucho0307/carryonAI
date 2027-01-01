# The `.carryon` file format, version 2

A `.carryon` file is a [tar](https://www.gnu.org/software/tar/manual/html_node/Standard.html)
archive, compressed with [zstd](https://datatracker.ietf.org/doc/html/rfc8878), and encrypted with
[age](https://age-encryption.org/v1) and a passphrase:

```
age( zstd( tar( manifest.json, file, file, ... ) ) )
```

You can open one without this tool. Do that in a private folder, because everything in it is
readable afterwards:

```sh
age --decrypt project.carryon | zstd -d | tar -x
```

## Encryption

- age with one `scrypt` recipient. Files are written with a work factor of 18. Up to 20 is
  accepted, which needs 1 GiB of memory.
- Not hidden: that it is an age file with a passphrase, and its approximate size.

## Compression

- One zstd frame, with a window of at most 128 MiB. Nothing may follow it.

## Archive

- `manifest.json` comes first. All other files follow in the order of its `entries`.
- Only regular files, and the GNU extension for long names. Everything else is refused, such as
  folders, links, devices, sparse files, and PAX headers. Owners, times, and permissions in the
  headers are ignored.
- After the last file only zero bytes may follow.

| Path | Kind | Contents |
|---|---|---|
| `git/commits.bundle` | `git-bundle` | Commits, made by `git bundle create` |
| `git/staged.patch` | `staged-patch` | `git diff --cached --binary --full-index` |
| `git/unstaged.patch` | `unstaged-patch` | `git diff --binary --full-index` |
| `files/<path>` | `untracked` | Files that Git neither tracks nor ignores |
| `env/<path>` | `env` | `.env` and `.env.*` files that Git does not track |
| `include/<path>` | `included` | Other files that Git ignores |
| `libraries/<path>` | `library` | Files of installed packages |
| `agents/claude-code/sessions/<id>.jsonl` | `session` | A chat |
| `agents/claude-code/sessions/<id>/subagents/…`, `…/tool-results/…` | `session` | Files that belong to a chat |
| `agents/claude-code/sidechains/<id>/agent-….jsonl` | `session` | Subagent chats that are stored next to the chat |
| `agents/claude-code/memory/<path>` | `memory` | Memory files |
| `agents/codex/<place in the Codex folder>` | `session` | A chat, never compressed by itself |

Chats are stored exactly as they were. Paths in them are changed when unpacking.

## Manifest

| Field | Meaning |
|---|---|
| `format_version` | `2`. A higher number is refused before anything else is read |
| `tool_version`, `created_at` | Who made it, and when |
| `source.os` | `linux`, `macos`, or `windows` |
| `source.arch` | The processor, such as `x86_64` or `aarch64` |
| `source.path_style` | `unix` or `windows` |
| `source.project_name`, `source.project_path` | The project folder on the first computer |
| `git.head` | The current commit, or `null` without commits |
| `git.branch` | The current branch, or `null` |
| `git.remote` | `name` and `url`, never with a password. For https also without a user name |
| `git.commits` | `none`, `unpushed`, or `full` |
| `git.requires` | Commits that the target must have before the packed ones fit |
| `git.roots` | The first commits, to recognize the same project |
| `git.newest` | The newest packed commits, at most 500 |
| `git.refs` | With `full`: every branch and tag, as `name` and `id` |
| `agents[]` | `agent` is `claude-code` or `codex` |
| `agents[].sessions[]` | `id`, `folder` in the project, and `entries`, the chat itself first |
| `runtimes` | `required` and `installed` versions, `installs`, the commands to run, `managers` with their versions, and `programs`, other tools that are needed |
| `libraries[]` | `path` of a library folder, and its `links` |
| `libraries[].links[]` | `path` in the library folder, and `target`, relative to the folder of the link |
| `folders` | Empty folders in the project |
| `environments[]` | Python environments: `path`, `python` version, `packages` with `name` and `version`, `own`, folders in the project that are installed in place, and `others`, names of packages from elsewhere |
| `entries[]` | `path`, `kind`, `size`, `sha256`, and if needed `executable` and `modified` |

Unknown fields are ignored. Unknown kinds and unknown chat tools are refused.

## Rules for names

Names are checked when packing and when unpacking. A name is refused when it

- is not relative, or has an empty part, `.`, or `..`
- has a control character or one of `\ : * ? " < > |`
- ends with a dot or a space, or is reserved on Windows, such as `NUL` or `com1.txt`
- is in a `.git` folder, also with a spelling that only some systems treat as `.git`
- looks like a Windows short name, such as `CLAUDE~1`
- is longer than 4096 bytes, or has a part longer than 255 bytes

Two names may not be the same after ignoring letter case, the way accents are stored, and
invisible characters that some systems ignore. A file may not also be the folder of another one.

## Rules for libraries

- The folder is named `node_modules`, `bower_components`, `Pods`, or `vendor`, and is not in
  another library.
- Everything in it has the kind `library`, and nothing of that kind is anywhere else.
- A link target is any number of `..` followed by names. It has to lead to a place in the project
  that follows the rules for names, so also not into `.git`.
- The name of a link is not used by a file, and nothing is below it.

## Rules for tools and environments

- Install commands, managers, and programs are from a fixed list in the program.
- Versions of tools are three numbers. Package names and versions only have ASCII letters, digits,
  and `. - _`, and versions also `!`.
- Nothing in the bundle is at the place of an environment, below it, or above it as a file.

## Limits

At most 200,000 files, links, and empty folders, and 10 GiB before compression, unless the user allows more. The same limits
apply to the files that come out of the Git history, which can be much larger. The manifest
may have at most 128 MiB. A single line of a chat may have at most 256 MiB.

## Sending over the local network

`carryon send` sends the same format. Its passphrase is a random secret of 16 bytes, as 32 hexadecimal
digits.

**Finding the sender.** The receiver sends 32 bytes to the broadcast address of its networks, at the UDP
ports 47815, 47816, and 47817: `carryon?`, the version in 1 byte, now 2, 8 random bytes, and zeros. The
sender listens on the first of these ports that is free. It answers with 27 bytes: `carryon!`, the
version, the same 8 random bytes, 8 random bytes of its own that stay the same while it runs, and its
TCP port with the high byte first.

**Connection.** TLS 1.3 with the application protocol `carryon/2`, and any certificate. Messages are JSON
after their length in 2 bytes, at most 4096 bytes long. Binary values are hexadecimal:

1. Both sides use OPAQUE-3DH from RFC 9807 with ristretto255 and SHA-512, and without a slow function for
   the password. The password is the number as 6 digits. The sender is the server and called
   `carryon sender`, the receiver is the client and called `carryon receiver`, which is also the
   identifier of its entry. The context is the 32 bytes of `tls-exporter` from RFC 9266. The sender
   registers the receiver itself, with new keys every time.
2. The receiver sends `hello` with the message KE1 as `start`. The sender answers the same with KE2, or
   closes the connection when there were too many tries.
3. The receiver sends `proof` with KE3, or `wrong-number`.
4. The receiver sends its `name`.
5. The sender answers `list` with a `size`, followed by `manifest.json`, or `no`.
6. The receiver answers `send`, `nothing-new`, or `no`.
7. The sender answers `bundle` with a `size` and the `secret`, followed by the encrypted bundle. The
   receiver ends with `received`. The `manifest.json` in the bundle must be the one from step 5.

While a person decides, a side sends `wait` every 2 seconds.
