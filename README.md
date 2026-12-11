Welcome to wincom, your wingman, commander on your commands

# wincom

Fast, simple two-panel file manager in Rust (egui). Inspired by Total Commander / Double Commander.

![Screenshot](wincom.jpg)

Linux only for now; no network, no plugins, English only.
See [how it compares to Double Commander and Total Commander](COMPARISON.md).

    cargo run --release -p wincom

Layout: `crates/core` (listing, sorting, file operations, watcher, config - no UI) and `crates/app` (egui UI).
Run `make help` for build targets: `build`, `run`, `test`, `test-fat` (FAT/exFAT tests on loop-mounted images, needs sudo), `check`, `lint`, `fmt`, `clean`, `install`/`uninstall`, `reset-config`.

## Config (`~/.config/wincom/`)
**Settings -> Edit settings (config.json)...** opens the file in your `editor`; after saving, **Settings -> Reload settings** applies it
without a restart (`tray` and `single_instance` still need one). **Settings -> Open settings folder** shows `~/.config/wincom` in
the active panel. These are also bindable as `settings`, `reload_settings` and `settings_folder`.
- `config.json` - written with defaults on first run; your keys are merged over the defaults. Options:
  - `theme` - theme name (`dark` / `light` or your own file in `themes/`)
  - `show_hidden` - show dotfiles (also Ctrl+. and the Show menu)
  - `status_bar` - info line under the panels with the current file's type, permissions, owner and date (also Show menu); set `false` to hide it
  - `single_instance` - a second launch opens tabs in the running window (default true)
  - `tray` - tray icon; close button minimizes to tray (default true)
  - `quick_search_letters` - typing letters jumps to matching files (default true)
  - `internal_viewer`, `viewer`, `editor` - F3 uses the built-in viewer unless disabled; F4 runs `editor` (`{file}` = path, else appended)
  - `terminal_open` - argv that opens a terminal in a folder, `{dir}` = the folder; `terminal_run` - argv that runs a command in a terminal,
    `{cmd}` = the command. Empty = autodetect (kitty, alacritty, konsole, ...). Example for ghostty:
    `"terminal_open": ["ghostty", "--working-directory={dir}"]`, `"terminal_run": ["ghostty", "-e", "sh", "-c", "{cmd}"]`
  - `confirm_delete` - ask before moving to trash or deleting (default true)
  - `hotlist` - directories for Ctrl+D
  - `keys` - `"Ctrl+F5": "sort_date"`; empty string unbinds a default (e.g. `"Alt+F4": ""`)
  - `buttons` - bottom button bar
- `themes/dark.json`, `themes/light.json` - colors (`#rrggbb`) and fonts (family name resolved via fontconfig).
  Add your own file and set `"theme"` in config.json.
- `state.json` - last directories/tabs, per-panel columns and sorting, the splitter position (managed automatically, saved on exit).

## Default keys (Total Commander / Double Commander)
F2/Shift+F6 rename, F3 view, F4 edit, F5 copy, F6 move, F7 mkdir, F8/Del trash, Shift+F8/Shift+Del delete permanently,
Tab switch panel, Insert/Space select, Shift+Up/Down select while moving, Ctrl+A select all, Ctrl+Shift+A unselect,
Backspace / Ctrl+PgUp parent, Ctrl+\ root, Ctrl+T/W/Tab/Shift+Tab tabs, Ctrl+F3..F6 sort (name/ext/date/size),
Ctrl+S quick search, Ctrl+L edit path (also F2 on `..`), Ctrl+D hotlist, Ctrl+R refresh, Ctrl+. hidden files, Ctrl+U swap panels,
Alt+Left target=source, Ctrl+Shift+T terminal,
Ctrl+Shift+Q operations queue, Ctrl+Shift+F5 symbolic link, Ctrl+Shift+H checksums, Alt+Enter properties, Alt+F7 find, Ctrl+M multi-rename, Alt+Shift+Enter calculate folder sizes, `+` `-` `*` select by mask / invert,
F10 quit. Alt+F4 is the window manager's close request, so it minimizes to the tray when the tray is on.
Typing letters runs quick search (see below).

## Command-line options and single instance
    wincom [OPTIONS] [PATH]...        -l/--left DIR   -r/--right DIR   --hidden   -V/--version   -h/--help
