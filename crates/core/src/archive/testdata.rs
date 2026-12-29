//! Archives made inside the tests: well-formed ones in every format, and deliberately bad ones.
use super::Codec;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

pub fn tmp(n: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("wincom_arc_{}_{}", n, std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

pub fn write_zip(path: &Path, files: &[(&str, &[u8])]) {
    use zip::write::SimpleFileOptions;
    let mut w = zip::ZipWriter::new(File::create(path).unwrap());
    let o = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(0o644);
    for (name, data) in files {
        w.start_file(*name, o).unwrap();
        w.write_all(data).unwrap();
    }
    w.finish().unwrap();
}

/// A ZIP with a folder entry, a symlink and the given files.
pub fn write_zip_with_link(path: &Path, files: &[(&str, &[u8])], link: (&str, &str)) {
    use zip::write::SimpleFileOptions;
    let mut w = zip::ZipWriter::new(File::create(path).unwrap());
    let o = SimpleFileOptions::default();
    w.add_directory("dir/", o.unix_permissions(0o755)).unwrap();
    for (name, data) in files {
        w.start_file(*name, o.unix_permissions(0o4755)).unwrap();
        w.write_all(data).unwrap();
    }
    w.add_symlink(link.0, link.1, o).unwrap();
    w.finish().unwrap();
}

/// Writes the bytes it is given, compressed with `codec`, to the file.
type Compressor = Box<dyn FnOnce(&[u8])>;

fn compressor(codec: Codec, f: File) -> Compressor {
    match codec {
        Codec::Plain => Box::new(move |d: &[u8]| {
            let mut f = f;
            f.write_all(d).unwrap()
        }),
        Codec::Gzip => Box::new(move |d: &[u8]| {
            let mut w = flate2::write::GzEncoder::new(f, flate2::Compression::fast());
            w.write_all(d).unwrap();
            w.finish().unwrap();
        }),
        Codec::Bzip2 => Box::new(move |d: &[u8]| {
            let mut w = bzip2::write::BzEncoder::new(f, bzip2::Compression::fast());
            w.write_all(d).unwrap();
            w.finish().unwrap();
        }),
        Codec::Xz => Box::new(move |d: &[u8]| {
            let mut w =
                lzma_rust2::XzWriter::new(f, lzma_rust2::XzOptions::with_preset(1)).unwrap();
            w.write_all(d).unwrap();
            w.finish().unwrap();
        }),
        Codec::Zstd => Box::new(move |d: &[u8]| {
            let mut f = f;
            f.write_all(&ruzstd::encoding::compress_to_vec(
                d,
                ruzstd::encoding::CompressionLevel::Fastest,
            ))
            .unwrap()
        }),
    }
}

/// One raw tar entry; `kind` is the header type flag (b'0' file, b'5' folder, b'2' symlink, b'1' hard link).
/// The name is written as is (the `tar` crate's builder refuses `..`, which the tests need).
pub struct TarEntry<'a> {
    pub name: &'a [u8],
    pub kind: u8,
    pub data: &'a [u8],
    pub link: &'a [u8],
    pub mode: u32,
    /// size written in the header; `None` = the data length
    pub declared: Option<u64>,
}

impl<'a> TarEntry<'a> {
    pub fn file(name: &'a str, data: &'a [u8]) -> TarEntry<'a> {
        TarEntry {
            name: name.as_bytes(),
            kind: b'0',
            data,
            link: b"",
            mode: 0o644,
            declared: None,
        }
    }
}

fn octal(field: &mut [u8], v: u64) {
    let w = field.len() - 1;
    let s = format!("{v:0w$o}");
    field[..w].copy_from_slice(s.as_bytes());
    field[w] = 0;
}

pub fn tar_bytes(entries: &[TarEntry]) -> Vec<u8> {
    let mut out = vec![];
    for e in entries {
        let mut h = [0u8; 512];
        h[..e.name.len()].copy_from_slice(e.name);
        octal(&mut h[100..108], e.mode as u64);
        octal(&mut h[108..116], 1000);
        octal(&mut h[116..124], 1000);
        let size = e.declared.unwrap_or(e.data.len() as u64);
        if size < 1 << 33 {
            octal(&mut h[124..136], size);
        } else {
            // too big for the digits: binary, marked by the first byte
            h[124] = 0x80;
            h[128..136].copy_from_slice(&size.to_be_bytes());
        }
        octal(&mut h[136..148], 1_700_000_000);
        h[156] = e.kind;
        h[157..157 + e.link.len()].copy_from_slice(e.link);
        h[257..263].copy_from_slice(b"ustar\0");
        h[263..265].copy_from_slice(b"00");
        h[148..156].copy_from_slice(b"        ");
        let sum: u32 = h.iter().map(|&b| b as u32).sum();
        let s = format!("{sum:06o}\0 ");
        h[148..156].copy_from_slice(s.as_bytes());
        out.extend_from_slice(&h);
        out.extend_from_slice(e.data);
        out.resize(out.len().div_ceil(512) * 512, 0);
    }
    out.extend_from_slice(&[0u8; 1024]);
    out
}

