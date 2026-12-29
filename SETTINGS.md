# Settings

wincom keeps its settings in `~/.config/wincom/` (`$XDG_CONFIG_HOME/wincom` if that is set).

| File | What it holds |
|---|---|
| `config.toml` | Your settings: every option below. Edit it by hand. |
| `themes/*.json` | Colors and fonts. `dark.json` and `light.json` are written on first run. |
| `state.json` | Open tabs, last folders, columns, sorting, splitter position, window size and multi-rename presets. wincom manages it and saves it while running and on exit, so don't edit it. If it can't be read, it is kept as `state.json.broken` and wincom starts with a fresh one. |

## Editing and applying

- **Settings -> Edit settings (config.toml)...** opens the file in your `editor`.
- **Settings -> Reload settings** applies the file without a restart. `tray` and `single_instance` still need a restart.
  If the file has a syntax error, reload shows the error and keeps the settings you already have.
- **Settings -> Open settings folder** shows the config folder in the active panel.
- These are also bindable actions: `settings`, `reload_settings` and `settings_folder`.

`config.toml` is written with all defaults on first run. Any option you leave out of the file gets its default value, so a
file holding only `editor = "subl"` is valid. Unknown keys are ignored. At startup, a file that can't be read or parsed is
reported and the defaults are used for that session. The broken file is never overwritten.

Versions up to 0.0.19 used `config.json`. If there is no `config.toml` yet, wincom converts the old file at startup, tells you,
and leaves `config.json` as a backup. After that it is no longer read.

## Options

### Appearance

| Key | Type | Default | Description |
|---|---|---|---|
| `theme` | string | `"dark"` | Theme name: the file `themes/<name>.json` in the config folder. `dark` and `light` are built in, and `auto` uses one of these two, like the desktop, and follows it when it changes; add your own file and put its name here. Also switchable from the Show menu. |
| `show_hidden` | bool | `false` | Show dotfiles. Also Ctrl+. and the Show menu. |
| `status_bar` | bool | `true` | The info line under the panels: name, type, permissions, owner:group, exact size and modification time of the file under the cursor. Also the Show menu. |
| `toolbar` | list of strings | see below | The icon bar under the menu, left to right. Each item is an action name (as in `keys`), `"drives"` for the drives menu or `"\|"` for a separator. The operations status at the right end is always there. `[]` hides the toolbar. Unknown names are reported at startup and left out. |
| `buttons` | list of tables | F3...F10 | The button bar at the bottom. Each button is a `[[buttons]]` section with `label = "F5 Copy"` and `action = "copy"`. `action` is an action name as in `keys`. With `buttons = []` the bar stays visible but empty. |

Default `toolbar`:

```toml
toolbar = ["drives", "hotlist", "refresh", "|", "pack", "extract_archive", "|", "search", "multi_rename", "terminal", "|", "operations"]
```

Default `buttons`: `F3 View` (`view`), `F4 Edit` (`edit`), `F5 Copy` (`copy`), `F6 Move` (`move`), `F7 NewDir` (`mkdir`),
`F8 Delete` (`delete`), `F10 Exit` (`quit`).

### Behavior

| Key | Type | Default | Description |
|---|---|---|---|
| `single_instance` | bool | `true` | A second `wincom ...` launch gives its folders to the running window as new tabs, brings that window to the front and exits. Needs a restart. |
| `tray` | bool | `true` | Show a tray icon. The window's close button then hides wincom to the tray; F10, File -> Exit or tray -> Quit really quit. Without a tray host on the desktop, the close button just exits. Needs a restart. |
| `quick_search_letters` | bool | `true` | Typing letters jumps to the first file or folder starting with them. When `false`, only Ctrl+S starts quick search. |
| `space_moves_down` | bool | `false` | After Space selects or unselects an item, the cursor moves to the next item. When `false`, the cursor stays where it is. Insert always moves down. |
| `clear_selection_after_copy` | bool | `false` | When a copy (F5) finishes without problems, the copied files and folders are unselected. When `false`, they stay selected. A copy that failed or skipped items keeps its selection, so you can try again. |
| `confirm_delete` | bool | `true` | Ask before moving to trash (F8) or deleting permanently (Shift+F8). |
| `confirm_quit` | bool | `true` | Ask before F10, File -> Exit or an Exit button quits. The tray menu and the window's close button do not ask. |
| `hotlist` | list of strings | `["~", "/", "/tmp", "~/Downloads"]` | Folders offered by the hotlist (Ctrl+D). `~` means your home folder. |

