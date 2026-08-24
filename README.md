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
| `Ctrl-G` `.` | Name the focused pane, same as `Option-.` |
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

## Going to a pane

`Option-P` opens a fuzzy picker over every pane in the session, in every tab, floating above whatever is on screen. It searches the path `tab title/pane label`, so one query can name the tab, the pane, or both at once: `serv/cl` finds the Claude pane in the tab called server. Matching is skim's, so the query is a subsequence and a capital letter is taken as meaning it. Results stay grouped under their tabs, and the tab whose best match is closest leads the list.

| Key | Action |
| --- | --- |
| `Enter` | Go to the selected pane, or to the selected tab |
| `Esc` | Close the picker |
| `Up` / `Down`, `Ctrl-P` / `Ctrl-N`, `Tab` / `Shift-Tab` | Move the selection through headers and panes alike, with wrapping |
| `Backspace` | Delete the last character |
| `Ctrl-U` | Clear the query |
| `Option-P` | Close the picker |

The tab headers are choosable too, so a query that names a tab can take you to the tab itself without naming a pane in it; going to a tab leaves whatever it is showing exactly where it is. The selection starts on the first pane rather than the header above it, so a query that finds one pane still needs only `Enter`. Clicking a row goes there; clicking outside the frame closes the picker. While it is open every key belongs to it, so nothing reaches the focused shell, and a prefix command it does not answer is dropped rather than typed into the query.

Each pane says where it is showing. A pane already in the main pane is simply focused, and one already in the open drawer is focused there. **A pane that is hidden opens in the drawer rather than displacing the main pane**, so going to look at a background shell never costs you the one you were working in. The tab always changes to the one that owns the pane.

Panes are named by what is running in them rather than by the shell they started as, which is what the rail icons already track, or by a name you gave them. A dot marks the pane the keyboard is on now, and the header of the tab it is in is drawn brighter than the rest.

## Naming a pane

`Option-.` or `Ctrl-G` `.` names the pane the keyboard is on. A rail item is five columns by three rows and an agent icon fills one completely, so unlike a tab, a pane cannot be edited in place; the editor floats in the same frame the picker uses. The name is what the picker searches and shows.

| Key | Action |
| --- | --- |
| `Enter` | Keep the name |
| `Esc` | Abandon the edit |
| `Backspace` | Delete the last character |
| `Ctrl-U` | Clear the name |

A named pane shows its name at the top left of the pane, but only while that pane holds the keyboard; an unnamed one shows nothing there, and neither does a named pane you are not in. The label sits on the pane's first row rather than reserving one, so moving the focus never resizes a shell or reflows what it is drawing.

A pane you have not named is called after whatever is running in it, and follows that as it changes. Give it a name and the name sticks, however the program changes underneath; the rail icon still tracks the program either way. An empty editor shows the name the pane would fall back to, so committing nothing puts a named pane back to following its program again.

## Configuration

Shunt reads `$XDG_CONFIG_HOME/shunt/config.toml`, falling back to `~/.config/shunt/config.toml`. On first run it writes that file out with the defaults below, commented, so the format is discoverable without reading this. Afterwards it is yours: Shunt never rewrites it. `--config PATH` points somewhere else, and a path named that way is never created, since a missing one is more likely a typo.

```toml
# The modifier held with 1-9 to pick a shell from the rail, or with shift and 1-9 to pick
# a tab. A binding below on one of those keys takes that number away from the rail.
select-modifier = "opt"

# The number of lines each pane remembers above its top row, for the wheel to scroll back
# through. Zero keeps no history at all. A remembered line costs a cell for every column
# of the pane, so a full 10000 lines of a 200-column pane is about 64MB, held by the
# server until the pane closes.
scrollback = 10000

[prefix]
key = "ctrl-g"

[keys]
new-shell      = "opt-n"
new-tab        = "opt-shift-n"
tab-previous   = "opt-["
tab-next       = "opt-]"
move-tab-left  = ["opt-shift-[", "opt-{"]
move-tab-right = ["opt-shift-]", "opt-}"]
rail-next      = ["opt-j", "opt-down"]
rail-previous  = ["opt-k", "opt-up"]
focus-drawer   = ["opt-l", "opt-f", "opt-right"]
focus-main     = ["opt-h", "opt-b", "opt-left"]
toggle-drawer  = "opt-t"
rename-tab     = ["opt-,", "prefix-,"]
rename-pane    = ["opt-.", "prefix-."]
pane-picker    = "opt-p"
detach         = "prefix-d"

[colors]
canvas           = "#1e1e2e"
chrome           = "#181825"
rail             = "#313244"
active           = "#cba6f7"
attention        = "#fab387"
rail-role-border = "#b4befe"
drag             = "#94e2d5"
drag-surface     = "#45475a"
text             = "#cdd6f4"
muted            = "#9399b2"
```

