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

/// Waits for a background job, however slow the machine is; panics if it never ends.
fn wait_while(running: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while running() {
        assert!(Instant::now() < deadline, "background job did not finish");
        std::thread::sleep(Duration::from_millis(5));
    }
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

/// Uses a file name with bytes that are not valid UTF-8.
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

/// Uses a file name with bytes that are not valid UTF-8.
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
    assert_eq!(items[0].1, "plain.txt");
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
    let same = wincom_core::rename::Opts::default();
    assert_eq!(
        wincom_core::rename::Namer::new(&same)
            .unwrap()
            .name(&it.0, 0),
        it.1,
        "templates see the name on disk, not the display suffix"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// Uses a file name with bytes that are not valid UTF-8.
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
    assert_eq!(pairs, [(raw.clone(), "fixed".into())]);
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

/// Ctrl+Shift+E / Ctrl+Shift+W: back and forward through the folders a tab showed, with the cursor where it was.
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
                got = dialogs::ask(
                    ui.ctx(),
                    "Delete",
                    "Delete it?",
                    key == Some(Key::Enter),
                    true,
                );
            });
            out.textures_delta.clear();
        }
        got
    };
    assert_eq!([0, 1, 2].map(answer), [Yes, No, Queue]);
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

/// Runs one frame per entry of `keys` and hands `ui` whether Enter was pressed in it.
fn frames(keys: &[Option<Key>], mut ui: impl FnMut(&egui::Context, usize, bool)) {
    let ctx = egui::Context::default();
    for (i, key) in keys.iter().enumerate() {
        let input = egui::RawInput {
            events: key
                .map(|key| Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Default::default(),
                })
                .into_iter()
                .collect(),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |u| ui(u.ctx(), i, *key == Some(Key::Enter)));
        out.textures_delta.clear();
    }
}

/// Enter on an existing file never overwrites it, unless Tab went to Overwrite; folders are merged.
#[test]
fn enter_on_a_conflict_loses_nothing() {
    let answer = |is_dir: bool, keys: &[Option<Key>], enabled: bool| {
        let c = conflict(is_dir);
        let (mut name, mut all, mut got) = (c.suggested.clone(), false, None);
        frames(keys, |ctx, i, _| {
            let first = i == 0;
            let (d, _) =
                dialogs::ask_conflict(ctx, &c, &mut name, &mut all, first, enabled, enabled);
            got = got.take().or(d);
        });
        got.map(|d| match d {
            Decision::Overwrite => "overwrite",
            Decision::Skip => "skip",
            Decision::Newer => "newer",
            Decision::Larger => "larger",
            Decision::Smaller => "smaller",
            Decision::Rename(_) => "rename",
        })
    };
    let (n, tab, enter) = (None, Some(Key::Tab), Some(Key::Enter));
    assert_eq!(answer(false, &[n, n, enter], true), Some("skip"));
    assert_eq!(answer(true, &[n, n, enter], true), Some("overwrite"));
    assert_eq!(answer(false, &[n, n, tab, enter], true), Some("newer"));
    assert_eq!(
        answer(false, &[n, n, tab, tab, enter], true),
        Some("larger")
    );
    assert_eq!(
        answer(false, &[n, n, tab, tab, tab, enter], true),
        Some("smaller")
    );
    // Skip, Newer, Larger, Smaller, Rename to, the name field
    assert_eq!(
        answer(false, &[n, n, tab, tab, tab, tab, tab, enter], true),
        Some("rename")
    );
    assert_eq!(
        answer(false, &[n, n, enter], false),
        None,
        "another dialog is open"
    );
}

/// Enter and Esc never fill a disk; only "Continue anyway" does.
#[test]
fn enter_does_not_continue_without_space() {
    let answer = |keys: &[Option<Key>], enabled: bool| {
        let n = ops::NoSpace { needed: 2, free: 1 };
        let mut got = dialogs::Confirm::Open;
        frames(keys, |ctx, _, _| {
            if got == dialogs::Confirm::Open {
                got = dialogs::ask_no_space(ctx, "Copy x", &n, enabled, enabled);
            }
        });
        got
    };
    use dialogs::Confirm::{No, Open, Yes};
    let (n, tab, enter) = (None, Some(Key::Tab), Some(Key::Enter));
    assert_eq!(answer(&[n, n, enter], true), No);
    assert_eq!(answer(&[n, n, Some(Key::Escape)], true), No);
    assert_eq!(answer(&[n, n, tab, enter, n], true), Yes);
    assert_eq!(
        answer(&[n, n, enter], false),
        Open,
        "another dialog is open"
    );
}

