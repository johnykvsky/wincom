# wincom keyboard shortcuts

These are the default keys. They follow Total Commander and Double Commander. You can change any key in the main
window in `~/.config/wincom/config.json` (on macOS `~/Library/Application Support/wincom/config.json`), in the `keys` section: `"Ctrl+F5": "sort_date"` binds a key, and an empty
string unbinds a default (`"Alt+F4": ""`). The action names are listed in the last column. Keys marked *fixed* are
built in and cannot be rebound.

On macOS, `Ctrl+` in the tables below means `Cmd` (`⌘`) — the primary modifier — and `Cmd+Q` also quits.

## Files

| Key | Does | Action |
|---|---|---|
| F2, Shift+F6 | Rename (F2 on `..` edits the path) | `rename` |
| F3 | View (built-in viewer, or `viewer` if `internal_viewer` is off) | `view` |
| Alt+F3 | View with the external `viewer` | `view_external` |
| F4 | Edit in `editor` | `edit` |
| Shift+F4 | New file: asks for a name, creates it empty, opens the editor | `new_file` |
| F5 | Copy to the other panel (inside an archive: extract) | `copy` |
| Shift+F5 | Copy here under a new name | `copy_here` |
| Ctrl+C | Remember the selection (or the item under the cursor) for pasting; its paths also go to the system clipboard as text | `clip_copy` |
| Ctrl+X | Cut: like Ctrl+C, but pasting moves the files and folders (once) | `clip_cut` |
| Ctrl+V | Paste: copy (after Ctrl+X: move) the remembered files and folders into the current folder | `clip_paste` |
| F6 | Move to the other panel | `move` |
| F7 | New folder | `mkdir` |
| F8, Delete | Move to trash | `delete` |
| Shift+F8, Shift+Delete | Delete permanently | `delete_permanent` |
| Enter | Open (folder, archive, or file in its application) | `open` |
| Alt+Enter | Properties and permissions | `properties` |
| Alt+Shift+Enter | Calculate the sizes of all folders | `calc_sizes` |
| Ctrl+Shift+F5 | Create a symbolic link | `symlink` |
| Ctrl+Shift+H | Checksums (on a `.md5`/`.sha1`/`.sha256`/`.sha512` file: verify) | `checksum` |
| Ctrl+M | Multi-rename | `multi_rename` |
| Alt+F7 | Find files | `search` |
| Shift+F10 | Right-click menu of the file under the cursor | `context_menu` |

## Archives

| Key | Does | Action |
|---|---|---|
| Ctrl+PgDn | Open the file under the cursor as an archive | `open_archive` |
| Alt+F5 | Pack the selection into a new archive | `pack` |
| Alt+F9 | Extract the archive under the cursor | `extract_archive` |

Cinnamon, GNOME and some other desktops take Alt+F5 for "unmaximize window". Free it in the desktop's keyboard
settings, or bind `pack` to another key.

## Navigation

| Key | Does | Action |
|---|---|---|
| Up, Down, PgUp, PgDn, Home, End | Move the cursor | `up`, `down`, `page_up`, `page_down`, `home`, `end` |
| Tab | Switch to the other panel | `switch_panel` |
| Backspace, Ctrl+PgUp | Parent folder | `parent` |
| Ctrl+\ | Root folder | `root` |
| Ctrl+Home | Home folder | `home_dir` |
| Ctrl+Shift+E / Ctrl+Shift+W | Back / forward in the tab's folder history | `history_back`, `history_forward` |
| Ctrl+Left / Ctrl+Right | Show the folder under the cursor (on a file: the current folder) in the left / right panel | `open_in_left`, `open_in_right` |
| Ctrl+Up | Open the folder under the cursor in a new tab in this panel | `open_in_new_tab` |
| Ctrl+Shift+Up | Open the folder under the cursor in a new tab in the other panel | `open_in_other_new_tab` |
| Ctrl+L | Edit the path | `edit_path` |
| Ctrl+D | Hotlist (favourite folders): Up / Down (Home / End) to pick, Enter to open, Esc to close | `hotlist` |
| Ctrl+U | Swap the panels | `swap_panels` |
| Ctrl+R | Refresh | `refresh` |
| Ctrl+. | Show / hide hidden files | `toggle_hidden` |