Every PATH opens as a new tab in the active panel (a file path opens its folder with the cursor on the file; an already open folder just gets focus).
`-l` / `-r` target a specific panel. With `"single_instance": true` (default) a second `wincom ...` hands its folders to the running window
(brought to the front, also from the tray) and exits; a stale socket from a crashed instance is detected and replaced.

`--hidden` starts minimized to the tray (needs `"tray": true`; without a tray the window is shown normally).

## Install and start at login
- `make install` installs the binary, a desktop entry (so wincom appears in the application menu and can open folders) and the icon
  into `~/.local` (`make install PREFIX=/usr/local` for system-wide, `DESTDIR=` for packaging); `make uninstall` removes them and the autostart entry.
  `make validate` checks the desktop file. Make sure `~/.local/bin` is in your `PATH`.
- **Start at login**: Show -> *Start at login (in tray)* (checkbox; also bindable as the `toggle_autostart` action) writes / removes
  `~/.config/autostart/wincom.desktop`, which runs `wincom --hidden`. At login wincom then sits in the tray; click the tray icon to open it.
  The entry points to the binary you ran when you ticked it, so tick it again after moving the binary.

## Status bar
The line under the panels describes the file under the cursor: name, **type** (from the file's magic bytes and extension - e.g.
`ELF executable`, `PNG image`, `Rust source (UTF-8 text)`, `Script (python3)`, `Symbolic link to ...`), **permissions** (`-rw-r--r-- (0644)`),
owner:group, exact size and modification time. Turn it off with `"status_bar": false` or Show -> Status bar.

## Panels and columns
- **Splitter**: drag the gap between the panels (double-click = 50/50). Remembered.
- **Columns** (per panel): drag the borders in the header to resize; right-click the header to show/hide Ext, Size, Date, Attr and to show
  **exact sizes** (`1 234 567`). Name fills the free space until you resize it; the last visible column stretches.
  **Back to default sizes**: double-click a border (that column) or right-click the header -> *Reset column widths* (all columns of that panel).
  Columns, sort order and direction are remembered per panel in `state.json` (like tabs and the splitter, saved when you exit normally).
- **Terminal**: **Tools -> Open terminal here** (and Ctrl+Shift+T) opens a terminal in the current folder, using `terminal_open`.

## Mouse and hidden gestures
- **Right-click a file**: Open, Open with, View, Edit, Copy/Move/Rename/Delete, New folder, Copy path, Checksums, Properties.
- **Right-click a column header**: choose columns, exact sizes, reset widths. **Double-click a header border**: reset that column.
- **Drag the gap between the panels**: resize them; **double-click it**: back to 50/50.
- **Click a header title**: sort (click again to reverse). **Click the drive bar** (Home, mounted drives): open it in that panel.
- **`/` `~` `<` / `>` buttons** (right end of the free-space line, as in Double Commander): go to the root folder, the home
  folder, or show the other panel's folder in this panel.
- **Click the path bar** or press F2 on `..` / Ctrl+L: edit the path. **Click a tab**: switch; `Ctrl+T` / `Ctrl+W` open / close tabs.
- **Progress strip** (while copying): Pause / Cancel, or *Queue...* for the full operations list.
- **Tray icon**: click = show / hide the window, right-click = menu (Show wincom, Quit).

## Viewer (F3)
Opens in its own window; reads the file on demand, so any size opens instantly. Text only: no image/audio/video preview.
- **Keys**: `1` text, `3` hex, `4` word wrap, arrows / PgUp / PgDn / Space / Backspace / Home / End / mouse wheel to scroll,
  Left/Right for horizontal scroll (no-wrap), `Esc` / `Q` / `F3` / `F10` close (Esc first closes the find / go-to bar).
- **Find** (`Ctrl+F` or `F7`): `Enter` = next, `Shift+Enter` = previous, wraps around, "Match case" (otherwise ASCII case is ignored); the match is highlighted.
  In hex mode type hex bytes (`65 6e 74`) or text.
- **Go to** (`Ctrl+G`): a line number, a byte offset (decimal or `0x1F40`) or a percentage.
- **Encoding** (menu, or `E` = next): auto-detected (UTF-8, UTF-16 with BOM, else Latin-1) and switchable to UTF-8, UTF-16 LE/BE, ISO-8859-1/2/15,
  Windows-1250/1251/1252, KOI8-R. The current one is shown in the status bar. Files with NUL bytes open in hex.