/// Enter and Esc keep the files the trash did not take; only "Delete permanently" deletes them.
#[test]
fn enter_does_not_delete_what_the_trash_refused() {
    let answer = |keys: &[Option<Key>], enabled: bool| {
        let mut got = dialogs::Confirm::Open;
        frames(keys, |ctx, _, _| {
            if got == dialogs::Confirm::Open {
                got = dialogs::ask_trash_failed(ctx, &[], enabled, enabled);
            }
        });
        got
    };
    use dialogs::Confirm::{No, Open, Yes};
    let (n, tab, enter) = (None, Some(Key::Tab), Some(Key::Enter));
    assert_eq!(answer(&[n, n, enter], true), No);
    assert_eq!(answer(&[n, n, Some(Key::Escape)], true), No);
    assert_eq!(answer(&[n, n, tab, enter, n], true), Yes);
    assert_eq!(answer(&[n, n, enter], false), Open);
}

/// Enter on a failure skips it, Esc cancels; the other answers need Tab or a click.
#[test]
fn enter_on_a_failure_skips_it() {
    use ops::OnFailure::*;
    let answer = |keys: &[Option<Key>], enabled: bool| {
        let f = ops::Failure {
            path: "/x".into(),
            error: "e".into(),
        };
        let mut got = (None, false);
        frames(keys, |ctx, _, _| {
            if got == (None, false) {
                got = dialogs::ask_failure(ctx, "Copy x", &f, enabled, enabled);
            }
        });
        got
    };
    let (n, tab, enter) = (None, Some(Key::Tab), Some(Key::Enter));
    assert_eq!(answer(&[n, n, enter], true), (Some(Skip), false));
    assert_eq!(answer(&[n, n, tab, enter, n], true), (Some(SkipAll), false));
    assert_eq!(answer(&[n, n, tab, tab, enter, n], true), (None, true));
    assert_eq!(
        answer(&[n, n, tab, tab, tab, enter, n], true),
        (Some(Retry), false)
    );
    assert_eq!(answer(&[n, n, Some(Key::Escape)], true), (None, true));
    assert_eq!(answer(&[n, n, enter], false), (None, false));
}

/// F5 / F6 style dialogs: Enter confirms from the text field and also when nothing has the focus.
#[test]
fn enter_presses_the_default_button() {
    for focus in [true, false] {
        let (mut text, mut pressed) = (String::from("/dst"), 0);
        frames(&[None, None, Some(Key::Enter), None], |ctx, i, enter| {
            egui::Window::new("Copy").show(ctx, |ui| {
                let r = ui.text_edit_singleline(&mut text);
                if focus && i == 0 {
                    r.request_focus();
                }
                pressed += dialogs::default_pressed(ui, true, "OK", enter) as u32;
                assert!(!dialogs::default_pressed(ui, false, "Disabled", enter));
            });
        });
        assert_eq!(pressed, 1, "focus in the field: {focus}");
    }
}

#[test]
fn enter_applies_the_multi_rename() {
    let d = tmp("mren_enter");
    std::fs::write(d.join("a.txt"), "a").unwrap();
    let mut t = loaded(&d);
    at(&mut t, "a.txt");
    let mut w = multiren::RenameWin::new(d.clone(), t.rename_items());
    let mut applied = 0;
    let keys = [None, None, Some(Key::Enter), None, Some(Key::Enter)];
    frames(&keys, |ctx, i, enter| {
        if i == 3 {
            assert_eq!(applied, 0, "nothing to rename yet");
            w.set_name_mask("b");
        }
        applied += matches!(
            w.show(ctx, 14.0, enter, &mut Default::default()),
            multiren::Outcome::Apply(_)
        ) as u32;
    });
    assert_eq!(applied, 1);
    let _ = std::fs::remove_dir_all(&d);
}

/// The list is read when it is saved, and once more before the files are renamed.
#[test]
fn names_edited_as_text() {
    let d = tmp("mren_edit");
    for n in ["a.txt", "b.txt"] {
        std::fs::write(d.join(n), n).unwrap();
    }
    let mut t = loaded(&d);
    t.selected.extend(["a.txt".to_string(), "b.txt".into()]);
    let mut w = multiren::RenameWin::new(d.clone(), t.rename_items());
    w.set_name_mask("x[N]");
    let list = w.edit();
    assert_eq!(std::fs::read_to_string(&list).unwrap(), "xa.txt\nxb.txt\n");
    std::fs::write(&list, "one line\n").unwrap();
    assert!(w.final_pairs().is_none(), "a line is missing");
    std::fs::write(&list, "b.txt\na.txt\n").unwrap();
    assert!(wincom_core::rename::apply(&d, &w.final_pairs().unwrap()).is_empty());
    assert_eq!(std::fs::read_to_string(d.join("a.txt")).unwrap(), "b.txt");
    drop(w);
    assert!(!list.exists(), "the list goes away with the window");
    let _ = std::fs::remove_dir_all(&d);
}

