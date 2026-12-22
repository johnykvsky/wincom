//! Tests of the app-side logic that decides *which* files an operation touches and *where* they go.
use super::*;
#[cfg(not(target_os = "macos"))]
use std::os::unix::ffi::OsStrExt;
use wincom_core::entry::Sort;

fn tmp(n: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("wincom_app_{}_{}", n, std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn loaded(d: &Path) -> panel::Tab {
    let mut t = panel::Tab::new(d.to_path_buf().into(), true, Sort::default());
    while t.loading.is_some() {
        t.poll_load(true);
    }
    t
}

fn at(t: &mut panel::Tab, name: &str) {
    t.cursor = t.entries.iter().position(|e| e.name == name).unwrap();
}

#[test]
fn sources_are_the_selection_or_else_the_cursor() {
    let d = tmp("src");
    for n in ["a", "b", "c"] {
        std::fs::write(d.join(n), n).unwrap();
    }
    let mut t = loaded(&d);
    at(&mut t, "b");
    assert_eq!(
        t.sources(),
        [d.join("b")],
        "nothing selected: the cursor entry"
    );
    t.selected.insert("a".into());
    t.selected.insert("c".into());
    assert_eq!(
        t.sources(),
        [d.join("a"), d.join("c")],
        "a selection wins over the cursor"
    );
    t.selected.clear();
    t.cursor = 0;
    assert!(t.entries[0].is_parent);
    assert!(t.sources().is_empty(), "`..` is never an operation source");
    // a selected name that has disappeared from the folder is not acted upon
    t.selected.insert("gone".into());
    assert!(t.sources().is_empty());
    let _ = std::fs::remove_dir_all(&d);
}

/// Uses a file name with bytes that are not valid UTF-8; macOS filesystems reject those.
#[cfg(not(target_os = "macos"))]
#[test]
fn sources_use_exact_on_disk_names() {
    let d = tmp("raw");
    let raw = std::ffi::OsStr::from_bytes(b"f\xff");
    std::fs::write(d.join(raw), "RAW").unwrap();
    std::fs::write(d.join("f\u{FFFD}"), "OTHER").unwrap();
    let mut t = loaded(&d);
    let lossy = t.entries.iter().find(|e| e.lossy()).unwrap().name.clone();
    at(&mut t, &lossy);
    assert_eq!(t.sources(), [d.join(raw)]);
    t.selected.insert("f\u{FFFD}".into());
    assert_eq!(
        t.sources(),
        [d.join("f\u{FFFD}")],
        "only the one that was selected"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// Uses a file name with bytes that are not valid UTF-8; macOS filesystems reject those.
#[cfg(not(target_os = "macos"))]
#[test]
fn rename_items_carry_raw_names_and_real_text() {
    let d = tmp("ritems");
    let raw = std::ffi::OsStr::from_bytes(b"f\xff");
    std::fs::write(d.join(raw), "RAW").unwrap();
    std::fs::write(d.join("f\u{FFFD}"), "OTHER").unwrap();
    std::fs::write(d.join("plain.txt"), "").unwrap();
    let mut t = loaded(&d);
    at(&mut t, "plain.txt");
    let items = t.rename_items();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].0.name, "plain.txt");
    for e in t.entries.clone() {
        if !e.is_parent {
            t.selected.insert(e.name);
        }
    }
    let items = t.rename_items();
    assert_eq!(items.len(), 3);
    let it = items
        .iter()
        .find(|(_, r)| r.as_bytes() == b"f\xff")
        .unwrap();
    assert!(
        !it.0.name.contains('~'),
        "templates never see the display suffix"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// Uses a file name with bytes that are not valid UTF-8; macOS filesystems reject those.
#[cfg(not(target_os = "macos"))]
#[test]
fn multi_rename_window_hands_over_raw_names() {
    let d = tmp("mwin");
    let raw = std::ffi::OsStr::from_bytes(b"f\xff").to_os_string();
    std::fs::write(d.join(&raw), "RAW").unwrap();
    std::fs::write(d.join("f\u{FFFD}"), "OTHER").unwrap();
    let mut t = loaded(&d);
    let lossy = t.entries.iter().find(|e| e.lossy()).unwrap().name.clone();
    at(&mut t, &lossy);
    let mut w = multiren::RenameWin::new(d.clone(), t.rename_items());
    w.set_name_mask("fixed");
    let pairs = w.final_pairs().unwrap();
    assert_eq!(pairs, [(raw.clone(), "fixed".to_string())]);
    assert!(wincom_core::rename::apply(&d, &pairs).is_empty());
    assert_eq!(std::fs::read_to_string(d.join("fixed")).unwrap(), "RAW");
    assert_eq!(
        std::fs::read_to_string(d.join("f\u{FFFD}")).unwrap(),
        "OTHER"
    );
    // a file appearing after the preview blocks the rename instead of being overwritten
    std::fs::write(d.join("x.txt"), "").unwrap();
    let mut t = loaded(&d);
    at(&mut t, "fixed");
    let mut w = multiren::RenameWin::new(d.clone(), t.rename_items());
    w.set_name_mask("late");
    std::fs::write(d.join("late"), "appeared").unwrap();
    assert!(w.final_pairs().is_none());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn f2_target() {
    let cwd = Path::new("/data/dir");
    assert_eq!(
        dialogs::rename_target("a.txt", "a.txt", cwd),
        None,
        "unchanged"
    );
    assert_eq!(dialogs::rename_target("  ", "a.txt", cwd), None, "blank");
    assert_eq!(
        dialogs::rename_target(" a ", "a", cwd),
        Some(PathBuf::from("/data/dir/ a ")),
        "spaces are part of the name"
    );
    assert_eq!(
        dialogs::rename_target("../up.txt", "a", cwd),
        Some(PathBuf::from("/data/dir/../up.txt"))
    );
    assert_eq!(
        dialogs::rename_target("/abs/x", "a", cwd),
        Some(PathBuf::from("/abs/x"))
    );
    let home = dirs::home_dir().unwrap();
    assert_eq!(
        dialogs::rename_target("~/x", "a", cwd),
        Some(home.join("x"))
    );
    assert_eq!(
        dialogs::rename_target("~x", "a", cwd),
        Some(PathBuf::from("/data/dir/~x")),
        "only ~ or ~/ mean home"
    );
}

#[test]
fn copy_move_destination() {
    let other = Path::new("/other/panel");
    assert_eq!(
        expand("/other/panel/", other),
        PathBuf::from("/other/panel/")
    );
    assert_eq!(expand("sub", other), PathBuf::from("/other/panel/sub"));
    assert_eq!(
        expand("  /x/y  ", other),
        PathBuf::from("/x/y"),
        "typing slips are trimmed"
    );
    assert_eq!(expand("~", other), dirs::home_dir().unwrap());
    assert_eq!(
        expand_exact(" a ", other),
        PathBuf::from("/other/panel/ a ")
    );
}

#[test]
fn delete_question_names_what_is_deleted() {
    let one = [PathBuf::from("/d/report.pdf")];
    assert_eq!(
        actions::delete_question(&one, true),
        "Permanently delete \"report.pdf\"? This cannot be undone."
    );
    assert_eq!(
        actions::delete_question(&one, false),
        "Move \"report.pdf\" to trash?"
    );
    let two = [PathBuf::from("/d/a"), PathBuf::from("/d/b")];
    assert_eq!(
        actions::delete_question(&two, false),
        "Move 2 items to trash?"
    );
}

fn load(t: &mut panel::Tab) {
    while t.loading.is_some() {
        t.poll_load(true);
    }
}

fn stored_zip(path: &Path, files: &[(&str, &[u8])]) {
    use std::io::Write;
    let mut w = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    for (name, data) in files {
        w.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        w.write_all(data).unwrap();
    }
    w.finish().unwrap();
}

#[test]
fn browsing_into_an_archive_and_back_out() {
    use wincom_core::location::Location;
    let d = tmp("arc");
    let z = d.join("b.zip");
    stored_zip(&z, &[("docs/a.txt", b"aa"), ("top.txt", b"t")]);
    let mut t = panel::Tab::new(d.clone().into(), true, Sort::default());
    load(&mut t);
    assert!(t.archive.is_none(), "a folder holds no archive");
    // the archive's root: entries come from the index, none has a path on disk
    t.navigate(Location::archive_root(z.clone()), None, true);
    load(&mut t);
    assert!(t.error.is_none(), "{:?}", t.error);
    assert!(
        t.archive.is_some(),
        "the tab keeps the archive while it shows it"
    );
    let names: Vec<_> = t.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["..", "docs", "top.txt"]);
    at(&mut t, "top.txt");
    assert!(t.sources().is_empty() && t.current_path().is_none());
    // into a folder of the archive and back: the cursor comes back to it
    let docs = t.entries.iter().find(|e| e.name == "docs").unwrap().clone();
    let inside = t.loc.child(&docs);
    t.navigate(inside, None, true);
    load(&mut t);
    assert_eq!(
        t.entries
            .iter()
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>(),
        ["..", "a.txt"]
    );
    assert_eq!(t.entries[1].size, 2);
    let (up, name) = t.loc.parent().unwrap();
    t.navigate(up, Some(name), true);
    load(&mut t);
    assert_eq!(t.current().unwrap().name, "docs");
    // out of the archive: back in its folder, on the archive, and the archive is let go
    let (up, name) = t.loc.parent().unwrap();
    assert_eq!(up, Location::Dir(d.clone()));
    t.navigate(up, Some(name), true);
    load(&mut t);
    assert_eq!(t.current().unwrap().name, "b.zip");
    assert!(t.archive.is_none());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn saved_tabs_inside_archives_are_restored_or_fall_back() {
    use wincom_core::location::Location;
    let d = tmp("restore");
    let z = d.join("b.zip");
    stored_zip(&z, &[("docs/a.txt", b"aa")]);
    assert_eq!(
        restore(&z.join("docs")),
        Some(Location::Archive {
            file: z.clone(),
            inner: "docs".into()
        })
    );
    std::fs::write(&z, "not a zip any more").unwrap();
    assert_eq!(
        restore(&z.join("docs")),
        Some(Location::Dir(d.clone())),
        "falls back to its folder"
    );
    assert_eq!(
        restore(&d.join("gone/folder")),
        None,
        "a folder that is gone is dropped, as before"
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn extract_picks_the_selected_archive_entries() {
    use wincom_core::location::Location;
    let d = tmp("arc_nodes");
    let z = d.join("b.zip");
    stored_zip(
        &z,
        &[("docs/a.txt", b"aa"), ("top.txt", b"t"), ("z.txt", b"z")],
    );
    let mut t = panel::Tab::new(d.clone().into(), true, Sort::default());
    load(&mut t);
    assert!(t.archive_nodes().is_none(), "not in an archive");
    t.navigate(Location::archive_root(z.clone()), None, true);
    load(&mut t);
    at(&mut t, "..");
    assert!(t.archive_nodes().is_none(), "`..` is never extracted");
    at(&mut t, "top.txt");
    let (a, n) = t.archive_nodes().unwrap();
    assert_eq!(
        n.iter().map(|&k| a.index.path_of(k)).collect::<Vec<_>>(),
        ["top.txt"]
    );
    t.selected.insert("docs".into());
    t.selected.insert("z.txt".into());
    let (a, n) = t.archive_nodes().unwrap();
    let mut got: Vec<_> = n.iter().map(|&k| a.index.path_of(k)).collect();
    got.sort();
    assert_eq!(got, ["docs", "z.txt"], "the selection wins over the cursor");
    // F3 / F4 / Enter work on the entry under the cursor, whatever is selected
    let (a, n) = t.archive_current().unwrap();
    assert_eq!(a.index.path_of(n), "top.txt");
    let _ = std::fs::remove_dir_all(&d);
}

/// Alt+Left / Alt+Right: back and forward through the folders a tab showed, with the cursor where it was.
#[test]
fn folder_history_goes_back_and_forward() {
    let d = tmp("hist");
    std::fs::create_dir_all(d.join("a/b")).unwrap();
    std::fs::write(d.join("x"), "").unwrap();
    let mut t = loaded(&d);
    let wait = |t: &mut panel::Tab| {
        while t.loading.is_some() {
            t.poll_load(true);
        }
    };
    let name = |t: &panel::Tab| t.current().map(|e| e.name.clone());
    assert!(!t.history(true, true), "nothing to go back to yet");
    at(&mut t, "a");
    t.navigate(d.join("a").into(), None, true);
    wait(&mut t);
    t.navigate(d.join("a/b").into(), None, true);
    wait(&mut t);
    assert!(t.history(true, true));
    wait(&mut t);
    assert_eq!(t.loc, d.join("a").into());
    assert!(t.history(true, true));
    wait(&mut t);
    assert_eq!(t.loc, d.clone().into());
    assert_eq!(
        name(&t).as_deref(),
        Some("a"),
        "cursor back on the folder it entered"
    );
    assert!(!t.history(true, true));
    assert!(t.history(false, true));
    wait(&mut t);
    assert_eq!(t.loc, d.join("a").into());
    // going somewhere new drops the forward history
    t.navigate(d.clone().into(), None, true);
    wait(&mut t);
    assert!(!t.history(false, true));
    // a folder that is gone is skipped
    std::fs::remove_dir_all(d.join("a")).unwrap();
    assert!(t.history(true, true));
    assert_eq!(
        t.loc,
        d.clone().into(),
        "removed a/ skipped, landed on the folder before it"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// Enter in the delete question means Yes, but on a focused button it presses that button.
#[test]
fn enter_on_no_does_not_delete() {
    use dialogs::Confirm::{self, *};
    let answer = |tabs: usize| {
        let ctx = egui::Context::default();
        let mut got = Confirm::Open;
        for i in 0..tabs + 3 {
            let key = match i {
                0 | 1 => None, // the window finds its size first
                _ if i < tabs + 2 => Some(Key::Tab),
                _ => Some(Key::Enter),
            };
            let events = key.map(|key| Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            });
            let input = egui::RawInput {
                events: events.into_iter().collect(),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                got = dialogs::ask_delete(ui.ctx(), "Delete", "Delete it?");
            });
            out.textures_delta.clear();
        }
        got
    };
    assert_eq!([0, 1, 2, 3].map(answer), [Yes, Yes, No, Queue]);
}

/// Ctrl+C / Ctrl+X / Ctrl+V arrive from egui as clipboard events and must still go through the key map.
#[test]
fn clipboard_events_reach_the_key_map() {
    let (map, warn) = Keymap::new(&wincom_core::config::default_keys());
    assert!(warn.is_empty(), "{warn:?}");
    let action = |ev: Event| {
        let key = input::clipboard_key(&ev)?;
        map.by_key
            .get(&keys::combo(key, &egui::Modifiers::COMMAND))
            .copied()
    };
    assert_eq!(action(Event::Copy), Some(Action::ClipCopy));
    assert_eq!(action(Event::Cut), Some(Action::ClipCut));
    assert_eq!(action(Event::Paste("x".into())), Some(Action::ClipPaste));
    assert_eq!(action(Event::Text("c".into())), None);
}

#[test]
fn clipboard_text_is_one_path_per_line() {
    let src = [PathBuf::from("/d/a b"), PathBuf::from("/d/c")];
    assert_eq!(actions::clip_text(&src), "/d/a b\n/d/c");
}
