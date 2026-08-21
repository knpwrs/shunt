# Shunt

Shunt is a terminal multiplexer built with Ratatui and tui-term. Each tab has its own shell rail and an optional drawer pane.

Run it from the repository:

```sh
cargo run --release
```

Set your terminal font to a Nerd Font for general rail icons. Claude Code, Codex, OMP, Gemini CLI, OpenCode, Aider, Goose, Amp, Crush, Droid, Kiro, GitHub Copilot CLI, and Cursor Agent use embedded icons when the outer terminal supports Kitty graphics; Shunt falls back to glyphs otherwise and while running under tmux.

## Keyboard shortcuts

Shunt intercepts the shortcuts below. Other keyboard input goes to the focused shell.

| Shortcut | Action |
| --- | --- |
| `Option-N` | Create a shell in the current tab |
| `Option-Shift-N` | Create a tab |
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
