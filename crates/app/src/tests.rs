//! Tests of the app-side logic that decides *which* files an operation touches and *where* they go.
use super::*;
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