/// Find files opens ready to search: the first Enter starts it, the next one goes to the file found.
#[test]
fn enter_searches_and_then_goes_to_the_file() {
    let d = tmp("search_enter");
    std::fs::write(d.join("a.txt"), "a").unwrap();
    let mut w = search::SearchWin::new(&d, true);
    let mut went = None;
    let enter = Some(Key::Enter);
    frames(&[None, None, enter, None, None, enter], |ctx, i, enter| {
        if i == 3 {
            wait_while(|| w.running()); // the search runs on its own thread
        }
        if let search::Outcome::GoTo(p) = w.show(ctx, 14.0, enter) {
            went = Some(p);
        }
    });
    assert_eq!(went, Some(d.join("a.txt")));
    let _ = std::fs::remove_dir_all(&d);
}

/// While a dialog is open, Tab never reaches the main window and clicks beside the dialog do nothing.
#[test]
fn dialogs_keep_focus_and_clicks() {
    let d = tmp("hold");
    std::fs::write(d.join("a.txt"), "a").unwrap();
    let file = d.join("a.txt");
    for which in [
        "none", "delete", "props", "checksum", "rename", "search", "conflict",
    ] {
        let mut t = loaded(&d);
        at(&mut t, "a.txt");
        let mut props = props::PropsWin::open(vec![file.clone()]).unwrap();
        let mut sums = checksum::ChecksumWin::create(d.clone(), vec![file.clone()]).unwrap();
        let mut ren = multiren::RenameWin::new(d.clone(), t.rename_items());
        let mut find = search::SearchWin::new(&d, true);
        let pal = theme::Pal::from(&Theme::default().colors);
        let c = conflict(false);
        let (mut name, mut all) = (String::from("y"), false);
        let ctx = egui::Context::default();
        let (mut clicked, mut behind) = (0, false);
        wait_while(|| sums.running()); // the checksum is made on its own thread
        for i in 0..50 {
            let pos = egui::pos2(20.0, 20.0);
            let button = |pressed| Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            let event = match i {
                0..=2 => None,
                3 | 6 => Some(Event::PointerMoved(pos)),
                4 | 7 => Some(button(true)), // twice: a click must not lift the backdrop over the dialog
                5 | 8 => Some(button(false)),
                _ => Some(Event::Key {
                    key: Key::Tab,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Default::default(),
                }),
            };
            let size = egui::vec2(1600.0, 1000.0);
            let input = egui::RawInput {
                events: event.into_iter().collect(),
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                let r = ui.add_sized([200.0, 60.0], egui::Button::new("main window"));
                clicked += r.clicked() as u32;
                behind |= r.has_focus();
                let cx = ui.ctx();
                match which {
                    "none" => {}
                    "delete" => drop(dialogs::ask(cx, "Delete", "Delete it?", false, true)),
                    "props" => drop(props.show(cx, false)),
                    "checksum" => drop(sums.show(cx, &pal, false)),
                    "rename" => drop(ren.show(cx, 14.0, false, &mut Default::default())),
                    "search" => drop(find.show(cx, 14.0, false)),
                    _ => drop(dialogs::ask_conflict(
                        cx,
                        &c,
                        &mut name,
                        &mut all,
                        i == 0,
                        true,
                        true,
                    )),
                }
            });
            out.textures_delta.clear();
            if i == 2 && which != "none" {
                assert!(ctx.memory(|m| m.focused().is_some()), "{which}: no focus");
            }
        }
        let open = which != "none";
        assert_eq!(
            (clicked, behind),
            (if open { 0 } else { 2 }, !open),
            "{which}"
        );
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// A refused search puts the focus back into the field to correct.
#[test]
fn a_bad_search_folder_can_be_corrected_at_once() {
    let mut w = search::SearchWin::new(Path::new("/no/such/folder"), true);
    let mut focused = false;
    frames(
        &[None, None, Some(Key::Enter), None, None],
        |ctx, i, enter| {
            w.show(ctx, 14.0, enter);
            if i == 4 {
                focused = ctx.memory(|m| m.focused().is_some());
            }
        },
    );
    assert!(focused);
}

fn conflict(is_dir: bool) -> ops::Conflict {
    ops::Conflict {
        src: "/a/x".into(),
        dst: "/b/x".into(),
        src_size: 1,
        dst_size: 2,
        src_mtime: None,
        dst_mtime: None,
        is_dir,
        link_to: None,
        suggested: "x (2)".into(),
        problem: None,
    }
}

#[test]
fn dragging_takes_the_selection_only_from_a_selected_entry() {
    let d = tmp("drag");
    for n in ["a", "b", "c"] {
        std::fs::write(d.join(n), n).unwrap();
    }
    let mut t = loaded(&d);
    t.selected.insert("a".into());
    t.selected.insert("c".into());
    let row = |t: &panel::Tab, n: &str| t.entries.iter().position(|e| e.name == n).unwrap();
    assert_eq!(t.drag_sources(row(&t, "c")), [d.join("a"), d.join("c")]);
    assert_eq!(t.drag_sources(row(&t, "b")), [d.join("b")]);
    assert!(t.entries[0].is_parent);
    assert!(t.drag_sources(0).is_empty(), "`..` cannot be dragged");
    assert!(t.drag_sources(99).is_empty());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_drop_leaves_out_what_is_already_there() {
    let p = |l: &[&str]| l.iter().map(PathBuf::from).collect::<Vec<_>>();
    let to = |l: &[&str], d: &str| dnd::to_transfer(&p(l), Path::new(d));
    assert_eq!(to(&["/a/x", "/b/y"], "/b"), p(&["/a/x"]));
    assert!(to(&["/b/y"], "/b").is_empty(), "same folder");
    assert!(to(&["/b/d", "/a/x"], "/b/d").is_empty(), "onto itself");
    assert!(to(&["/b/d"], "/b/d/sub").is_empty(), "into itself");
    assert_eq!(to(&["/b/d"], "/b/dd"), p(&["/b/d"]));
}

/// A click anywhere in a panel makes it the active one, also below the last file; the rows still get theirs.
#[test]
fn clicking_empty_space_activates_the_panel() {
    let d = tmp("empty_click");
    std::fs::write(d.join("a"), "").unwrap();
    let click = |row: f32, button: egui::PointerButton| {
        let ctx = egui::Context::default();
        let theme = wincom_core::config::Theme::default();
        let pal = theme::Pal::from(&theme.colors);
        let mut p = Panel {
            tabs: vec![loaded(&d)],
            active: 0,
            view: Default::default(),
            rect: egui::Rect::NOTHING,
        };
        p.tab().cursor = 0;
        let (mut activated, mut context) = (false, None);
        for frame in 0..5 {
            let pos = p.tabs[0].list_rect.min + egui::vec2(50.0, row * 20.0);
            let button = |pressed| Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: Default::default(),
            };
            let events = match frame {
                2 => vec![Event::PointerMoved(pos)],
                3 => vec![button(true)],
                4 => vec![button(false)],
                _ => vec![],
            };
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(600.0, 500.0),
                )),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                let ev = panel::draw(ui, &mut p, &pal, false, 1, 12.0, 20.0, None, None);
                activated |= ev.activate;
                context = context.or(ev.context.map(|c| c.0));
            });
            out.textures_delta.clear();
        }
        (activated, p.tab().cursor, context)
    };
    use egui::PointerButton::{Primary, Secondary};
    // rows: "..", "a", then nothing
    assert_eq!(click(1.5, Primary), (true, 1, None), "on a row");
    assert_eq!(click(1.5, Secondary), (true, 1, Some(1)), "on a row");
    assert_eq!(click(6.5, Primary), (true, 0, None), "below the rows");
    assert_eq!(click(6.5, Secondary), (true, 0, None), "below the rows");
    let _ = std::fs::remove_dir_all(&d);
}

