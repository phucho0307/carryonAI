# Check it on two real laptops

This has only been tested automatically, and on Linux with fake model servers. Use a small project
that is on GitHub, not your most important one. It takes about 15 minutes.

**On laptop A**

1. [ ] In the project, start `claude`, tell it "remember the word pineapple", and close it. If you
   use Codex, do the same there.
2. [ ] Change one file without committing, and make one commit without pushing.
3. [ ] Run `carryon scan`. It shows the chat, the change, the commit, your libraries, and the names
   of your env files, but none of their values.
4. [ ] Connect both laptops to the same Wi-Fi, and run `carryon send`. A page with a number opens. If
   the computer asks whether `carryon` may accept connections, allow it.

**On laptop B**, with Claude Code installed and logged in

5. [ ] In the folder with your projects, run `carryon receive`. A page opens and asks for the number.
6. [ ] Type the number. Laptop B finds laptop A by itself. Laptop A asks whether to send to laptop B.
   Press **Send**.
7. [ ] Laptop B shows the list, and the project folder does not exist yet. Press **Agree**.
8. [ ] In the new folder, `git status` and `git log` show the change and the commit from step 2.
9. [ ] It says "Everything is ready". The app starts with the command that was shown, or with your
   usual one, without installing anything yourself.
10. [ ] Run the `claude --resume …` line that was shown. Ask "which word did I tell you?". It says
    pineapple. **This is the most important step.**
11. [ ] It asks for permission as usual, and did not take over a more open mode from laptop A.
12. [ ] The same for `codex resume …`.

**Undo**

13. [ ] Send it again, with `carryon receive --to <another new folder>`. Do not open the chat, and run
    `carryon undo`. The new folder is gone, and the first one is still there.

**Without Wi-Fi**

14. [ ] On laptop A, run `carryon pack` and write the passphrase down. Move the file to laptop B, and run
    `carryon unpack <file> --to <a third new folder>`.

If a step fails, write down the step, both systems, and the versions from `claude --version`,
`codex --version`, and `carryon --version`. Please do not share the `.carryon` file or a chat.

## Still to test on real laptops

- Whether laptop B finds laptop A in real Wi-Fi, with different routers and with the firewalls of macOS
  and Windows. If it does not, use the line with `--from` that laptop A shows
- Sending over real Wi-Fi, and how fast it is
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
