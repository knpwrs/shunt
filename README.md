# Shunt

Shunt is a terminal multiplexer built with Ratatui and tui-term. Each tab has its own shell rail and an optional drawer pane.

Shunt runs as a client and a server. The server owns the shells and draws the screen; the client forwards your keyboard and mouse and copies the rendered frames to its terminal. Detaching leaves the shells running, so you can reattach later and find them where you left them.

Run it from the repository:

```sh
cargo run --release
```

## Sessions

```sh
shunt                      # attach to the "default" session, starting a server if needed
shunt attach -t work       # attach to a named session
shunt attach --no-start    # fail instead of starting a server
shunt ls                   # list running sessions
shunt kill-server -t work  # stop a session and its shells
shunt server -t work       # run a session server in the foreground
```

`Ctrl-G` is a prefix key, the way tmux uses `Ctrl-B`. Press it, then a command:

| Prefix command | Action |
| --- | --- |
| `Ctrl-G` `d` | Detach, leaving the shells running |
| `Ctrl-G` `,` | Rename the current tab, same as `Option-,` |
| `Ctrl-G` `Ctrl-G` | Send a literal `Ctrl-G` to the focused shell |

An unrecognised prefix command is dropped rather than passed through. After detaching, the server keeps running and `shunt attach` puts you back. One client is attached at a time: a new attach displaces the previous one.

## Renaming a tab

`Option-,` or `Ctrl-G` `,` edits the name in place, inside the tab itself, and the tab grows as you type. The editor starts out holding the current name.

| Key | Action |
| --- | --- |
| `Enter` | Keep the new name |
| `Esc` | Abandon the edit |
| `Backspace` | Delete the last character |
| `Ctrl-U` | Clear the whole name |

While the editor is open every key belongs to it, so nothing reaches the focused shell and no other shortcut fires. Committing an empty name keeps the previous one.

Sockets live in a directory named for the wire contract, not for the crate version, so rebuilding Shunt does not orphan a running session. A new binary reattaches to an old server as long as the protocol has not changed. What it will *not* do is change how that server behaves: rendering and keybindings live in the server, so UI changes only appear after `shunt kill-server`. When the protocol itself changes the contract version moves, and the new binary starts its own server rather than talking to one it cannot understand.

Set your terminal font to a Nerd Font for general rail icons. Claude Code, Codex, OMP, Gemini CLI, OpenCode, Aider, Goose, Amp, Crush, Droid, Kiro, GitHub Copilot CLI, and Cursor Agent use embedded icons when the outer terminal supports Kitty graphics; Shunt falls back to glyphs otherwise and while running under tmux.

## Keyboard shortcuts

Shunt intercepts the shortcuts below. Other keyboard input goes to the focused shell. `Ctrl-G` is the prefix key, so reaching readline's own `Ctrl-G` means pressing it twice.

| Shortcut | Action |
| --- | --- |
| `Option-N` | Create a shell in the current tab |
| `Option-Shift-N` | Create a tab |
| `Option-,` | Rename the current tab |
| `Option-1` through `Option-9` | Select a tab by its bottom-bar position |
| `Option-[` / `Option-]` | Select the previous or next tab, with wrapping |
| `Option-{` / `Option-}` | Move the current tab left or right, with wrapping |
| `Option-J` / `Option-Down` | Select the next shell in the rail, with wrapping |
| `Option-K` / `Option-Up` | Select the previous shell in the rail, with wrapping |
| `Option-L` / `Option-Right` | Open and focus the drawer |
| `Option-H` / `Option-Left` | Focus the main pane |
| `Option-T` | Toggle the drawer |
| `Option` plus the letter shown beside a rail icon | Select that shell |

Hold `Option` to show tab numbers and rail letters. When the drawer is open, shell cycling skips the main pane.

## Mouse controls

- Click a tab or rail icon to select it.
- Click either `+` control to create a tab or shell.
- Click a pane to focus its shell.
- Drag tabs or rail icons to reorder them.
- Drag the drawer border to resize it.
- Double-click the rail to toggle the drawer.

OSC 9, OSC 99, OSC 777, and tmux-wrapped notifications mark tabs and shells for attention.
