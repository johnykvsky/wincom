//! Single-instance mode: the running wincom listens on a Unix socket; a second launch hands its tabs over and exits.
use crate::cli::{Req, Target};
use eframe::egui;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

pub enum Msg {
    Show,
    Open(Req),
}

pub fn socket_path() -> PathBuf {
    dirs::runtime_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("wincom.sock")
}

fn encode(reqs: &[Req]) -> String {
    if reqs.is_empty() {
        return "SHOW\n".into();
    }
    reqs.iter()
        .filter(|r| !r.path.to_string_lossy().contains('\n'))
        .map(|r| {
            let t = match r.target {
                Target::Active => 'a',
                Target::Left => 'l',
                Target::Right => 'r',
            };
            format!("TAB\t{t}\t{}\n", r.path.display())
        })
        .collect()
}

fn decode(line: &str) -> Option<Msg> {
    if line == "SHOW" {
        return Some(Msg::Show);
    }
    let mut f = line.splitn(3, '\t');
    if f.next()? != "TAB" {
        return None;
    }
    let target = match f.next()? {
        "a" => Target::Active,
        "l" => Target::Left,
        "r" => Target::Right,
        _ => return None,
    };
    Some(Msg::Open(Req {
        target,
        path: PathBuf::from(f.next()?),
    }))
}

/// Is another instance listening?
pub fn running() -> bool {
    UnixStream::connect(socket_path()).is_ok()
}

/// Hands the request to an already running instance. Returns true if one took it.
pub fn send(reqs: &[Req]) -> bool {
    let Ok(mut s) = UnixStream::connect(socket_path()) else {
        return false;
    };
    let _ = s.set_write_timeout(Some(Duration::from_secs(2)));
    s.write_all(encode(reqs).as_bytes())
        .and_then(|_| s.flush())
        .is_ok()
}

/// Starts listening for later launches. `None` if another instance already owns the socket or it cannot be created.
pub fn serve(ctx: egui::Context) -> Option<mpsc::Receiver<Msg>> {
    let path = socket_path();
    if path.exists() {
        if UnixStream::connect(&path).is_ok() {
            return None;
        } // somebody else is serving
        let _ = std::fs::remove_file(&path); // stale socket of a crashed instance
    }
    let listener = UnixListener::bind(&path).ok()?;
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
            for line in BufReader::new(conn).lines().map_while(Result::ok) {
                if let Some(m) = decode(&line) {
                    let _ = tx.send(m);
                    ctx.request_repaint();
                }
            }
        }
    });
    Some(rx)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wire_format_roundtrip() {
        let reqs = vec![
            Req {
                target: Target::Left,
                path: "/a b/c".into(),
            },
            Req {
                target: Target::Active,
                path: "/x".into(),
            },
        ];
        let text = encode(&reqs);
        let got: Vec<_> = text.lines().filter_map(decode).collect();
        assert!(
            matches!(&got[0], Msg::Open(r) if *r == reqs[0])
                && matches!(&got[1], Msg::Open(r) if *r == reqs[1])
        );
        assert!(matches!(decode(encode(&[]).trim()), Some(Msg::Show)));
        assert!(decode("garbage").is_none());
    }
}