A key is modifiers and a key name joined by `-` or `+`: `opt-n`, `ctrl-g`, `alt+,`, `opt-shift-[`, `opt-left`, `opt-f4`. `opt` also answers to `option`, `alt`, and `meta`. Writing the capital letter means the same as naming shift, so `opt-N` and `opt-shift-n` are one binding. Prefixing a key with `prefix-` puts it behind the prefix key.

Give a command a list to bind it several ways, or an empty list to unbind it:

```toml
[keys]
rename-tab    = ["opt-r", "prefix-;"]
toggle-drawer = []
```

Two commands on one key is an error rather than a race between them, and a misspelled command name or colour is reported rather than ignored.

**A binding you write beats a default that lands on it.** The written file pins every binding, so when a later Shunt release puts a new command on a key your file already spent, your file wins and the new default is simply left unbound. Two commands *you* wrote on one key is still an error rather than a race between them.

**The rail and the tabs own the digits.** `select-modifier` with `1` through `9` picks a shell from the rail, and with shift picks a tab. Bindings are resolved first, so binding a command to `opt-3` takes that number away from the rail; no default does.

Because the written file pins every default, a later Shunt release that changes one will not change it for you. Delete a line to follow the default again, or delete the file to start over.

Configuration is read by the server when it starts, so `shunt kill-server` is needed for a change to take effect.

Sockets live in a directory named for the wire contract, not for the crate version, so rebuilding Shunt does not orphan a running session. A new binary reattaches to an old server as long as the protocol has not changed. What it will *not* do is change how that server behaves: rendering and keybindings live in the server, so UI changes only appear after `shunt kill-server`. When the protocol itself changes the contract version moves, and the new binary starts its own server rather than talking to one it cannot understand.

Set your terminal font to a Nerd Font for general rail icons. Claude Code, Codex, OMP, Gemini CLI, OpenCode, Aider, Goose, Amp, Crush, Droid, Kiro, GitHub Copilot CLI, and Cursor Agent use embedded icons when the outer terminal supports Kitty graphics; Shunt falls back to glyphs otherwise and while running under tmux.

## Where a new shell starts

A new shell, and a new tab, starts in the directory the focused pane is in rather than the one the server was started in. Shunt asks the operating system where the pane's process is actually sitting, so this needs nothing from your shell.

A shell that sends OSC 7 — fish and the system zsh on macOS do already, bash with `vte.sh` or a `PROMPT_COMMAND` — is believed ahead of the operating system, because it reports the path you typed while the operating system only ever reports the path it resolves to. A report from the far side of an ssh session names a directory that is not on this machine, and is ignored.

The first shell of a session has no pane to have come from, and starts where `shunt` was run.

## Scrollback

Scroll the wheel over a pane to go back through what has left the top of it. The pane it is over is the pane that moves, focused or not, so reading back through a shell in the drawer does not take the keyboard away from the one you are typing in. A marker at the top right of the pane says how many lines back you are looking, since a pane that has stopped following its shell otherwise looks like one with nothing to say. Typing puts it back on the live rows.

A full-screen program — an editor, a pager, `htop` — is given the whole pane and nothing scrolls off it, so there is no history behind it and the wheel is left alone there.

Panes remember 10000 lines by default; `scrollback` in the configuration changes that, and `0` turns it off. A remembered line costs a cell for every column of the pane, so a full 10000 lines of a 200-column pane is about 64MB, held by the server until the pane closes.

## Keyboard shortcuts

Shunt intercepts the shortcuts below. Other keyboard input goes to the focused shell. `Ctrl-G` is the prefix key, so reaching readline's own `Ctrl-G` means pressing it twice.

| Shortcut | Action |
| --- | --- |
| `Option-N` | Create a shell in the current tab |
| `Option-Shift-N` | Create a tab |
| `Option-,` | Rename the current tab |
| `Option-.` | Name the focused pane |
| `Option-1` through `Option-9` | Select a shell by its rail position |
| `Option-Shift-1` through `Option-Shift-9` | Select a tab by its bottom-bar position |
| `Option-[` / `Option-]` | Select the previous or next tab, with wrapping |
| `Option-{` / `Option-}` | Move the current tab left or right, with wrapping |
| `Option-J` / `Option-Down` | Select the next shell in the rail, with wrapping |
| `Option-K` / `Option-Up` | Select the previous shell in the rail, with wrapping |
| `Option-L` / `Option-Right` | Open and focus the drawer |
| `Option-H` / `Option-Left` | Focus the main pane |
| `Option-T` | Toggle the drawer |
| `Option-P` | Open the pane picker |

Hold `Option` to show the rail numbers and the key each tab answers to. When the drawer is open, shell cycling skips the main pane.

## Mouse controls

- Click a tab or rail icon to select it.
- Click either `+` control to create a tab or shell.
- Click a pane to focus its shell.
- Scroll over a pane to go back through its history.
- Drag tabs or rail icons to reorder them.
- Drag the drawer border to resize it.
- Double-click the rail to toggle the drawer.

OSC 9, OSC 99, OSC 777, and tmux-wrapped notifications mark tabs and shells for attention.
