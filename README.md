# wincom

[![CI](https://github.com/johnykvsky/wincom/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/johnykvsky/wincom/actions/workflows/ci.yml)
![Version](https://img.shields.io/badge/dynamic/toml?url=https%3A%2F%2Fraw.githubusercontent.com%2Fjohnykvsky%2Fwincom%2Fmain%2Fcrates%2Fapp%2FCargo.toml&query=%24.package.version&prefix=v&label=version&color=brightgreen)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
![Platform](https://img.shields.io/badge/platform-Linux%20%7C%20macOS-lightgrey)
![Language](https://img.shields.io/badge/language-Rust-orange)
![GUI](https://img.shields.io/badge/GUI-egui%20%2F%20eframe-blue)

Welcome to wincom, your wingman, commander on your commands

Fast, simple two-panel file manager in Rust (egui). Inspired by Total Commander / Double Commander.

![Screenshot](wincom.jpg)

Linux and macOS; no network, no plugins, English only.
See [how it compares to Double Commander and Total Commander](COMPARISON.md).

    cargo run --release -p wincom

Layout: `crates/core` (listing, sorting, file operations, watcher, config - no UI) and `crates/app` (egui UI).
Run `make help` for build targets: `build`, `run`, `test`, `test-fat` (FAT/exFAT tests on loop-mounted images, needs sudo), `check`, `lint`, `fmt`, `clean`, `install`/`uninstall`, `reset-config`.

## Config (`~/.config/wincom/`, macOS: `~/Library/Application Support/wincom/`)
Settings live in `~/.config/wincom/config.json` on Linux (on macOS: `~/Library/Application Support/wincom/config.json`). **Settings -> Edit settings (config.json)...** opens it in your `editor`, and
**Settings -> Reload settings** applies it without a restart. Every option (theme, editor/viewer, terminal, toolbar, keys, ...)
is listed and explained in [SETTINGS.md](SETTINGS.md).

## Keyboard shortcuts
All default keys (Total Commander / Double Commander style) are listed in [SHORTCUTS.md](SHORTCUTS.md).
On macOS every `Ctrl+` shortcut in the docs is `Cmd` (`⌘`), and `Cmd+Q` quits as well as F10.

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
- **macOS**: `make mac-app` builds `dist/wincom.app` (with icon and an ad-hoc signature), `make mac-install` copies it to
  `/Applications` and `make uninstall-mac` removes it and the login entry. On macOS *Start at login* writes
  `~/Library/LaunchAgents/com.wincom.plist` instead of the XDG `.desktop` entry, the tray icon is in the menu bar, and
  "Open with" lists the `.app` bundles in `~/Applications`, `/Applications` and `/System/Applications`.
  While the window is hidden in the menu bar wincom has no Dock icon; *Show wincom* in the menu-bar menu brings both back.
  Trash (F8) moves items to the Finder Trash without asking for permission to control Finder, so Finder's *Put Back* is
  not offered for them (drag them out of the Trash instead). There is no native app menu: Cmd+Q is wincom's own quit
  (it waits for running copies), so the system's *Hide* / *Minimize* menu shortcuts are not available.

## Status bar
The line under the panels describes the file under the cursor: name, **type** (from the file's magic bytes and extension - e.g.
`ELF executable`, `PNG image`, `Rust source (UTF-8 text)`, `Script (python3)`, `Symbolic link to ...`), **permissions** (`-rw-r--r-- (0644)`),
owner:group, exact size and modification time. Turn it off with `"status_bar": false` or Show -> Status bar.

## Panels and columns
- **Splitter**: drag the gap between the panels (double-click = 50/50). Remembered.
- **Columns** (per panel): drag the borders in the header to resize; right-click the header to show/hide Ext, Size, Date, Attr and to show
  **exact sizes** (`1 234 567`). Name fills the free space until you resize it; the last visible column stretches.
  **Back to default sizes**: double-click a border (that column) or right-click the header -> *Reset column widths* (all columns of that panel).
  Columns, sort order and direction are remembered per panel in `state.json` (like tabs and the splitter, saved a few seconds after a change and on exit).
- **Terminal**: **Tools -> Open terminal here** (and Ctrl+Shift+T) opens a terminal in the current folder, using `terminal_open`.

## Mouse and hidden gestures
- **Right-click a file**: Open, Open with, View, Edit, Copy/Cut/Paste/Move/Rename/Delete, New folder, Copy path, Checksums, Properties.
- **Drag files** to the other panel, onto a folder (or `..`), to the desktop or another application, or from them into a
  panel: see [Drag and drop](#drag-and-drop).
- **Right-click a column header**: choose columns, exact sizes, reset widths. **Double-click a header border**: reset that column.
- **Drag the gap between the panels**: resize them; **double-click it**: back to 50/50.
- **Click a header title**: sort (click again to reverse). **Toolbar** (under the menu): icon buttons
  for the active panel - hover one for its name and shortcut. The first one is the **drives menu** (Home, `/`, mounted
  drives with free space). The operations button shows how many operations are running or waiting.
- **`/` `~` `<` / `>` buttons** (right end of the free-space line, as in Double Commander): go to the root folder, the home
  folder, or show the other panel's folder in this panel.
- **Click the path bar** or press F2 on `..` / Ctrl+L: edit the path. **Click a tab**: switch; `Ctrl+T` / `Ctrl+W` open / close tabs.
- **Progress strip** (while copying): Pause / Cancel, or *Queue...* for the full operations list.
- **Tray icon**: click = show / hide the window, right-click = menu (Show wincom, Quit).

## Drag and drop
Dragging a selected entry takes the whole selection, dragging any other entry takes only that one. `Esc` cancels.
- **Into a panel** (from the other panel, the desktop or another application): the files go to the panel's folder, or to
  the folder under the pointer; the target is outlined. A small menu asks **Copy here / Move here**; hold `Ctrl` (copy) or
  `Shift` (move) while dropping to skip it. It then runs as a normal operation, with the usual questions about existing files.
- **Out of wincom**: the receiving application decides what to do with the files. wincom offers a copy, or a move while
  `Shift` is held. On macOS, Finder chooses as usual (move on the same disk, copy to another; `Option` / `Cmd` change it).
- Entries inside an archive cannot be dragged (extract them with F5), and nothing can be dropped into one.
- **Wayland**: only dragging between the panels works. For other applications, X11 (also a Cinnamon, XFCE or KDE X11
  session) or macOS is needed.

## Viewer (F3)
Opens in its own window; reads the file on demand, so any size opens instantly. Text only: no image/audio/video preview.
- **Keys**: see [SHORTCUTS.md](SHORTCUTS.md#viewer-f3).
- **Find** (`Ctrl+F`, `F3` or `F7`): `Enter` or `F3` = next, `Shift+Enter` or `Shift+F3` = previous, wraps around, "Match case" (otherwise ASCII case is ignored); the match is highlighted.
  In hex mode type hex bytes (`65 6e 74`) or text.
- **Select & copy**: drag with the mouse to select (Shift+click extends, dragging past the top/bottom edge scrolls), `Ctrl+A` selects all;
  `Ctrl+C` or right-click → "Copy to clipboard" copies it (at most 64 MiB). In hex mode a selection made in the hex column copies
  as hex bytes (`41 0A FF`), one made in the ASCII column as the characters shown.
- **Go to** (`Ctrl+G`): a line number, a byte offset (decimal or `0x1F40`) or a percentage.
- **Encoding** (menu, or `E` = next): auto-detected (UTF-8, UTF-16 with BOM, else Latin-1) and switchable to UTF-8, UTF-16 LE/BE, ISO-8859-1/2/15,
  Windows-1250/1251/1252, KOI8-R. The current one is shown in the status bar. Files with NUL bytes open in hex.
- **Follow** (`F`, View menu): like `tail -f` - stays at the end while the file grows; scrolling up stops it. Handles truncated / rotated files.
Set `"internal_viewer": false` in config.json to use the external `viewer` command instead.

## Archives
ZIP, 7z, tar (plain, `.gz`, `.bz2`, `.xz`, `.zst`) and RAR open like folders: **Enter** on `backup.zip` / `logs.tar.xz` / `x.7z`
goes inside, `..` at the top comes back out with the cursor on the archive. Files that are ZIP inside but are documents
(`.docx`, `.odt`, `.epub`, `.jar`, ...) still open in their application with Enter; **Ctrl+PgDn** (Commands -> Open as
archive) opens any of them as an archive. The format is recognised by the file's content, not its name.
- The path bar shows `/data/backup.zip/docs`; typing such a path, or passing it on the command line, opens it, and tabs
  inside archives are restored at the next start.
- **F5 inside an archive extracts** the selection (or the entry under the cursor) into the other panel's folder;
  typing a folder that does not exist yet creates it. It is a normal operation: progress, pause, cancel, "Add to
  queue (F2)", and the same questions as copy when files or folders already exist.
- Extraction is careful with untrusted archives: nothing is written outside the target folder (`../` paths are left
  out, symlinks pointing outside it are not created and are reported), an entry larger than it claims is stopped,
  a damaged entry leaves no half-written file, and setuid/setgid bits are dropped.
- **F3 / F4 / Enter on a file inside an archive** extract it to a private temporary folder (`$XDG_RUNTIME_DIR`, or
  the cache folder for big files) and view / edit / open that copy. The copy is read-only - changes are not saved
  back into the archive - and is removed when wincom exits.
- Archives are read-only: commands that would change them (F6, F7, F8, rename, ...) say so. An archive inside an
  archive cannot be opened as a folder yet (extract it with F5).
- **Extract archive** (toolbar, Commands menu, or bind `extract_archive`): with the cursor on an archive file, extracts
  all of it into a folder named after it (`backup.tar.gz` -> `backup/`) in the other panel; the path can be changed.
  Inside an archive it works like F5. A password-protected archive asks for the password (again, when it was wrong).
- **Creating archives:** select files and folders, then **Alt+F5** (Commands -> Create archive...). Formats:
  **ZIP** (opens everywhere), **7z** (smallest) and **tar.gz** (keeps Linux permissions and owners); compression
  level 1-9; ZIP and 7z can be protected with a password (AES-256; 7z can hide the file names too). It runs as a
  normal operation (progress, cancel, "Add to queue (F2)"); the archive appears only when it is complete, and an
  existing name gets the usual question. Folders are packed with everything in them, symlinks as links, empty
  folders kept. (Cinnamon / GNOME take Alt+F5 for "unmaximize" by default: free it in the
  desktop's keyboard settings, or bind `pack` to another key in config.json.)
- **RAR** is read through 7-Zip: it needs the `7zz` or `7z` command with RAR support installed (for example the
  `7zip` package; the old `p7zip` needs its RAR plugin). Without it, opening a RAR says so - everything else works
  as before. Extracting from a RAR first unpacks the chosen entries into a private temporary folder, so it briefly
  needs their size twice.
- **Password-protected archives** (ZIP: ZipCrypto and AES; 7z: AES, also with an encrypted file list; RAR): wincom asks
  for the password when it is needed and keeps it in memory for that archive until it exits - it is never saved.
  A wrong password is reported (and asked again next time); it never leaves a garbage file.
- A big archive (especially a compressed tar, which has to be decompressed to be listed) loads in the background.
- Normal folders are not slowed down: nothing is read from an archive until you open it.

## More features
- **Select by mask** (`+` / `-`, or Mark menu): `*.jpg;*.png`, `?`, `| exclusions`. `*` inverts.
- **Copy, cut and paste** (`Ctrl+C` / `Ctrl+X` / `Ctrl+V`): copy or cut the selected files and folders (or the one under the cursor), go to another folder in any
  panel or tab, and paste them there. Cut files stay where they are until pasted, then they are moved. Works within wincom; other applications get the paths as text.
- **Folder sizes**: Space/Insert on a folder selects it and calculates its size in the background; `Alt+Shift+Enter` calculates all folders.
- **Copy/move conflicts**: an existing folder is asked about first - merge into it, skip, or rename - with "Apply to all folders";
  then each existing file - overwrite, skip, overwrite if newer, rename - with "Apply to all files". "Rename to" takes a plain
  file name (no `/`, not empty, `.` or `..`, at most 255 bytes). Nothing is ever replaced without your answer, even if a file
  appears while an operation runs.
- **Properties** (`Alt+Enter`): info and permissions (chmod) for one or many items, tri-state checkboxes for mixed selections, octal entry, optional recursion.
- **Find files** (`Alt+F7`): name mask, text inside (binary files skipped), size range, subfolders, hidden. Enter starts the search, then goes to the selected file (as does a double-click), F3 views it.
- **Multi-rename** (`Ctrl+M`): `[N] [N2-5] [N3,2] [E] [C] [Y][M][D][h][m][s]`, find & replace, case, counter; live preview, collision checks, safe swaps.

- **Checksums** (`Ctrl+Shift+H`, Commands menu, right-click menu): MD5 / SHA-1 / SHA-256 / SHA-512 of the selected files (folders recursively), computed in the
  background, with "Save as `<name>.sha256`" in `sha256sum` format. With the cursor on a `.md5/.sha1/.sha256/.sha512` file the same key **verifies** it (OK / FAILED / MISSING).
- **Links** (`Ctrl+Shift+F5` symbolic, Commands menu for hard links): creates a link to the file under the cursor; the target path is pre-filled with the other panel's folder.

## Copy / move queue
- **F5 / F6** then **OK** (Enter) runs the operation right away; **Add to queue** (button or **F2** in the dialog, also for delete) puts it in the queue.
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
  View, Edit, Copy/Cut/Paste/Move/Rename/Delete, New folder, Copy path, Checksums, Properties. The clicked row gets the cursor; an existing selection is kept.