/// The app with a tray, without touching the user's settings; and what sends the tray's commands.
fn app_in(d: &Path, ctx: &egui::Context) -> (App, std::sync::mpsc::Sender<tray::Cmd>) {
    let cc = eframe::CreationContext::_new_kittest(ctx.clone());
    let start = Start {
        cfg: Config {
            tray: false, // not a real one
            ..Config::default()
        },
        state: State::default(),
        state_file: d.join("state.json"),
        warn: vec![],
        ipc_rx: None,
        can_hide: true,
        reqs: vec![],
        hidden: false,
    };
    let mut app = App::new(&cc, start);
    let (tray, commands) = tray::fake();
    app.tray = Some(tray);
    (app, commands)
}

/// One pass of what runs also while the window is hidden; the visibility it asks for.
fn pass(app: &mut App, ctx: &egui::Context, close: bool) -> Vec<bool> {
    let mut raw = egui::RawInput::default();
    if close {
        let v = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
        v.events.push(egui::ViewportEvent::Close);
    }
    let mut frame = eframe::Frame::_new_kittest();
    let mut out = ctx.run_ui(raw, |ui| {
        eframe::App::logic(app, &ui.ctx().clone(), &mut frame);
    });
    out.textures_delta.clear();
    let commands = &out.viewport_output[&egui::ViewportId::ROOT].commands;
    commands
        .iter()
        .filter_map(|c| match c {
            egui::ViewportCommand::Visible(v) => Some(*v),
            _ => None,
        })
        .collect()
}

