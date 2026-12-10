//! One-line description of a file's type for the status bar: magic bytes first, then the extension.
use std::io::Read;
use std::os::unix::fs::FileTypeExt;
use std::path::Path;

const MAGIC: &[(&[u8], &str)] = &[
    (b"\x89PNG\r\n\x1a\n", "PNG image"),
    (b"\xFF\xD8\xFF", "JPEG image"),
    (b"GIF8", "GIF image"),
    (b"%PDF", "PDF document"),
    (b"PK\x03\x04", "ZIP archive"),
    (b"\x1F\x8B", "gzip compressed data"),
    (b"BZh", "bzip2 compressed data"),
    (b"\xFD7zXZ\x00", "xz compressed data"),
    (b"\x28\xB5\x2F\xFD", "Zstandard compressed data"),
    (b"7z\xBC\xAF\x27\x1C", "7-Zip archive"),
    (b"Rar!", "RAR archive"),
    (b"SQLite format 3\x00", "SQLite database"),
    (b"OggS", "Ogg media"),
    (b"fLaC", "FLAC audio"),
    (b"ID3", "MP3 audio"),
    (b"\x1A\x45\xDF\xA3", "Matroska / WebM video"),
    (b"!<arch>\n", "ar archive (e.g. .deb)"),
    (b"\xED\xAB\xEE\xDB", "RPM package"),
    (b"\x00asm", "WebAssembly module"),
    (b"\xCA\xFE\xBA\xBE", "Java class"),
    (b"OTTO", "OpenType font"),
    (b"wOFF", "WOFF font"),
    (b"wOF2", "WOFF2 font"),
    (b"%!PS", "PostScript document"),
];

const EXT: &[(&str, &str)] = &[
    ("rs", "Rust source"),
    ("py", "Python source"),
    ("c", "C source"),
    ("h", "C header"),
    ("cpp", "C++ source"),
    ("hpp", "C++ header"),
    ("js", "JavaScript"),
    ("ts", "TypeScript"),
    ("go", "Go source"),
    ("java", "Java source"),
    ("sh", "Shell script"),
    ("lua", "Lua source"),
    ("json", "JSON"),
    ("toml", "TOML"),
    ("yml", "YAML"),
    ("yaml", "YAML"),
    ("xml", "XML"),
    ("html", "HTML"),
    ("htm", "HTML"),
    ("css", "CSS"),
    ("md", "Markdown"),
    ("txt", "Plain text"),
    ("csv", "CSV"),
    ("log", "Log file"),
    ("ini", "INI file"),
    ("svg", "SVG image"),
    ("desktop", "Desktop entry"),
    ("service", "systemd unit"),
    ("conf", "Config file"),
    ("tex", "TeX source"),
];

pub fn describe(path: &Path) -> String {
    let Ok(md) = std::fs::symlink_metadata(path) else {
        return String::new();
    };
    let ft = md.file_type();
    if ft.is_symlink() {
        let target = std::fs::read_link(path)
            .map(|t| t.display().to_string())
            .unwrap_or_default();
        return if path.exists() {
            format!("Symbolic link to {target}")
        } else {
            format!("Broken symbolic link to {target}")
        };
    }
    if ft.is_dir() {
        return "Directory".into();
    }
    if ft.is_fifo() {
        return "Named pipe (FIFO)".into();
    }
    if ft.is_socket() {
        return "Socket".into();
    }
    if ft.is_char_device() {
        return "Character device".into();
    }
    if ft.is_block_device() {
        return "Block device".into();
    }
    if md.len() == 0 {
        return "Empty file".into();
    }
    let mut buf = vec![0u8; 8192];
    let n = std::fs::File::open(path)
        .and_then(|mut f| f.read(&mut buf))
        .unwrap_or(0);
    buf.truncate(n);
    classify(
        &buf,
        path.extension().and_then(|e| e.to_str()).unwrap_or(""),
    )
}