### External programs

| Key | Type | Default | Description |
|---|---|---|---|
| `internal_viewer` | bool | `true` | F3 opens the built-in text/hex viewer. Set `false` to make F3 run `viewer` instead. |
| `viewer` | string | `"xdg-open"` | The external viewer. Alt+F3 always uses it. F3 uses it only when `internal_viewer` is `false`. |
| `editor` | string | `"xdg-open"` | The editor for F4, for Shift+F4 (new file) and for Settings -> Edit settings. |
| `terminal_open` | list of strings | `[]` | The command (argv) that opens a terminal in a folder (F9, Ctrl+Shift+T, Tools -> Open terminal here). `{dir}` is replaced by the folder. `[]` autodetects a terminal. |
| `terminal_run` | list of strings | `[]` | The command (argv) that runs a command line in a terminal. "Open with" uses it for applications whose `.desktop` entry has `Terminal=true`. `{cmd}` is replaced by the command line and `{dir}` by the folder. `[]` autodetects. |

How `viewer` and `editor` are run:

- The string is split on spaces into a program and its arguments. Put a path or argument that contains spaces in quotes: `'...'`,
  or `\"...\"` inside a TOML string in double quotes. It is not run through a shell, so pipes and `~` don't work.
- `{file}` in an argument is replaced by the file's path. Without `{file}`, the path is added as the last argument.
- The program is looked up in the `PATH` that wincom was started with. A program in `~/.local/bin` may not be found when wincom is
  started from a desktop launcher, autostart or the tray, so give the full path if in doubt.
- For a file inside an archive, the program gets a read-only temporary copy of it.

```toml
editor = "/home/me/.local/bin/subnotepad"
viewer = "'/opt/My Viewer/viewer' --line-numbers {file}"
```

Terminal autodetection tries, in order: `kitty`, `alacritty`, `konsole`, `gnome-terminal`, `xfce4-terminal`, `foot`, `wezterm`,
`xterm`. Example for ghostty, where it isn't detected automatically:

```toml
terminal_open = ["ghostty", "--working-directory={dir}"]
terminal_run = ["ghostty", "-e", "sh", "-c", "{cmd}"]
```

### Keyboard

| Key | Type | Default | Description |
|---|---|---|---|
| `keys` | table | see [SHORTCUTS.md](SHORTCUTS.md) | Key combo -> action name, in the `[keys]` section, for example `"Ctrl+F5" = "sort_date"`. Your entries are merged over the defaults, so list only the keys you change. An empty string unbinds a default key: `"Alt+F4" = ""`. |

All default keys and every action name are listed in [SHORTCUTS.md](SHORTCUTS.md).

## Themes

A theme file in `themes/` sets:

- `dark`: whether this is a dark theme.
- `font.ui` and `font.mono`: font family names, resolved through fontconfig.
- `font.size`: the font size.
- `row_height`: the panel row height. `0` means automatic.
- `colors`: colors as `#rrggbb`. These include window and list backgrounds, text, cursor, marked files, headers, path bar,
  buttons, errors, alternate rows, borders and the folder icon.

Copy `themes/dark.json` to `themes/mine.json`, change it and set `theme = "mine"`.

## Full default config.toml

`[keys]` and `[[buttons]]` start a new section, so the options above them must stay above them.

```toml
theme = "dark"
show_hidden = false
status_bar = true
single_instance = true
tray = true
quick_search_letters = true
space_moves_down = false
clear_selection_after_copy = false
internal_viewer = true
viewer = "xdg-open"
editor = "xdg-open"
terminal_open = []
terminal_run = []
confirm_delete = true
confirm_quit = true
hotlist = ["~", "/", "/tmp", "~/Downloads"]
toolbar = ["drives", "hotlist", "refresh", "|", "pack", "extract_archive", "|", "search", "multi_rename", "terminal", "|", "operations"]

[keys]
# see SHORTCUTS.md

[[buttons]]
label = "F3 View"
action = "view"

[[buttons]]
label = "F4 Edit"
action = "edit"

[[buttons]]
label = "F5 Copy"
action = "copy"

[[buttons]]
label = "F6 Move"
action = "move"

[[buttons]]
label = "F7 NewDir"
action = "mkdir"

[[buttons]]
label = "F8 Delete"
action = "delete"

[[buttons]]
label = "F10 Exit"
action = "quit"
```