/// A copy that waits for the answer to "overwrite?".
fn copy_with_question(app: &mut App, d: &Path) {
    std::fs::create_dir_all(d.join("to")).unwrap();
    std::fs::write(d.join("f"), "new").unwrap();
    std::fs::write(d.join("to/f"), "old").unwrap();
    app.start_op(OpKind::Copy, vec![d.join("f")], Some(d.join("to")), true);
    wait_while(|| !app.has_question());
}

#[test]
fn a_question_brings_the_hidden_window_back() {
    let d = tmp("hidden_question");
    let ctx = egui::Context::default();
    let (mut app, _commands) = app_in(&d, &ctx);
    assert_eq!(pass(&mut app, &ctx, true), [false], "close hides");
    assert!(
        pass(&mut app, &ctx, false).is_empty(),
        "and it stays hidden"
    );
    copy_with_question(&mut app, &d);
    assert_eq!(pass(&mut app, &ctx, false), [true]);
    // the user has seen it and hides the window anyway
    assert_eq!(pass(&mut app, &ctx, true), [false]);
    assert!(pass(&mut app, &ctx, false).is_empty());
    app.queue.cancel_all();
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn quit_from_the_tray_shows_its_warning() {
    let d = tmp("hidden_quit");
    let ctx = egui::Context::default();
    let (mut app, commands) = app_in(&d, &ctx);
    copy_with_question(&mut app, &d);
    assert_eq!(pass(&mut app, &ctx, true), [false]);
    commands.send(tray::Cmd::Quit).unwrap();
    assert_eq!(pass(&mut app, &ctx, false), [true]);
    assert!(
        app.modal.is_some() && app.stopping.is_none(),
        "it only asks"
    );
    commands.send(tray::Cmd::Quit).unwrap();
    pass(&mut app, &ctx, false);
    assert!(app.stopping.is_some());
    let _ = std::fs::remove_dir_all(&d);
}

/// F10 asks; Escape stays, Enter exits. F2 (the delete question's "Add to queue") means nothing here.
#[test]
fn f10_asks_before_it_quits() {
    let d = tmp("ask_quit");
    let ctx = egui::Context::default();
    let (mut app, _commands) = app_in(&d, &ctx);
    let press = |app: &mut App, key: Option<Key>| {
        let events = key.map(|key| Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        });
        let raw = egui::RawInput {
            events: events.into_iter().collect(),
            ..Default::default()
        };
        let mut frame = eframe::Frame::_new_kittest();
        let mut out = ctx.run_ui(raw, |ui| eframe::App::ui(app, ui, &mut frame));
        out.textures_delta.clear();
    };
    let asking = |app: &App| matches!(app.modal, Some(Modal::Quit));
    press(&mut app, None);
    press(&mut app, Some(Key::F10));
    assert!(asking(&app) && !app.quitting, "it only asks");
    press(&mut app, Some(Key::F2));
    assert!(asking(&app) && !app.quitting);
    press(&mut app, Some(Key::Escape));
    assert!(app.modal.is_none() && !app.quitting, "Escape stays");
    press(&mut app, Some(Key::F10));
    press(&mut app, None);
    press(&mut app, Some(Key::Enter));
    assert!(app.quitting, "Enter exits");

    app.quitting = false;
    app.cfg.confirm_quit = false;
    press(&mut app, Some(Key::F10));
    assert!(app.quitting && app.modal.is_none(), "switched off");

    // running operations have their own warning: not two questions in a row
    app.quitting = false;
    app.cfg.confirm_quit = true;
    copy_with_question(&mut app, &d);
    app.ask_quit(&ctx);
    assert!(matches!(app.modal, Some(Modal::Message { .. })) && !app.quitting);
    app.queue.cancel_all();
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn without_a_way_back_the_window_does_not_hide() {
    let d = tmp("hidden_gone");
    let ctx = egui::Context::default();
    let (mut app, commands) = app_in(&d, &ctx);
    assert_eq!(pass(&mut app, &ctx, true), [false]);
    app.tray.as_ref().unwrap().online.store(false, Relaxed);
    assert_eq!(pass(&mut app, &ctx, false), [true], "the icon is gone");
    assert!(pass(&mut app, &ctx, true).is_empty(), "close closes");
    app.tray.as_ref().unwrap().online.store(true, Relaxed);
    app.can_hide = false; // Wayland without X11
    assert!(pass(&mut app, &ctx, true).is_empty(), "close closes");
    commands.send(tray::Cmd::Toggle).unwrap();
    assert!(!pass(&mut app, &ctx, false).contains(&false));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn the_window_size_is_remembered_but_not_the_maximized_one() {
    let d = tmp("window");
    let ctx = egui::Context::default();
    let (mut app, _commands) = app_in(&d, &ctx);
    let mut show = |size: [f32; 2], maximized: bool| {
        let mut raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size.into())),
            ..Default::default()
        };
        let v = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
        v.maximized = Some(maximized);
        let mut out = ctx.run_ui(raw, |ui| app.remember_window(ui.ctx()));
        out.textures_delta.clear();
        app.state().window
    };
    show([1200.0, 800.0], false);
    let saved = show([2560.0, 1400.0], true);
    let want = WindowSize {
        width: 1200.0,
        height: 800.0,
        maximized: true,
    };
    assert_eq!(saved, want);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn every_toolbar_button_shows_when_it_is_under_the_mouse() {
    let d = tmp("toolbar_hover");
    let ctx = egui::Context::default();
    let (mut app, _commands) = app_in(&d, &ctx);
    for name in ["dark", "light"] {
        let t = Theme::load(name).0;
        theme::apply(&ctx, &t);
        ctx.all_styles_mut(|s| s.animation_time = 0.0);
        let hover = theme::hex(&t.colors.button_hover_bg);
        // the shapes painted once the mouse rests there
        let mut draw = |mouse: egui::Pos2| {
            let mut shapes = vec![];
            for _ in 0..3 {
                let raw = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1500.0, 900.0),
                    )),
                    events: vec![egui::Event::PointerMoved(mouse)],
                    ..Default::default()
                };
                let mut out = ctx.run_ui(raw, |ui| {
                    app.toolbar(ui);
                });
                out.textures_delta.clear();
                shapes = out.shapes;
            }
            shapes
        };
        let lit = |shapes: &[egui::epaint::ClippedShape], at: egui::Pos2| {
            shapes.iter().any(|s| {
                matches!(&s.shape, egui::Shape::Rect(r) if r.fill == hover && r.rect.contains(at))
            })
        };
        let away = draw(egui::pos2(700.0, 800.0));
        let icons: Vec<egui::Pos2> = away
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.visual_bounding_rect().center()),
                _ => None,
            })
            .collect();
        assert!(icons.len() > 5, "{} icons", icons.len());
        for at in icons {
            assert!(!lit(&away, at), "{name}: {at:?} without the mouse");
            assert!(lit(&draw(at), at), "{name}: {at:?} under the mouse");
        }
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn the_toolbar_shows_whether_operations_are_going_on() {
    let d = tmp("toolbar_queue");
    let ctx = egui::Context::default();
    let (mut app, _commands) = app_in(&d, &ctx);
    // the texts at the right end of the toolbar (the icon, and the count if any), and the action clicked there
    let draw = |app: &mut App, click: Option<egui::Pos2>| {
        let (mut texts, mut picked) = (vec![], None);
        for pressed in [true, false] {
            let events = click.into_iter().flat_map(|pos| {
                let button = Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                };
                [Event::PointerMoved(pos), button]
            });
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 700.0),
                )),
                events: events.collect(),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| picked = app.toolbar(ui).or(picked));
            out.textures_delta.clear();
            texts = out
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.pos.x > 900.0 && t.pos.y < 40.0 => Some((
                        t.galley.text().to_string(),
                        t.galley.job.sections[0].format.color,
                        t.visual_bounding_rect().center(),
                    )),
                    _ => None,
                })
                .collect();
        }
        (texts, picked)
    };
    let (idle, _) = draw(&mut app, None);
    assert_eq!(idle.len(), 1, "no count: {idle:?}");
    let (_, picked) = draw(&mut app, Some(idle[0].2));
    assert!(matches!(picked, Some(Action::Operations)));

    copy_with_question(&mut app, &d);
    let (busy, _) = draw(&mut app, None);
    assert_eq!(busy.len(), 2, "{busy:?}");
    assert_eq!(busy[1].0, "1");
    assert_ne!(busy[0].1, idle[0].1, "greyed out only while idle");
    app.queue.cancel_all();
    let _ = std::fs::remove_dir_all(&d);
}