pub fn write_raw_tar(path: &Path, codec: Codec, entries: &[TarEntry]) {
    compressor(codec, File::create(path).unwrap())(&tar_bytes(entries));
}

pub fn write_tar(path: &Path, codec: Codec, files: &[(&str, &[u8])]) {
    let entries: Vec<TarEntry> = files.iter().map(|(n, d)| TarEntry::file(n, d)).collect();
    write_raw_tar(path, codec, &entries);
}

/// A solid 7z (all files in one block).
/// A ZIP whose entries are AES-256 encrypted with `pw`.
pub fn write_zip_aes(path: &Path, pw: &str, files: &[(&str, &[u8])]) {
    use zip::write::SimpleFileOptions;
    let mut w = zip::ZipWriter::new(File::create(path).unwrap());
    let o = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .with_aes_encryption(zip::AesMode::Aes256, pw);
    for (name, data) in files {
        w.start_file(*name, o).unwrap();
        w.write_all(data).unwrap();
    }
    w.finish().unwrap();
}

pub fn write_7z(path: &Path, files: &[(&str, &[u8])]) {
    write_7z_with(path, None, false, files)
}

/// A 7z encrypted with `pw` (AES-256); with `header`, the file list is encrypted too.
pub fn write_7z_with(path: &Path, pw: Option<&str>, header: bool, files: &[(&str, &[u8])]) {
    use sevenz_rust2::{
        encoder_options::AesEncoderOptions, ArchiveEntry, ArchiveWriter, EncoderMethod,
        SourceReader,
    };
    let mut w = ArchiveWriter::create(path).unwrap();
    if let Some(pw) = pw {
        w.set_content_methods(vec![
            AesEncoderOptions::new(pw.into()).into(),
            EncoderMethod::LZMA2.into(),
        ]);
    }
    w.set_encrypt_header(header);
    let entries: Vec<ArchiveEntry> = files
        .iter()
        .map(|(n, d)| {
            let mut e = ArchiveEntry::new_file(n);
            e.size = d.len() as u64;
            e
        })
        .collect();
    let readers: Vec<SourceReader<&[u8]>> =
        files.iter().map(|(_, d)| SourceReader::from(*d)).collect();
    w.push_archive_entries(entries, readers).unwrap();
    w.finish().unwrap();
}

/// A RAR 5 archive with stored (uncompressed) entries, written by hand - no tool can create RAR here.
/// A name ending in `/` is a folder.
pub fn write_rar(path: &Path, files: &[(&str, &[u8])]) {
    fn vint(mut n: u64, out: &mut Vec<u8>) {
        loop {
            let b = (n & 0x7f) as u8;
            n >>= 7;
            if n == 0 {
                out.push(b);
                return;
            }
            out.push(b | 0x80);
        }
    }
    fn crc(d: &[u8]) -> u32 {
        let mut h = flate2::Crc::new();
        h.update(d);
        h.sum()
    }
    fn block(body: &[u8], out: &mut Vec<u8>) {
        let mut head = vec![];
        vint(body.len() as u64, &mut head);
        head.extend_from_slice(body);
        out.extend_from_slice(&crc(&head).to_le_bytes());
        out.extend_from_slice(&head);
    }
    let mut out = b"Rar!\x1a\x07\x01\x00".to_vec();
    block(&[1, 0, 0], &mut out); // main header
    for (name, data) in files {
        let dir = name.ends_with('/');
        let name = name.trim_end_matches('/');
        let mut b = vec![];
        vint(2, &mut b); // file header
        vint(if dir { 0 } else { 2 }, &mut b); // data area follows
        if !dir {
            vint(data.len() as u64, &mut b);
        }
        vint(if dir { 0x3 } else { 0x6 }, &mut b); // dir / mtime / crc
        vint(data.len() as u64, &mut b);
        vint(if dir { 0o40755 } else { 0o100644 }, &mut b);
        b.extend_from_slice(&1_765_000_000u32.to_le_bytes());
        if !dir {
            b.extend_from_slice(&crc(data).to_le_bytes());
        }
        vint(0, &mut b); // stored
        vint(1, &mut b); // Unix
        vint(name.len() as u64, &mut b);
        b.extend_from_slice(name.as_bytes());
        block(&b, &mut out);
        if !dir {
            out.extend_from_slice(data);
        }
    }
    block(&[5, 0, 0], &mut out); // end of archive
    std::fs::write(path, out).unwrap();
}