## Tabs

| Key | Does | Action |
|---|---|---|
| Ctrl+T | New tab | `new_tab` |
| Ctrl+W | Close tab | `close_tab` |
| Alt+Left / Alt+Right | Previous (left) / next (right) tab | `prev_tab`, `next_tab` |
| Ctrl+Tab / Ctrl+Shift+Tab | Next / previous tab | `next_tab`, `prev_tab` |

## Selection

| Key | Does | Action |
|---|---|---|
| Space | Select / unselect the item under the cursor (on a folder also calculates its size). The cursor stays put unless `space_moves_down` is set | `toggle_select` |
| Insert | Select / unselect and move to the next item | `select_down` |
| Shift+Up / Shift+Down | Select while moving | `select_up`, `select_down` |
| Ctrl+A | Select all | `select_all` |
| Ctrl+Shift+A | Unselect all | `unselect_all` |
| `+` | Select by mask | *fixed* (`select_mask`) |
| `-` | Unselect by mask | *fixed* (`unselect_mask`) |
| `*` | Invert the selection | *fixed* (`invert_selection`) |

## Sorting

| Key | Does | Action |
|---|---|---|
| Ctrl+F3 | Sort by name | `sort_name` |
| Ctrl+F4 | Sort by extension | `sort_ext` |
| Ctrl+F5 | Sort by date | `sort_date` |
| Ctrl+F6 | Sort by size | `sort_size` |

## Quick search

| Key | Does |
|---|---|
| Letters | Start quick search: jump to the first file starting with them (when `quick_search_letters` is on) |
| Ctrl+S | Start quick search (action `quick_search`) |
| Up / Down | Previous / next match |
| Backspace | Remove the last letter |
| Enter | Open the match |
| Esc | Cancel |

## Tools and window

| Key | Does | Action |
|---|---|---|
| F9, Ctrl+Shift+T | Open a terminal in the current folder | `terminal` |
| Ctrl+Shift+Q | Operations queue | `operations` |
| Enter, Esc | Close the operations window | *fixed* |
| F10 | Quit | `quit` |
| Alt+F4 | Window manager close: minimizes to the tray when the tray is on | *fixed* |

## Dialogs

| Key | Does |
|---|---|
| Enter | The outlined default button (OK, Yes, Rename, Save, Close, ...); a button reached with Tab is pressed instead |
| Tab, Shift+Tab | Next / previous field or button of the dialog |
| Esc | Cancel / close |
| F2 | Add to queue (copy, move, delete, pack and extract dialogs) |

When a **file already exists**, Enter skips it (nothing is overwritten); for a folder it merges. In the "Rename to" field
Enter renames.

In **Find files**: Enter in a field starts the search, then Enter goes to the selected file, Up / Down move through the results, F3 views the file.

## Viewer (F3)

These keys are fixed.

| Key | Does |
|---|---|
| `1` / `3` | Text / hex mode |
| `4` | Word wrap on / off |
| `E` | Next encoding |
| `F` | Follow the end of a growing file (like `tail -f`) |
| Up, Down, PgUp, PgDn, Space, Backspace, Home, End | Scroll (Ctrl+Home: to the top when scrolled sideways) |
| Left / Right | Scroll sideways (without word wrap; Ctrl = faster) |
| Shift+mouse wheel | Scroll sideways |
| Ctrl+F, F3, F7 | Find |
| Enter / Shift+Enter, F3 / Shift+F3 | Next / previous match (F3: while the find bar is open) |
| Ctrl+G | Go to a line, byte offset or percentage |
| Ctrl+A | Select all |
| Ctrl+C | Copy the selection |
| Esc | Close the find / go-to bar, then the viewer |
| Q, F10 | Close the viewer |

## Actions without a default key

These can be bound in `keys` or put on the `toolbar`: `target_equals_source`, `invert_selection`, `select_mask`,
`unselect_mask`, `reverse_sort`, `hardlink`, `toggle_status_bar`, `toggle_autostart`, `settings`,
`reload_settings`, `settings_folder`, `theme_light`, `theme_dark`, `about`.