- **Follow** (`F`, View menu): like `tail -f` - stays at the end while the file grows; scrolling up stops it. Handles truncated / rotated files.
Set `"internal_viewer": false` in config.json to use the external `viewer` command instead.

## More features
- **Select by mask** (`+` / `-`, or Mark menu): `*.jpg;*.png`, `?`, `| exclusions`. `*` inverts.
- **Folder sizes**: Space/Insert on a folder selects it and calculates its size in the background; `Alt+Shift+Enter` calculates all folders.
- **Copy/move conflicts**: an existing folder is asked about first - merge into it, skip, or rename - with "Apply to all folders";
  then each existing file - overwrite, skip, overwrite if newer, rename - with "Apply to all files". "Rename to" takes a plain
  file name (no `/`, not empty, `.` or `..`, at most 255 bytes). Nothing is ever replaced without your answer, even if a file
  appears while an operation runs.
- **Properties** (`Alt+Enter`): info and permissions (chmod) for one or many items, tri-state checkboxes for mixed selections, octal entry, optional recursion.
- **Find files** (`Alt+F7`): name mask, text inside (binary files skipped), size range, subfolders, hidden. Double-click / Enter goes to the file, F3 views it.
- **Multi-rename** (`Ctrl+M`): `[N] [N2-5] [N3,2] [E] [C] [Y][M][D][h][m][s]`, find & replace, case, counter; live preview, collision checks, safe swaps.

- **Checksums** (`Ctrl+Shift+H`, Commands menu, right-click menu): MD5 / SHA-1 / SHA-256 / SHA-512 of the selected files (folders recursively), computed in the
  background, with "Save as `<name>.sha256`" in `sha256sum` format. With the cursor on a `.md5/.sha1/.sha256/.sha512` file the same key **verifies** it (OK / FAILED / MISSING).
- **Links** (`Ctrl+Shift+F5` symbolic, Commands menu for hard links): creates a link to the file under the cursor; the target path is pre-filled with the other panel's folder.

## Copy / move queue
- **F5 / F6** then **Start** (Enter) runs the operation right away; **Add to queue** (button or **F2** in the dialog, also for delete) puts it in the queue.
  Queued operations run one after another, in order; operations started with Start run in parallel.
- Operations never block the window: a progress strip under the panels shows the current one (progress, speed, time left, Pause / Cancel).
  `Ctrl+Shift+Q` or **Queue...** opens the **Operations** window: pause/resume, cancel, **Start now**, move up/down, and **Hold queue**
  (queued operations wait while it is on). A conflict (file exists) is asked when the operation reaches it.
- Before copying, wincom checks that the destination has enough free space (a move on the same filesystem needs none).
  Copies keep modification times of files and folders. Quitting while operations run asks once; quitting again
  cancels them, waits until they have stopped (finished files are kept, the half-written one is removed) and then exits.
  Without a tray the window's close button follows the same rules.

## System tray and quick search
- **Tray** (`"tray": true`): a tray icon (StatusNotifierItem - KDE, Cinnamon, XFCE, GNOME with AppIndicator). The window's close
  button hides the window to the tray; click the icon to show/hide it, or use its menu. **F10 / File → Exit / tray → Quit** really quit.
  If the desktop has no tray host, the close button simply exits.
- **Quick search** (`"quick_search_letters": true`): just type letters to jump to the first file/folder starting with them (case-insensitive).
  Keep typing to refine, ↑/↓ for the next/previous match, Enter opens, Esc cancels; the bar turns red when nothing matches.
  With the option off, only `Ctrl+S` starts quick search.

## Background loading, live updates, context menu
- Folders are read and sorted on a worker thread: small ones appear instantly, huge ones show `..` and "Loading..." and fill in when ready (the UI never freezes).
- The active folder of each panel is watched with inotify, so files created/deleted/renamed elsewhere show up immediately (no polling; idle CPU stays near zero).
- Right-click a file for a menu: Open, **Open with** (applications registered for the file's MIME type from `.desktop` files, default first),
  View, Edit, Copy/Move/Rename/Delete, New folder, Copy path, Checksums, Properties. The clicked row gets the cursor; an existing selection is kept.
