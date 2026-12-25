//! Single-instance mode: the running wincom listens on a Unix socket; a second launch hands its tabs over and
//! exits. A lock file decides who is first, also when several start at the same moment.
use crate::cli::{Req, Target};
use eframe::egui;
use std::ffi::OsStr;
use std::fs::{self, File, TryLockError};
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, OnceLock};
use std::time::{Duration, Instant};

/// How long to wait for a wincom that is just starting or ending.
const PATIENCE: Duration = Duration::from_secs(3);
const ANSWER: Duration = Duration::from_secs(2);
/// Longest message taken from another launch.
const LONGEST: u64 = 1 << 20;

const SOCKET: &str = "wincom.sock";
const LOCK: &str = "wincom.lock";

#[derive(Debug, PartialEq)]
pub enum Msg {
    Show,
    Open(Req),
}

pub enum Start {
    /// The running wincom took it: exit.
    HandedOver,
    First(Instance),
    /// The folder cannot be used, or the running wincom does not answer: just open a window.
    Alone,
}

/// Being the first. Lasts until the process ends, however it ends.
pub struct Instance {
    lock: File,
    listener: UnixListener,
}

/// A folder that only the user can write to.
pub fn folder() -> PathBuf {
    dirs::runtime_dir().unwrap_or_else(wincom_core::config::config_dir)
}

/// The app is about to end: later launches wait for that instead of handing over to it.
pub fn stop() {
    let _ = fs::remove_file(folder().join(SOCKET));
}

/// Hands `reqs` to the running wincom, or becomes the one that later launches talk to. `hidden` (autostart)
/// without any request leaves a running window as it is.
pub fn start(folder: &Path, reqs: &[Req], hidden: bool) -> Start {
    let msg = encode(reqs, hidden);
    let deadline = Instant::now() + PATIENCE;
    loop {
        if hand_over(&folder.join(SOCKET), &msg).is_ok() {
            return Start::HandedOver;
        }
        match become_first(folder) {
            Ok(Some(i)) => return Start::First(i),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => return Start::Alone,
        }
    }
}

/// `None` when another wincom has the lock.
fn become_first(folder: &Path) -> io::Result<Option<Instance>> {
    fs::create_dir_all(folder)?;
    let lock = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(folder.join(LOCK))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(None),
        Err(TryLockError::Error(e)) => return Err(e),
    }
    // left by a crashed instance: we have the lock, so nobody is using it
    let socket = folder.join(SOCKET);
    match fs::remove_file(&socket) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let listener = UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    Ok(Some(Instance { lock, listener }))
}

/// Each request is a letter for the panel and the path, ended by a zero byte, which no path can contain.
fn encode(reqs: &[Req], hidden: bool) -> Vec<u8> {
    if reqs.is_empty() {
        return if hidden { vec![] } else { b"s\0".to_vec() };
    }
    let mut out = vec![];
    for r in reqs {
        out.push(match r.target {
            Target::Active => b'a',
            Target::Left => b'l',
            Target::Right => b'r',
        });
        out.extend(r.path.as_os_str().as_bytes());
        out.push(0);
    }
    out
}

fn decode(item: &[u8]) -> Option<Msg> {
    let (kind, path) = item.split_first()?;
    let target = match kind {
        b's' => return Some(Msg::Show),
        b'a' => Target::Active,
        b'l' => Target::Left,
        b'r' => Target::Right,
        _ => return None,
    };
    let path = PathBuf::from(OsStr::from_bytes(path));
    Some(Msg::Open(Req { target, path }))
}

fn hand_over(socket: &Path, msg: &[u8]) -> io::Result<()> {
    let mut s = UnixStream::connect(socket)?;
    s.set_read_timeout(Some(ANSWER))?;
    s.set_write_timeout(Some(ANSWER))?;
    s.write_all(msg)?;
    s.shutdown(Shutdown::Write)?;
    // without an answer the other one may be about to end
    s.read_exact(&mut [0])
}

fn receive(mut s: UnixStream, tx: &mpsc::Sender<Msg>) -> io::Result<()> {
    s.set_read_timeout(Some(ANSWER))?;
    s.set_write_timeout(Some(ANSWER))?;
    let mut data = vec![];
    (&s).take(LONGEST).read_to_end(&mut data)?;
    for m in data.split(|&b| b == 0).filter_map(decode) {
        tx.send(m).map_err(io::Error::other)?;
    }
    s.write_all(&[1])
}

impl Instance {
    /// Answers later launches from now on, even before the window exists; `ctx` is set once it does.
    pub fn listen(self, ctx: Arc<OnceLock<egui::Context>>) -> mpsc::Receiver<Msg> {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let Instance { lock, listener } = self;
            for s in listener.incoming().flatten() {
                if receive(s, &tx).is_ok() {
                    if let Some(c) = ctx.get() {
                        c.request_repaint();
                    }
                }
            }
            drop(lock);
        });
        rx
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(n: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wincom_ipc_{n}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }
    fn first(d: &Path) -> mpsc::Receiver<Msg> {
        match start(d, &[], false) {
            Start::First(i) => i.listen(Arc::default()),
            _ => panic!("nothing else is running"),
        }
    }

    #[test]
    fn later_launches_hand_over_what_they_were_asked_to_do() {
        let d = tmp("hand");
        let rx = first(&d);
        let req = |target, path: &[u8]| Req {
            target,
            path: OsStr::from_bytes(path).into(),
        };
        let reqs = [
            req(Target::Left, b"/a b/c"),
            req(Target::Right, b"/line\nbreak"),
            req(Target::Active, b"/x\xff"),
        ];
        assert!(matches!(start(&d, &reqs, true), Start::HandedOver));
        let got: Vec<_> = rx.try_iter().collect();
        assert_eq!(got, reqs.map(Msg::Open));
        assert!(matches!(start(&d, &[], false), Start::HandedOver));
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [Msg::Show]);
        // autostart does not bring up a window that is already running
        assert!(matches!(start(&d, &[], true), Start::HandedOver));
        assert_eq!(rx.try_iter().count(), 0);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn the_socket_of_a_crashed_instance_is_replaced() {
        let d = tmp("stale");
        drop(UnixListener::bind(d.join(SOCKET)).unwrap());
        first(&d);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn only_one_of_many_simultaneous_starts_is_first() {
        let d = tmp("race");
        let together = std::sync::Barrier::new(8);
        let running: Vec<_> = std::thread::scope(|s| {
            let go = || {
                together.wait();
                match start(&d, &[], false) {
                    // without the receiver it would count as ending
                    Start::First(i) => Some(i.listen(Arc::default())),
                    Start::HandedOver => None,
                    Start::Alone => panic!("gave up"),
                }
            };
            let all: Vec<_> = (0..8).map(|_| s.spawn(go)).collect();
            all.into_iter().filter_map(|t| t.join().unwrap()).collect()
        });
        assert_eq!(running.len(), 1);
        assert_eq!(running[0].try_iter().count(), 7);
        let _ = fs::remove_dir_all(&d);
    }
}
