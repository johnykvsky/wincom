//! Behaviour on case-insensitive, link-less filesystems (USB sticks). These tests need a mounted, writable
//! FAT and/or exFAT folder: set `WINCOM_TEST_FAT=/path/on/vfat` and/or `WINCOM_TEST_EXFAT=/path/on/exfat`
//! (CI does this with loop-mounted images). Without them the tests skip.
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;
use wincom_core::{fsx, ops, rename};

/// (filesystem name, a fresh empty folder on it) for every configured filesystem.
fn roots(test: &str) -> Vec<(&'static str, PathBuf)> {
    let mut v = vec![];
    for (fs_name, var) in [("vfat", "WINCOM_TEST_FAT"), ("exfat", "WINCOM_TEST_EXFAT")] {
        if let Some(base) = std::env::var_os(var).filter(|s| !s.is_empty()) {
            let d = PathBuf::from(base).join(format!("{test}_{}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            v.push((fs_name, d));
        }
    }
    if v.is_empty() {
        eprintln!("{test}: skipped (set WINCOM_TEST_FAT / WINCOM_TEST_EXFAT to run)");
    }
    v
}

fn names(d: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

fn wait(p: &ops::Progress) {
    while !p.finished.load(Relaxed) {
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn detects_case_insensitivity() {
    for (fs_name, d) in roots("ci") {
        fs::write(d.join("abc.txt"), "").unwrap();
        assert_eq!(
            fsx::case_insensitive_with(&d, "abc.txt"),
            Some(true),
            "{fs_name}"
        );
        let _ = fs::remove_dir_all(&d);
    }
}

/// Two new names that differ only by case would be one file: the second rename must not overwrite the first.
#[test]
fn multi_rename_flags_case_duplicates() {
    for (fs_name, d) in roots("mrdup") {
        fs::write(d.join("a1.txt"), "1").unwrap();
        fs::write(d.join("b2.txt"), "2").unwrap();
        let olds: Vec<OsString> = vec!["a1.txt".into(), "b2.txt".into()];
        let probs = rename::check(&d, &olds, &["x.txt".into(), "X.TXT".into()]);
        assert!(probs.iter().all(|p| p.is_some()), "{fs_name}: {probs:?}");
        // and even when applied regardless, nothing is lost
        let errs = rename::apply(
            &d,
            &[
                ("a1.txt".into(), "x.txt".into()),
                ("b2.txt".into(), "X.TXT".into()),
            ],
        );
        assert_eq!(errs.len(), 1, "{fs_name}: {errs:?}");
        assert_eq!(
            fs::read_dir(&d).unwrap().count(),
            2,
            "{fs_name}: both files survive"
        );
        let _ = fs::remove_dir_all(&d);
    }
}

#[test]
fn case_only_renames_work() {
    for (fs_name, d) in roots("caseonly") {
        fs::write(d.join("Photo.JPG"), "p").unwrap();
        fs::write(d.join("Other.txt"), "o").unwrap();
        // multi-rename (lower case)
        let olds: Vec<OsString> = vec!["Photo.JPG".into()];
        assert_eq!(
            rename::check(&d, &olds, &["photo.jpg".into()]),
            [None],
            "{fs_name}"
        );
        assert!(rename::apply(&d, &[("Photo.JPG".into(), "photo.jpg".into())]).is_empty());
        assert_eq!(names(&d), ["Other.txt", "photo.jpg"], "{fs_name}");
        // F2
        rename::rename_one(&d.join("photo.jpg"), &d.join("PHOTO.jpg")).unwrap();
        assert_eq!(names(&d), ["Other.txt", "PHOTO.jpg"], "{fs_name}");
        // F2 onto a case variant of a *different* file is refused
        assert!(rename::rename_one(&d.join("PHOTO.jpg"), &d.join("other.TXT")).is_err());
        assert_eq!(
            fs::read_to_string(d.join("Other.txt")).unwrap(),
            "o",
            "{fs_name}"
        );
        let _ = fs::remove_dir_all(&d);
    }
}

#[test]
fn noreplace_respects_case_variants() {
    for (fs_name, d) in roots("noreplace") {
        fs::write(d.join("a.txt"), "A").unwrap();
        fs::write(d.join("b.txt"), "B").unwrap();
        let e = fsx::rename_noreplace(&d.join("b.txt"), &d.join("A.TXT")).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists, "{fs_name}");
        assert_eq!(
            fs::read_to_string(d.join("a.txt")).unwrap(),
            "A",
            "{fs_name}"
        );
        let _ = fs::remove_dir_all(&d);
    }
}

/// Copying "A.TXT" next to an existing "a.txt" is a conflict (one file on this filesystem), not an overwrite.
#[test]
fn copy_conflict_with_case_variant() {
    for (fs_name, d) in roots("copyci") {
        let src = std::env::temp_dir().join(format!("wincom_fatsrc_{}", std::process::id()));
        let _ = fs::remove_dir_all(&src);
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("A.TXT"), "new").unwrap();
        fs::write(d.join("a.txt"), "old").unwrap();
        let p = ops::spawn(
            ops::OpKind::Copy,
            vec![src.join("A.TXT")],
            Some(d.clone()),
            ops::Policy::Skip,
        );
        wait(&p);
        assert_eq!(p.skipped.load(Relaxed), 1, "{fs_name}");
        assert_eq!(
            fs::read_to_string(d.join("a.txt")).unwrap(),
            "old",
            "{fs_name}"
        );
        // a normal copy works (permission bits FAT cannot store are not an error)
        fs::write(src.join("plain.bin"), "x").unwrap();
        let p = ops::spawn(
            ops::OpKind::Copy,
            vec![src.join("plain.bin")],
            Some(d.clone()),
            ops::Policy::Skip,
        );
        wait(&p);
        assert!(
            p.errors.lock().unwrap().is_empty(),
            "{fs_name}: {:?}",
            p.errors.lock().unwrap()
        );
        assert_eq!(fs::read_to_string(d.join("plain.bin")).unwrap(), "x");
        let _ = fs::remove_dir_all(&src);
        let _ = fs::remove_dir_all(&d);
    }
}

/// FAT stores at most 4 GiB - 1 per file: a bigger file is refused before anything is written.
/// The CI image is far smaller than the file, so this also checks that "too big" wins over "not enough space".
#[test]
fn fat_refuses_files_over_4gib() {
    for (fs_name, d) in roots("big") {
        if fs_name != "vfat" {
            assert_eq!(fsx::max_file_size(&d), None, "{fs_name} has no such limit");
            let _ = fs::remove_dir_all(&d);
            continue;
        }
        assert_eq!(fsx::max_file_size(&d), Some(u32::MAX as u64));
        let src = std::env::temp_dir().join(format!("wincom_big_{}", std::process::id()));
        fs::File::create(&src)
            .unwrap()
            .set_len((4u64 << 30) + 1)
            .unwrap(); // sparse
        let p = ops::spawn(
            ops::OpKind::Copy,
            vec![src.clone()],
            Some(d.clone()),
            ops::Policy::Skip,
        );
        wait(&p);
        let errs = p.errors.lock().unwrap().clone();
        assert!(errs.len() == 1 && errs[0].contains("too big"), "{errs:?}");
        assert!(names(&d).is_empty(), "nothing written");
        let _ = fs::remove_file(&src);
        let _ = fs::remove_dir_all(&d);
    }
}

/// The list of characters is the drive's own: what is called bad is refused by it, the rest works.
#[test]
fn knows_which_names_cannot_be_stored() {
    for (fs_name, d) in roots("dosnames") {
        assert!(fsx::has_dos_names(&d), "{fs_name}");
        for b in (1..=126u8).filter(|b| *b != b'/') {
            let name = format!("a{}b", b as char);
            let stored = fs::write(d.join(&name), "").is_ok();
            assert_eq!(
                stored,
                !fsx::bad_dos_name(name.as_ref()),
                "{fs_name}: {name:?}"
            );
        }
        let _ = fs::remove_dir_all(&d);
    }
}
