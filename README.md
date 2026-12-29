# wincom

[![CI](https://github.com/johnykvsky/wincom/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/johnykvsky/wincom/actions/workflows/ci.yml)
![Version](https://img.shields.io/badge/dynamic/toml?url=https%3A%2F%2Fraw.githubusercontent.com%2Fjohnykvsky%2Fwincom%2Fmain%2Fcrates%2Fapp%2FCargo.toml&query=%24.package.version&prefix=v&label=version&color=brightgreen)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
![Platform](https://img.shields.io/badge/platform-Linux-lightgrey)
![Language](https://img.shields.io/badge/language-Rust-orange)
![GUI](https://img.shields.io/badge/GUI-egui%20%2F%20eframe-blue)

Welcome to wincom, your wingman, commander on your commands

Fast, simple two-panel file manager in Rust (egui). Inspired by Total Commander / Double Commander.

![Screenshot](wincom.jpg)

Linux only; no network, no plugins, English only.
See [how it compares to Double Commander and Total Commander](COMPARISON.md).

## Download
[Releases](https://github.com/johnykvsky/wincom/releases) have a build for x86-64, made on Ubuntu 24.04: it needs glibc 2.39
or newer, and OpenGL. To install it for the current user, with `~/.local/bin` in your `PATH`:

    tar -xzf wincom-*-linux-x86_64.tar.gz -C ~/.local --strip-components=1
    update-desktop-database ~/.local/share/applications

## Build
Needs Rust 1.95 or newer and `make`.

    make run

Layout: `crates/core` (listing, sorting, file operations, watcher, config - no UI) and `crates/app` (egui UI).
Run `make help` for build targets: `build`, `run`, `test`, `lint`, `check` (lint and test, like CI), `test-fat` (FAT/exFAT tests on loop-mounted images, needs sudo), `fmt`, `clean`, `install`/`uninstall`, `reset-config`.

## Config (`~/.config/wincom/`)
Settings live in `~/.config/wincom/config.toml`. **Settings -> Edit settings (config.toml)...** opens it in your `editor`, and
**Settings -> Reload settings** applies it without a restart. Every option (theme, editor/viewer, terminal, toolbar, keys, ...)
is listed and explained in [SETTINGS.md](SETTINGS.md).

## Keyboard shortcuts
All default keys (Total Commander / Double Commander style) are listed in [SHORTCUTS.md](SHORTCUTS.md).

## Command-line options and single instance
    wincom [OPTIONS] [PATH]...        -l/--left DIR   -r/--right DIR   --hidden   -V/--version   -h/--help
Every PATH opens as a new tab in the active panel (a file path opens its folder with the cursor on the file; an already open folder just gets focus).
`-l` / `-r` target a specific panel. With `single_instance = true` (default) a second `wincom ...` hands its folders to the running window
(brought to the front, also from the tray) and exits; a stale socket from a crashed instance is detected and replaced.
The size of the window is remembered for the next start.

`--hidden` starts minimized to the tray (needs `tray = true`; without a tray the window is shown normally).

## Install and start at login
- `make install` installs the binary, a desktop entry (so wincom appears in the application menu and can open folders) and the icon
  into `~/.local` (`make build && sudo make install PREFIX=/usr/local` for system-wide, `DESTDIR=` for packaging); `make uninstall` removes them and the autostart entry.
  `make validate` checks the desktop file. Make sure `~/.local/bin` is in your `PATH`.
- **Start at login**: Show -> *Start at login (in tray)* (checkbox; also bindable as the `toggle_autostart` action) writes / removes
  `~/.config/autostart/wincom.desktop`, which runs `wincom --hidden`. At login wincom then sits in the tray; click the tray icon to open it.
  The entry points to the binary you ran when you ticked it, so tick it again after moving the binary.

## Drag and drop
Dragging a selected entry takes the whole selection, dragging any other entry takes only that one. `Esc` cancels.
- **Into a panel** (from the other panel, the desktop or another application): the files go to the panel's folder, or to
  the folder under the pointer; the target is outlined. A small menu asks **Copy here / Move here**; hold `Ctrl` (copy) or
  `Shift` (move) while dropping to skip it. It then runs as a normal operation, with the usual questions about existing files.
- **Out of wincom**: the receiving application decides what to do with the files. wincom offers a copy, or a move while
  `Shift` is held.
- Entries inside an archive cannot be dragged (extract them with F5), and nothing can be dropped into one.
- **Wayland**: only dragging between the panels works. For other applications, X11 (also a Cinnamon, XFCE or KDE X11
  session) is needed.

## Viewer (F3)
Opens in its own window; reads the file on demand, so any size opens instantly. Text only: no image/audio/video preview.
System files without a size (`/proc`, `/sys`) are shown too, up to 16 MiB, as they were when opened.
- **Keys**: see [SHORTCUTS.md](SHORTCUTS.md#viewer-f3).
- **Find** (`Ctrl+F`, `F3` or `F7`): `Enter` or `F3` = next, `Shift+Enter` or `Shift+F3` = previous, wraps around, "Match case" (otherwise case is ignored); the match is highlighted.
  In hex mode type hex bytes (`65 6e 74`) or text.
- **Select & copy**: drag with the mouse to select (Shift+click extends, dragging past the top/bottom edge scrolls), `Ctrl+A` selects all;
  `Ctrl+C` or right-click → "Copy to clipboard" copies it (at most 64 MiB). In hex mode a selection made in the hex column copies
  as hex bytes (`41 0A FF`), one made in the ASCII column as the characters shown.
- **Word wrap** (`4`, View menu): lines break between words.
- **Go to** (`Ctrl+G`): a line number, a byte offset (decimal or `0x1F40`) or a percentage.
- **Encoding** (menu, or `E` = next): auto-detected (UTF-8, UTF-16, else Windows-1250 or ISO-8859-2 with a Central European locale, else Latin-1) and switchable to UTF-8, UTF-16 LE/BE, ISO-8859-1/2/15,
  Windows-1250/1251/1252, KOI8-R. The current one is shown in the status bar. Other files with NUL bytes open in hex.
- **Follow** (`F`, View menu): like `tail -f` - stays at the end while the file grows; scrolling up stops it. Handles truncated / rotated files (also when a new file takes the name).
Set `internal_viewer = false` in config.toml to use the external `viewer` command instead.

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
  out, absolute paths go below the target folder, symlinks pointing outside it are not created and are reported), an entry larger than it claims is stopped,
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
  desktop's keyboard settings, or bind `pack` to another key in config.toml.)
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
- **Copy/move conflicts**: an existing folder is asked about first - merge into it, skip, or rename - with "Apply to all folders"
  (a symbolic link to a folder counts as that folder, and the question says where it leads);
  then each existing file - overwrite, skip, overwrite if the new file is newer, larger or smaller, rename - with "Apply to all files". "Rename to" takes a plain
  file name (no `/`, not empty, `.` or `..`, at most 255 bytes). Nothing is ever replaced without your answer, even if a file
  appears while an operation runs.
- **Properties** (`Alt+Enter`): info and permissions (chmod) for one or many items, tri-state checkboxes for mixed selections, octal entry, optional recursion.
- **Find files** (`Alt+F7`): name mask, text inside (in any case, also for letters like `ż`; UTF-8, UTF-16, Windows-1250 and ISO-8859-2; binary files skipped), size range, subfolders, hidden. Enter starts the search, then goes to the selected file (as does a double-click), F3 views it.
- **Multi-rename** (`Ctrl+M`): `[N] [N2-5] [N3,2] [E] [C] [Y][M][D][h][m][s]`, find & replace, case, counter; live preview, collision checks, safe swaps.
  - Counting from the end: `[N-5-]` the last 5 characters, `[N-5,2]` 2 characters from the 5th last, `[N2--3]` from the 2nd to the 3rd last.
    `[E...]` takes the same ranges.
  - **Regex**: "Find" is a regular expression ([syntax](https://docs.rs/regex/latest/regex/#syntax)) for the whole name with its extension;
    `$1` (or `\1`) in the replacement is the first group, `$0` everything found.
  - **Presets**: save the settings under a name and load them later. They are kept in `state.json`.
  - **Edit names...** opens the new names in your editor (`editor` in config.toml), one in a line. Save the list to see the names in the preview,
    then press Rename. Keep the lines in their order: each one belongs to one file.
- **Checksums** (`Ctrl+Shift+H`, Commands menu, right-click menu): MD5 / SHA-1 / SHA-256 / SHA-512 of the selected files (folders recursively), computed in the
  background, with "Save as `<name>.sha256`" in `sha256sum` format. With the cursor on a `.md5/.sha1/.sha256/.sha512` file the same key **verifies** it (OK / FAILED / MISSING);
  the BSD style (`SHA256 (name) = ...`) works too, Windows paths (`sub\file`) are found, and lines that cannot be read are reported.
- **Links** (`Ctrl+Shift+F5` symbolic, Commands menu for hard links): creates a link to the file under the cursor; the target path is pre-filled with the other panel's folder.

## Copy / move queue
- **F5 / F6** then **OK** (Enter) runs the operation right away; **Add to queue** (button or **F2** in the dialog, also for delete) puts it in the queue.
  Queued operations run one after another, in order; operations started with Start run in parallel.
- Operations never block the window: a progress strip under the panels shows the current one (progress, speed, time left, Pause / Cancel).
  Copying to a USB drive keeps pace with the drive, so speed and time left are real, and little is left to write after a cancel.
  Cancel takes about a second at most, even when the drive hangs: the original stays, and the unfinished file is removed once the drive answers.
  The icon at the right end of the toolbar is grey while nothing is going on; otherwise it shows how many operations there are.
  `Ctrl+Shift+Q`, that icon or **Queue...** opens the **Operations** window: pause/resume, cancel, **Start now**, move up/down, and **Hold queue**
  (queued operations wait while it is on). A conflict (file exists) is asked when the operation reaches it.
- Before copying or extracting, wincom checks that the destination has enough free space (a move on the same filesystem needs none);
  if not, it asks whether to continue anyway.
  When a file cannot be copied, moved, extracted or packed, and trying again may help (a loose USB stick, a lost network drive, a full disk),
  it asks: retry, skip, skip all, or cancel. Skipped files are listed at the end.
  Retry goes on with a big file where it stopped, unless the file has changed since.
  Names that a FAT or exFAT drive cannot store are shown before anything is copied there.
  When the trash does not take something (a drive without one, no rights), it asks whether to delete it permanently instead.
  Copies keep modification times of files and folders. Quitting while operations run asks once; quitting again
  cancels them, waits until they have stopped (finished files are kept, the half-written one is removed) and then exits.
  Without a tray the window's close button follows the same rules.

## System tray and quick search
- **Tray** (`tray = true`): a tray icon (StatusNotifierItem - KDE, Cinnamon, XFCE, GNOME with AppIndicator). The window's close
  button hides the window to the tray; click the icon to show/hide it, or use its menu. **F10 / File → Exit / tray → Quit** really quit.
  F10 and Exit ask first; `confirm_quit = false` turns that off.
  If the desktop has no tray host, the close button simply exits. The hidden window comes back by itself when an operation
  has a question or a problem to report, or when the tray icon disappears.
  On Wayland a window cannot be hidden, so with the tray on wincom runs through XWayland there; without XWayland the
  close button exits.
- **Quick search** (`quick_search_letters = true`): just type letters to jump to the first file/folder starting with them (case-insensitive).
  Keep typing to refine, ↑/↓ for the next/previous match, Enter opens, Esc cancels; the bar turns red when nothing matches.
  With the option off, only `Ctrl+S` starts quick search.

## Background loading, live updates, context menu
- Folders are read and sorted on a worker thread: small ones appear instantly, huge ones show `..` and "Loading..." and fill in when ready (the UI never freezes).
- The active folder of each panel is watched with inotify, so files created/deleted/renamed elsewhere show up immediately (no polling; idle CPU stays near zero).
- Right-click a file for a menu: Open, **Open with** (applications registered for the file's MIME type or a more general one from `.desktop` files, plus what you added and without what you removed in `mimeapps.list`; default first),
  View, Edit, Copy/Cut/Paste/Move/Rename/Delete, New folder, Copy path, Checksums, Properties. The clicked row gets the cursor; an existing selection is kept.