/// Is a row tint painted at `at`?
fn row_is_lit(shapes: &[egui::epaint::ClippedShape], text: egui::Color32, at: egui::Pos2) -> bool {
    let tint = theme::row_hover(text);
    shapes
        .iter()
        .any(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.fill == tint && r.rect.contains(at)))
}

fn mouse_at(pos: egui::Pos2) -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1000.0, 700.0),
        )),
        events: vec![Event::PointerMoved(pos)],
        ..Default::default()
    }
}

#[test]
fn the_file_under_the_mouse_is_highlighted() {
    let d = tmp("row_hover");
    std::fs::write(d.join("a"), "").unwrap();
    let ctx = egui::Context::default();
    let pal = theme::Pal::from(&Theme::default().colors);
    let mut p = Panel {
        tabs: vec![loaded(&d)],
        active: 0,
        view: Default::default(),
        rect: egui::Rect::NOTHING,
    };
    // rows: ".." with the cursor, "a", then nothing
    for (row, want) in [(0.5, true), (1.5, true), (6.5, false)] {
        let mut last = (vec![], egui::Pos2::ZERO);
        for _ in 0..4 {
            let at = p.tabs[0].list_rect.min.max(egui::Pos2::ZERO);
            let at = at + egui::vec2(50.0, row * 20.0);
            let mut out = ctx.run_ui(mouse_at(at), |ui| {
                panel::draw(ui, &mut p, &pal, true, 0, 12.0, 20.0, None, None);
            });
            out.textures_delta.clear();
            last = (out.shapes, at);
        }
        assert_eq!(row_is_lit(&last.0, pal.text, last.1), want, "row {row}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn the_search_result_under_the_mouse_is_highlighted() {
    let d = tmp("search_hover");
    std::fs::write(d.join("found-me.txt"), "a").unwrap();
    let ctx = egui::Context::default();
    ctx.all_styles_mut(|s| s.animation_time = 0.0); // a window fading in changes the colours
    let mut w = search::SearchWin::new(&d, true);
    let (mut mouse, mut lit) = (egui::Pos2::ZERO, false);
    for i in 0..12 {
        if i == 3 {
            wait_while(|| w.running());
        }
        let mut text = egui::Color32::TRANSPARENT;
        let mut raw = mouse_at(mouse);
        if i == 2 {
            raw.events.push(Event::Key {
                key: Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            });
        }
        let mut out = ctx.run_ui(raw, |ui| {
            text = ui.visuals().text_color();
            w.show(ui.ctx(), 14.0, i == 2);
        });
        out.textures_delta.clear();
        lit = row_is_lit(&out.shapes, text, mouse);
        assert!(i > 5 || !lit, "the mouse is not there yet");
        if i >= 5 {
            let row = out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "found-me.txt" => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            });
            mouse = row.expect("the result is listed");
        }
    }
    assert!(lit);
    let _ = std::fs::remove_dir_all(&d);
}

