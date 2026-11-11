//! Who is on the other end of a lane connection (lane AUTH's §5.3 design, providers v2 PV-08/PV-09).
//!
//! A plan route (`billing = "plan"`, Sign in with ChatGPT) may be used only by the body process itself, never by a
//! tool or a server it starts: the plan's terms forbid general-purpose API access for other tools. Supervise hands
//! the proxy each body's pid; a connection is the body's when its peer is that process:
//! - **macOS:** the peer's audit token (`LOCAL_PEERTOKEN`), taken by the kernel at `connect()`: the pid and the pid
//!   version. The body's pid version is bound on its first connection accepted after the pid was registered, and
//!   only while the process at that pid still has the start time it had at registration.
//! - **Linux:** `SO_PEERCRED`'s pid and that process's start time (`/proc/<pid>/stat` field 22), which a reused pid
//!   cannot share.
//!
//! A pid reused by another process never matches; a child of the body is another pid.

use std::os::unix::io::AsRawFd;
use std::time::Instant;

/// A connection's peer: its pid and an identity that a reused pid cannot share.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerId {
    pub pid: i32,
    /// macOS: the audit token's pid version. Linux: the process start time, in clock ticks since boot.
    pub version: u64,
    pub accepted: Instant,
}

/// The body a scope serves, as registered by supervise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BodyPeer {
    pub pid: i32,
    /// The process's start time at registration (`None`: it was already gone).
    pub start: Option<u64>,
    /// macOS: the pid version, bound on the body's first connection; Linux: the start time.
    pub version: Option<u64>,
    pub registered: Instant,
}

impl BodyPeer {
    pub fn new(pid: i32) -> BodyPeer {
        let start = start_time(pid);
        BodyPeer { pid, start, version: if cfg!(target_os = "linux") { start } else { None }, registered: Instant::now() }
    }

    /// Whether `peer` is this body. On macOS the first match binds the pid version.
    pub fn admits(&mut self, peer: &PeerId) -> bool {
        if peer.pid != self.pid || self.start.is_none() {
            return false;
        }
        match self.version {
            Some(v) => v == peer.version,
            None => {
                // Bind only a connection made after the pid was registered, while the pid is still the body's.
                if peer.accepted < self.registered || start_time(self.pid) != self.start {
                    return false;
                }
                self.version = Some(peer.version);
                true
            }
        }
    }
}

/// The peer of an accepted lane connection; `None` when the OS does not say.
pub fn peer_of<S: AsRawFd>(s: &S) -> Option<PeerId> {
    let accepted = Instant::now();
    let (pid, version) = sys::peer(s.as_raw_fd())?;
    Some(PeerId { pid, version, accepted })
}

/// The start time of `pid`, `None` when there is no such process.
pub fn start_time(pid: i32) -> Option<u64> {
    sys::start_time(pid)
}

#[cfg(target_os = "macos")]
mod sys {
    /// `(pid, pid version)` from the socket's `LOCAL_PEERTOKEN` audit token (`audit_token_t.val[5]`, `val[7]`).
    pub fn peer(fd: i32) -> Option<(i32, u64)> {
        let mut tok = [0u32; 8];
        let mut len = std::mem::size_of_val(&tok) as libc::socklen_t;
        // SAFETY: `fd` is a live socket owned by the caller; LOCAL_PEERTOKEN writes one 32-byte `audit_token_t` into
        // the buffer of `len` bytes.
        let rc = unsafe { libc::getsockopt(fd, libc::SOL_LOCAL, libc::LOCAL_PEERTOKEN, tok.as_mut_ptr().cast(), &mut len) };
        (rc == 0 && len as usize == std::mem::size_of_val(&tok)).then(|| (tok[5] as i32, tok[7] as u64))
    }

    /// `proc_pidinfo(PROC_PIDTBSDINFO)`'s start time in microseconds.
    pub fn start_time(pid: i32) -> Option<u64> {
        if pid <= 0 {
            return None;
        }
        // SAFETY: an all-zero `proc_bsdinfo` is a valid value.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
        // SAFETY: PROC_PIDTBSDINFO writes at most `size` bytes into `info`.
        let n = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&mut info as *mut libc::proc_bsdinfo).cast(), size) };
        (n == size && info.pbi_pid as i32 == pid).then(|| info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
    }
}

#[cfg(target_os = "linux")]
mod sys {
    /// `(pid, start time)`: `SO_PEERCRED`, then `/proc/<pid>/stat`.
    pub fn peer(fd: i32) -> Option<(i32, u64)> {
        // SAFETY: an all-zero `ucred` is a valid value.
        let mut c: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: SO_PEERCRED writes one `ucred` into the buffer of `len` bytes.
        let rc = unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut c as *mut libc::ucred).cast(), &mut len) };
        if rc != 0 {
            return None;
        }
        Some((c.pid, start_time(c.pid)?))
    }

    /// Field 22 of `/proc/<pid>/stat` (after the parenthesised command name, which may hold spaces).
    pub fn start_time(pid: i32) -> Option<u64> {
        let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        s.rsplit_once(')')?.1.split_whitespace().nth(19)?.parse().ok()
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod sys {
    pub fn peer(_fd: i32) -> Option<(i32, u64)> {
        None
    }
    pub fn start_time(_pid: i32) -> Option<u64> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_peer_and_start_time() {
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        let me = std::process::id() as i32;
        let p = peer_of(&a).unwrap();
        assert_eq!(p.pid, me);
        assert!(start_time(me).is_some());
        assert_eq!(start_time(me), start_time(me), "stable");
        // A body registered before this connection binds it; a later connection from the same process matches.
        let mut b = BodyPeer::new(me);
        let (c, _d) = std::os::unix::net::UnixStream::pair().unwrap();
        let q = peer_of(&c).unwrap();
        assert!(b.admits(&q));
        assert!(b.admits(&peer_of(&c).unwrap()));
        // Another pid, or the same pid with another version, does not.
        assert!(!b.admits(&PeerId { pid: me + 1, ..q }));
        assert!(!b.admits(&PeerId { version: q.version + 1, ..q }));
        // A connection accepted before the registration never binds the version (macOS).
        let mut late = BodyPeer::new(me);
        if late.version.is_none() {
            assert!(!late.admits(&p), "accepted before the body was registered");
        }
        // A pid that is not running is never a body.
        let mut gone = BodyPeer::new(i32::MAX - 7);
        assert!(gone.start.is_none() && !gone.admits(&PeerId { pid: i32::MAX - 7, ..q }));
    }
}