fn classify(b: &[u8], ext: &str) -> String {
    let ext = ext.to_ascii_lowercase();
    if b.starts_with(b"\x7FELF") && b.len() > 17 {
        let kind = match u16::from_le_bytes([b[16], b[17]]) {
            1 => "object file",
            2 => "executable",
            3 => "executable / shared object",
            4 => "core dump",
            _ => "file",
        };
        return format!("ELF {kind}");
    }
    if b.starts_with(b"#!") {
        let line = b.split(|&c| c == b'\n').next().unwrap_or(b"");
        let interp = String::from_utf8_lossy(&line[2..])
            .split_whitespace()
            .map(|w| w.rsplit('/').next().unwrap_or(w).to_string())
            .collect::<Vec<_>>();
        let name = if interp.first().map(|s| s.as_str()) == Some("env") {
            interp.get(1)
        } else {
            interp.first()
        };
        return format!("Script ({})", name.map(|s| s.as_str()).unwrap_or("?"));
    }
    if b.starts_with(b"MZ") {
        return "DOS/Windows executable".into();
    }
    if b.starts_with(b"RIFF") && b.len() > 11 {
        return match &b[8..12] {
            b"WEBP" => "WebP image",
            b"WAVE" => "WAV audio",
            b"AVI " => "AVI video",
            _ => "RIFF container",
        }
        .into();
    }
    if b.len() > 11 && &b[4..8] == b"ftyp" {
        return "MP4 / QuickTime media".into();
    }
    if b.len() > 262 && &b[257..262] == b"ustar" {
        return "tar archive".into();
    }
    if b.starts_with(b"BM") && b.len() > 14 && ext == "bmp" {
        return "BMP image".into();
    }
    if b.starts_with(&[0, 1, 0, 0]) && matches!(ext.as_str(), "ttf" | "otf") {
        return "TrueType font".into();
    }
    for (sig, name) in MAGIC {
        if b.starts_with(sig) {
            // ZIP-based formats are told apart by extension
            if *name == "ZIP archive" {
                let k = match ext.as_str() {
                    "docx" | "xlsx" | "pptx" => Some("Office document (ZIP)"),
                    "odt" | "ods" | "odp" => Some("OpenDocument (ZIP)"),
                    "jar" => Some("Java archive (ZIP)"),
                    "apk" => Some("Android package (ZIP)"),
                    "epub" => Some("EPUB book (ZIP)"),
                    _ => None,
                };
                if let Some(k) = k {
                    return k.into();
                }
            }
            return (*name).into();
        }
    }
    // text or binary
    let enc = if b.starts_with(&[0xFF, 0xFE]) {
        Some("UTF-16 LE")
    } else if b.starts_with(&[0xFE, 0xFF]) {
        Some("UTF-16 BE")
    } else if b.contains(&0) {
        None
    } else {
        match std::str::from_utf8(b) {
            Ok(s) => Some(if s.is_ascii() { "ASCII" } else { "UTF-8" }),
            Err(e) if e.error_len().is_none() => Some("UTF-8"), // cut in the middle of a character
            Err(_) => Some("8-bit text"),
        }
    };
    let kind = EXT.iter().find(|(e, _)| *e == ext).map(|(_, k)| *k);
    match (enc, kind) {
        (Some(e), Some(k)) => format!("{k} ({e} text)"),
        (Some(e), None) => format!("Text ({e})"),
        (None, Some(k)) => format!("{k} (binary data)"),
        (None, None) => "Binary data".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn classify_samples() {
        assert_eq!(classify(b"\x89PNG\r\n\x1a\nrest", "png"), "PNG image");
        assert_eq!(classify(b"PK\x03\x04", "docx"), "Office document (ZIP)");
        assert_eq!(classify(b"PK\x03\x04", "zip"), "ZIP archive");
        assert_eq!(
            classify(b"#!/usr/bin/env python3\nprint(1)", "py"),
            "Script (python3)"
        );
        assert_eq!(classify(b"#!/bin/bash\n", ""), "Script (bash)");
        let mut elf = b"\x7FELF".to_vec();
        elf.extend([0; 12]);
        elf.extend([3, 0]);
        assert_eq!(classify(&elf, ""), "ELF executable / shared object");
        assert_eq!(classify(b"fn main() {}", "rs"), "Rust source (ASCII text)");
        assert_eq!(
            classify("zażółć".as_bytes(), "txt"),
            "Plain text (UTF-8 text)"
        );
        assert_eq!(classify(&[1, 2, 0, 3], ""), "Binary data");
        assert_eq!(classify(&[0x7a, 0xe0, 0xf3, 0x20], ""), "Text (8-bit text)");
    }
    #[test]
    fn describe_real_paths() {
        let d = std::env::temp_dir().join(format!("wc_ft_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("e"), "").unwrap();
        std::os::unix::fs::symlink("/nonexistent", d.join("l")).unwrap();
        assert_eq!(describe(&d), "Directory");
        assert_eq!(describe(&d.join("e")), "Empty file");
        assert!(describe(&d.join("l")).starts_with("Broken symbolic link"));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