/// The backdrop that keeps clicks from the main window must stay below the dialog.
#[test]
fn the_mouse_works_in_a_dialog() {
    let d = tmp("dialog_mouse");
    let ctx = egui::Context::default();
    let mut w = search::SearchWin::new(&d, true);
    let (mut mouse, mut closed) = (egui::Pos2::ZERO, false);
    for i in 0..10 {
        let mut raw = mouse_at(mouse);
        if i == 6 || i == 7 {
            raw.events.push(Event::PointerButton {
                pos: mouse,
                button: egui::PointerButton::Primary,
                pressed: i == 6,
                modifiers: Default::default(),
            });
        }
        let mut out = ctx.run_ui(raw, |ui| {
            closed |= matches!(w.show(ui.ctx(), 14.0, false), search::Outcome::Close);
        });
        out.textures_delta.clear();
        let close = out.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == "Close" => {
                Some(t.visual_bounding_rect().center())
            }
            _ => None,
        });
        if i == 4 {
            mouse = close.expect("a Close button");
        }
    }
    assert!(closed);
    let _ = std::fs::remove_dir_all(&d);
}

/// F5 with the suggested folder left as it is copies into the other panel's folder, even when the name of that
/// folder cannot be shown exactly.
#[test]
fn copy_goes_to_a_folder_with_an_odd_name() {
    use std::os::unix::ffi::OsStrExt;
    let d = tmp("odd_target");
    let odd = d.join(std::ffi::OsStr::from_bytes(b"to\xff"));
    std::fs::create_dir(&odd).unwrap();
    std::fs::write(d.join("f"), "x").unwrap();
    let ctx = egui::Context::default();
    let (mut app, _tray) = app_in(&d, &ctx);
    app.panels[0].tabs = vec![loaded(&d)];
    app.panels[1].tabs = vec![loaded(&odd)];
    (app.panels[0].active, app.panels[1].active, app.active) = (0, 0, 0);
    at(app.tab(), "f");
    app.action(Action::Copy);
    let Some(Modal::Input { text, kind, .. }) = app.modal.take() else {
        panic!("no copy dialog");
    };
    app.finish_input(kind, text, false);
    let p = app.queue.jobs[0].progress.clone().unwrap();
    wait_while(|| !p.finished.load(Relaxed));
    assert!(odd.join("f").exists());
    assert_eq!(std::fs::read_dir(&d).unwrap().count(), 2, "no new folder");
    let _ = std::fs::remove_dir_all(&d);
}

