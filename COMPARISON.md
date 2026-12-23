# wincom vs Double Commander and Total Commander

wincom is a deliberately small, Linux-only commander in the Total Commander tradition. This document says where it
matches the two big ones, where it differs on purpose, and what it does not have. The Double Commander and Total
Commander columns come from general knowledge of those programs, not from a feature-by-feature audit, so check them
against your version before relying on a detail.

## Design goals

| | wincom | Double Commander | Total Commander |
|---|---|---|---|
| Platforms | Linux (X11 and Wayland, tested on Cinnamon) | Linux, Windows, macOS, BSD | Windows (Wine on Linux) |
| Language / toolkit | Rust, egui | Free Pascal, Lazarus (GTK/Qt) | Delphi, native Windows |
| License | MIT, open source | GPL, open source | shareware, closed source |
| Priority | speed and simplicity | feature-complete clone | feature-complete original |
| Plugins | none, by design | WCX / WDX / WFX / WLX | WCX / WDX / WFX / WLX |
| Languages | English only | many translations | many translations |
| Network (FTP, SFTP, SMB) | none, by design | via plugins | built-in FTP, plugins for more |
| Configuration | JSON files, hand-edited | GUI settings dialogs plus XML | GUI settings plus INI files |
| Install size / startup | one binary, very fast start | larger, slower start | small, fast |

## What wincom has in common with both

- Two panels, tabs per panel, function-key bar (F3 view, F5 copy, F6 move, F7 new folder, F8 delete).
- Total Commander default hotkeys, rebindable in `config.json`.
- Quick search, selection by mask (`+`, `-`, `*`), Insert/Space selection.
- Multi-rename tool (`Ctrl+M`) with `[N]`, `[E]`, `[C]` style masks and a live preview.
- Search window (`Alt+F7`) by name, content and size.
- Directory hotlist (`Ctrl+D`), per-panel sort and columns.
- Built-in viewer (text, hex, several code pages), checksums, symbolic and hard links, properties and chmod.
- Copy/move queue with pause, speed and time left, conflict dialog with "apply to all".
- Light and dark themes, system tray.

## Where wincom does it differently

- **Config is JSON in `~/.config/wincom/`.** There is no settings dialog. Everything is documented in the README.
- **No built-in editor.** F4 opens the file in your own editor and this is a permanent decision.
- **Live updates through inotify.** Panels refresh as files change, with no polling and no manual refresh.
- **Background loading.** A huge folder loads on a worker thread, so the window never freezes.
- **Single instance with command-line arguments.** A second `wincom /path` opens a tab in the running window.
- **Configurable terminal.** `terminal_open` and `terminal_run` are argv templates, so any terminal works.
- **Status bar shows file type from magic bytes** and permissions, without running the `file` command.
- **Start at login in the tray** through an XDG autostart entry, toggled from the Show menu.
- **Trash by default.** F8 moves to the trash; Shift+F8 deletes for good.

## What wincom does not have

These exist in Double Commander, Total Commander or both and are missing from wincom.

### Left out on purpose

- Plugins of any kind (packers, file systems, viewers, content columns).
- FTP, SFTP, SMB and other network file systems.
- Built-in text editor.
- Windows and macOS support.
- Translations.
- Hotlist editor in the GUI. Folder history is only back / forward (Ctrl+Shift+E / Ctrl+Shift+W), with no list to pick from.
- Copying files through the clipboard to or from other applications (`Ctrl+C` / `Ctrl+X` / `Ctrl+V` work within wincom). Drag and drop does work, on X11 and macOS.
- Verify-after-copy.

### Not built yet (still on the wish-list)

- Archives as folders (browse, pack and unpack zip, tar, 7z and so on). This is parked for later and is the biggest gap in daily use.
- Directory synchronization and folder comparison.
- Quick filter (show only matching files in a panel).
- Searching by date.
- File comparison (side-by-side diff).
- Search results shown as a panel you can copy, move and delete from.
- Locked tabs, renamable tabs, reopening closed tabs and saved sets of favorite tabs.
- User-defined commands, a button-bar editor, icon toolbar and custom columns.
- Copy options dialog (follow links, ownership, attributes).
- Several more themes or a theme picker, UI zoom shortcuts.
- Open as root and open in the default file manager.
- Split and combine files, file associations dialog, thumbnails view, brief and full-icon view modes.

## When to pick which

- **wincom**: you want a fast, light two-panel manager on Linux with the Total Commander keys, and you are happy to edit a JSON file.
- **Double Commander**: you need archives, synchronization, plugins, a settings GUI or other operating systems.
- **Total Commander**: you work on Windows, or you depend on its plugin ecosystem and built-in FTP.
