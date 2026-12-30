# Check it on two real laptops

This has only been tested automatically, and on Linux with fake model servers. Use a small project
that is on GitHub, not your most important one. It takes about 15 minutes.

**On laptop A**

1. [ ] In the project, start `claude`, tell it "remember the word pineapple", and close it. If you
   use Codex, do the same there.
2. [ ] Change one file without committing, and make one commit without pushing.
3. [ ] Run `carryon scan`. It shows the chat, the change, the commit, your libraries, and the names
   of your env files, but none of their values.
4. [ ] Run `carryon pack` and write the passphrase down.
5. [ ] Move the `.carryon` file to laptop B.

**On laptop B**, with Claude Code installed and logged in

6. [ ] Run `carryon unpack <file> --to <new folder> --dry-run`. The plan looks right, and the new
   folder does not exist.
7. [ ] Run the same without `--dry-run` and answer `y`.
8. [ ] In the new folder, `git status` and `git log` show the change and the commit from step 2.
9. [ ] It says "Everything is ready". The app starts with the command that was shown, or with your
   usual one, without installing anything yourself.
10. [ ] Run the `claude --resume …` line that was shown. Ask "which word did I tell you?". It says
    pineapple. **This is the most important step.**
11. [ ] It asks for permission as usual, and did not take over a more open mode from laptop A.
12. [ ] The same for `codex resume …`.

**Undo**

13. [ ] Unpack into another new folder, do not open the chat, and run `carryon undo`. The folder and
    the chat are gone.

If a step fails, write down the step, both systems, and the versions from `claude --version`,
`codex --version`, and `carryon --version`. Please do not share the `.carryon` file or a chat.

## Still to test on real laptops

- macOS and Windows with real chats, and moving between two different systems
- Real accounts, and the interactive screens of both tools
- Chats with subagents, saved tool results, and memory
- Old and compressed Codex chats
- Libraries on macOS and Windows, and between Macs with different processors
- Getting ready on a laptop without Node.js and Python, also from a Mac to Windows and back
- Ctrl-C in a program that was started with `carryon run` on Windows
- Large projects, Git LFS, and projects with Windows line endings
- Passphrase questions in the usual terminals on macOS and Windows
- `git clone` with your own way to log in
- How long it takes on a slow laptop