/// Commands get the file's exact name, also when it is not valid UTF-8.
#[test]
fn commands_get_the_exact_file_name() {
    use std::os::unix::ffi::OsStrExt;
    let os = std::ffi::OsStr::from_bytes;
    let odd = Path::new(os(b"/d/\xff b"));
    assert_eq!(
        launch::tool_argv("vim -R", odd),
        ["vim".as_ref(), "-R".as_ref(), odd.as_os_str()]
    );
    assert_eq!(
        launch::tool_argv("x --f={file} y", odd),
        [os(b"x"), os(b"--f=/d/\xff b"), os(b"y")]
    );
    assert!(launch::tool_argv("", odd).is_empty());
    assert_eq!(launch::sh_quote(os(b"/a-b.c")), "/a-b.c");
    assert_eq!(launch::sh_quote(os(b"")), "''");
    assert_eq!(launch::sh_quote(os(b"it's \xff")), os(b"'it'\\''s \xff'"));
    let cfg = Config {
        terminal_run: ["t", "--in={dir}", "{cmd}"].map(String::from).to_vec(),
        ..Config::default()
    };
    // `{cmd}` in the name of the folder is just a name
    let argv = launch::terminal_run_argv(&cfg, Path::new("/{cmd}"), os(b"run \xff")).unwrap();
    assert_eq!(argv, [os(b"t"), os(b"--in=/{cmd}"), os(b"run \xff")]);
}

/// ".." shows the parent folder scrolled as it was left; a parent not seen before has the row in the middle.
#[test]
fn leaving_a_folder_shows_its_row_in_place() {
    let d = tmp("leave");
    for i in 0..100 {
        std::fs::create_dir_all(d.join(format!("d{i:03}"))).unwrap();
        // its list is longer than the panel too, but shorter than the parent's
        std::fs::create_dir_all(d.join(format!("d060/s{:02}", i % 30))).unwrap();
    }
    let theme = wincom_core::config::Theme::default();
    let pal = theme::Pal::from(&theme.colors);
    let panel_at = |loc: &Path| Panel {
        tabs: vec![loaded(loc)],
        active: 0,
        view: Default::default(),
        rect: egui::Rect::NOTHING,
    };
    let draw = |ctx: &egui::Context, p: &mut Panel| {
        // long enough for any scroll animation to end
        for _ in 0..60 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(600.0, 507.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                panel::draw(ui, p, &pal, true, 1, 12.0, 20.0, None, None);
            });
            out.textures_delta.clear();
        }
    };
    let up = |p: &mut Panel| {
        p.tab()
            .navigate(d.clone().into(), Some("d060".into()), true);
    };

    // in and out again
    let ctx = egui::Context::default();
    let mut p = panel_at(&d);
    draw(&ctx, &mut p);
    at(p.tab(), "d060");
    p.tab().offset = 1000.0;
    p.tab().want_scroll = true;
    draw(&ctx, &mut p);
    assert_eq!(p.tab().offset, 1000.0);
    p.tab().navigate(d.join("d060").into(), None, true);
    load(p.tab());
    draw(&ctx, &mut p);
    assert_eq!(p.tab().offset, 0.0);
    up(&mut p);
    load(p.tab());
    draw(&ctx, &mut p);
    assert_eq!(p.tab().current().unwrap().name, "d060");
    assert_eq!(p.tab().offset, 1000.0);

    // the tab was opened inside the folder; the parent was never shown
    let ctx = egui::Context::default();
    let mut p = panel_at(&d.join("d060"));
    draw(&ctx, &mut p);
    up(&mut p);
    load(p.tab());
    draw(&ctx, &mut p);
    let t = p.tab();
    let middle = t.cursor as f32 * 20.0 + 10.0 - t.offset;
    assert!((middle - t.view_h / 2.0).abs() <= 1.0, "{middle}");
    let _ = std::fs::remove_dir_all(&d);
}

/// A folder opened by a key or a click starts loading after `logic` has run. When the disk is slow, the window
/// must still wake up soon to show it, not at the next once-a-second look.
#[test]
fn a_slow_folder_shows_up_as_soon_as_it_is_read() {
    let d = tmp("slow_folder");
    let ctx = egui::Context::default();
    let (mut app, _commands) = app_in(&d, &ctx);
    for p in &mut app.panels {
        p.tabs = vec![loaded(&d)];
        p.active = 0;
    }
    // one frame as eframe runs it; how long the window then sleeps
    let frame = |app: &mut App, open: bool| {
        let mut frame = eframe::Frame::_new_kittest();
        let mut load = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            eframe::App::logic(app, &ui.ctx().clone(), &mut frame);
            if open {
                load = Some(app.tab().fake_load());
            }
            eframe::App::ui(app, ui, &mut frame);
        });
        out.textures_delta.clear();
        (
            out.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            load,
        )
    };
    let soon = Duration::from_millis(100);
    let end = Instant::now() + Duration::from_secs(10);
    while frame(&mut app, false).0 <= soon {
        assert!(Instant::now() < end, "the idle window never sleeps");
        std::thread::sleep(Duration::from_millis(5));
    }
    let (sleep, _load) = frame(&mut app, true);
    assert!(sleep <= soon, "sleeps {sleep:?} while a folder loads");
    let _ = std::fs::remove_dir_all(&d);
}
