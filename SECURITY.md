# Security

## Report a problem

Please do not describe the problem in a public issue. Use **Security → Report a vulnerability** on
the GitHub page of this project. If that button is not there, open an issue that only says that you
found a security problem, without details, and wait for an answer. Never attach a real `.carryon`
file, chat, or env file.

## What a `.carryon` file holds

Your chats, your whole project, and the values in your `.env` files. Also files that Git ignores,
such as local databases and private keys, so look at the list before you agree. Chats often contain
passwords and keys that were pasted or printed in them. Treat the file like a list of your
passwords:

- Send the passphrase another way than the file, for example by reading it out.
- Delete the file when you no longer need it. If it was in a cloud folder, delete it there too.
- Anyone with the file can try passphrases for as long as they like. The generated one is far too
  strong for that. A short or common one of your own may not be.

## Sending over Wi-Fi

- The number on laptop A is the key to your project. Do not show it on a shared screen or in a call. It
  is new every time, and stops working after 3 wrong tries, after a no, or after 15 minutes without use.
  So a stranger in your Wi-Fi has a chance of 1 in 333,333 to guess it, and then still needs your
  **Send**. Anyone in the network can use up the tries, and then you have to start again.
- Laptop A asks before it sends, and shows the name of the computer that has the number. Say no if it
  is not yours. Any computer can call itself what it likes, so look at the other screen too.
- Laptop B asks your whole local network where laptop A is, and laptop A answers. Others can see that
  `carryon` runs there, but not your name, the project, or the number.
- Both laptops prove that they know the number with OPAQUE
  ([RFC 9807](https://datatracker.ietf.org/doc/rfc9807/)), a method for passwords that are easy to
  guess: someone who listens, or who answers instead of laptop A, cannot find out the number. The
  program for it, [`opaque-ke`](https://github.com/facebook/opaque-ke), was audited by NCC Group in
  2021. It has changed since then, and how `carryon` uses it was not audited. So it is not the only
  protection: it runs inside an encrypted TLS 1.3 connection, and laptop A asks you in any case.
- Others in the same Wi-Fi can see that two computers exchange data and how much, but not what. They
  can disturb the connection, but not read or change anything.
- Laptop A only accepts connections while `carryon send` runs. Your firewall may ask you to allow it.

## What it protects against

| Risk | What `carryon` does |
|---|---|
| Someone finds the file | It is encrypted with [age](https://age-encryption.org) and a passphrase. There is no encryption code of our own |
| The file was changed on the way | It does not open |
| The sender or their computer is not trustworthy | Everything in the file is checked again after it is decrypted. See below |
| Something goes wrong halfway | Everything is put back. After a crash, `carryon undo` does it |
| Others use the same computer | On Linux and macOS, the file, env files, chats, and backups can only be read by you. On Windows this depends on the folder |

A file is refused when it has names that lead out of the project, links that do, devices, repeated
names, names that are the same on some systems, hidden data, contents that do not match its list,
too much data, Git addresses that could run a command, chat logins, install commands that `carryon`
does not know, or package names that could be something else. The full list is in [docs/FORMAT.md](docs/FORMAT.md).

`carryon` also

- writes nothing from the file to disk before you agree
- never writes through links in your project or your chat folders
- never moves Claude or Codex logins, Git hooks, or Git settings
- runs nothing and does not use the network before you agree. The plan shows every address, tool,
  and install command first. `--no-setup` leaves all tools and installs out
- downloads tools only over a secure connection and from their official servers, and checks them
  against a checksum
- sends nothing about you or the project to those servers, apart from the names of the packages that
  the package managers ask for
- never prints chat contents or env values
- lets nobody else use its page in the browser, neither other computers nor other websites

## What it does not protect against

- **The code itself.** A project from someone else can hold harmful code, like any download.
  **Installing its packages already runs code**, so unpack a project that you do not fully trust with
  `--no-setup`, and look at it before you run it or open it in an editor. Take extra care with
  `--yes`, which does not ask.
- **Files that make other programs run commands**, such as `.vscode/tasks.json` or
  `.claude/settings.json`. You get a warning for well-known ones that are new. Ones that are part
  of the Git history are not listed.
- **Chats and memory files can influence the AI.** A chat from someone else can contain
  instructions for it. Only continue chats that you trust.
- **Installed libraries.** They come from the other computer and not from the official registry, and
  are not compared with it. If you do not trust that computer, delete them and install again.
- **Other programs on your computer** that run as you can read everything you can. Other people who
  are logged in to the same computer could try to open the page before your browser does. Then your
  browser says that the link was already used, and everything stops.
- **Backups.** The last 3 unpacks can be undone. For that, replaced env files and chats are kept in
  a private folder, not encrypted. Replaced libraries are kept in `.git/carryon` of the project.
  [docs/DECISIONS.md](docs/DECISIONS.md) says where. You can delete that folder at any time when no
  unpack is running.
- **Traces on the disk.** Deleted files can sometimes be recovered. Use full disk encryption.
