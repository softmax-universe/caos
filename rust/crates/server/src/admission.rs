//! What the accept loop lets in: how many requests are served at once, how big
//! a body may be, and how long a dead peer may hold a connection.
//!
//! Every request is served on a thread of its own (see `main`), and those
//! threads carry an evaluator's 64 MiB stack. Unbounded, a burst of
//! connections — a fleet of runners reconnecting, a client fanning out, anyone
//! with `curl` in a loop — spawned threads until `pthread_create` failed, and
//! the `.expect` on that failure panicked the ACCEPT LOOP: the server stopped
//! answering anything. Here the count is bounded and the overflow is answered
//! `503` at once, so a saturated server says so and recovers instead of
//! falling over.
//!
//! Env knobs (each read once at startup):
//! - `CAOS_MAX_CONNECTIONS` — requests served at once (default
//!   [`DEFAULT_MAX_CONNECTIONS`]). Generous because a runner's `/runner/poll`
//!   and a client's `/wait` PARK for their whole timeout while holding one.
//! - `CAOS_MAX_BODY_BYTES` — a control request's body (default
//!   [`DEFAULT_MAX_BODY_BYTES`]).
//! - `CAOS_MAX_UPLOAD_BYTES` — a bulk upload's body: a git smart-HTTP push or
//!   a `POST /object` (default [`DEFAULT_MAX_UPLOAD_BYTES`]).
//! - `CAOS_TCP_IDLE_TIMEOUT_SECS` — how long a connection's peer may be
//!   unreachable before the kernel drops it (default
//!   [`DEFAULT_TCP_IDLE_TIMEOUT_SECS`]); see [`configure_listener`].

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use tiny_http::Method;

use crate::HttpError;

/// Requests served at once, unless `CAOS_MAX_CONNECTIONS` says otherwise.
pub(crate) const DEFAULT_MAX_CONNECTIONS: usize = 1024;

/// A control request's body: JSON, a form of expression params, a runner's
/// result. The largest legitimate one is a `/eval/` or `/start/` POST that
/// carries an arg too big for a URL — kilobytes in practice.
pub(crate) const DEFAULT_MAX_BODY_BYTES: u64 = 64 * 1024 * 1024;

/// A bulk upload's body. Content does travel here: a pushed stack image is
/// ~220 MB, and a client's first push of a repository can be far larger.
pub(crate) const DEFAULT_MAX_UPLOAD_BYTES: u64 = 16 * 1024 * 1024 * 1024;

/// How long the kernel waits on an unreachable peer before it drops the
/// connection (and so frees the request thread blocked on it).
pub(crate) const DEFAULT_TCP_IDLE_TIMEOUT_SECS: u64 = 120;

fn env_number<T: std::str::FromStr + PartialOrd + Default>(key: &str, default: T) -> T {
    match std::env::var(key) {
        Ok(text) => match text.trim().parse::<T>() {
            Ok(n) if n > T::default() => n,
            _ => {
                eprintln!("warning: ignoring {key}={text:?}: not a positive number");
                default
            }
        },
        Err(_) => default,
    }
}

/// The limits in force, read from the environment once at startup.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub max_connections: usize,
    pub max_body_bytes: u64,
    pub max_upload_bytes: u64,
    pub tcp_idle_timeout_secs: u64,
}

impl Limits {
    pub(crate) fn from_env() -> Self {
        Limits {
            max_connections: env_number("CAOS_MAX_CONNECTIONS", DEFAULT_MAX_CONNECTIONS),
            max_body_bytes: env_number("CAOS_MAX_BODY_BYTES", DEFAULT_MAX_BODY_BYTES),
            max_upload_bytes: env_number("CAOS_MAX_UPLOAD_BYTES", DEFAULT_MAX_UPLOAD_BYTES),
            tcp_idle_timeout_secs: env_number(
                "CAOS_TCP_IDLE_TIMEOUT_SECS",
                DEFAULT_TCP_IDLE_TIMEOUT_SECS,
            ),
        }
    }
}

/// The process's [`Limits`], read from the environment on first use.
pub(crate) fn limits() -> &'static Limits {
    static LIMITS: std::sync::OnceLock<Limits> = std::sync::OnceLock::new();
    LIMITS.get_or_init(Limits::from_env)
}

/// A counting semaphore that never blocks: a request is admitted if a slot is
/// free and REFUSED otherwise. Refusing is the point — the accept loop must
/// keep accepting, so it cannot wait for a slot, and a queue in front of it
/// would only defer the same overflow.
pub(crate) struct Admission {
    active: AtomicUsize,
    max: usize,
}

/// One admitted request's slot, given back when it drops — on every path out
/// of the request's thread, a panic included.
pub(crate) struct Permit(Arc<Admission>);

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Admission {
    pub(crate) fn new(max: usize) -> Arc<Self> {
        Arc::new(Admission {
            active: AtomicUsize::new(0),
            max: max.max(1),
        })
    }

    /// A slot, or `None` when all `max` are taken.
    pub(crate) fn try_admit(self: &Arc<Self>) -> Option<Permit> {
        let mut current = self.active.load(Ordering::Acquire);
        loop {
            if current >= self.max {
                return None;
            }
            match self.active.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(Permit(Arc::clone(self))),
                Err(seen) => current = seen,
            }
        }
    }

    pub(crate) fn active(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }
}

/// Which body cap a request is held to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum BodyClass {
    /// Small structured bodies: [`Limits::max_body_bytes`].
    Control,
    /// Content: [`Limits::max_upload_bytes`].
    Upload,
}

/// The class of `method path`. Uploads are the two endpoints that carry
/// content: git smart-HTTP (a `git push` to the `caos` remote, which is how
/// every tree and image reaches the store) and `POST /object`. Everything else
/// takes a small structured body — `/git/push` and `/git/import` are a 16 KiB
/// JSON request (`remote_git::input`), and `/secrets/push` a signed list.
pub(crate) fn body_class(method: &Method, path: &str) -> BodyClass {
    if crate::git::is_git_path(path) {
        return BodyClass::Upload;
    }
    match (method, path) {
        (Method::Post, "/object" | "/object/") => BodyClass::Upload,
        _ => BodyClass::Control,
    }
}

impl Limits {
    pub(crate) fn body_cap(&self, class: BodyClass) -> u64 {
        match class {
            BodyClass::Control => self.max_body_bytes,
            BodyClass::Upload => self.max_upload_bytes,
        }
    }
}

/// Refuse a body whose DECLARED length (`Content-Length`) is over `cap`, before
/// any of it is read. A chunked body declares none; [`read_capped`] bounds that
/// as it is read.
pub(crate) fn check_declared_length(declared: Option<usize>, cap: u64) -> Result<(), HttpError> {
    match declared {
        Some(length) if length as u64 > cap => Err(too_large(cap)),
        _ => Ok(()),
    }
}

fn too_large(cap: u64) -> HttpError {
    HttpError::new(
        413,
        format!("request body is larger than this server accepts ({cap} bytes)"),
    )
}

/// Read a whole body, refusing it with `413` once it passes `cap` bytes.
pub(crate) fn read_capped(reader: impl std::io::Read, cap: u64) -> Result<Vec<u8>, HttpError> {
    use std::io::Read;
    let mut body = Vec::new();
    reader.take(cap.saturating_add(1)).read_to_end(&mut body)?;
    if body.len() as u64 > cap {
        return Err(too_large(cap));
    }
    Ok(body)
}

/// Set the keepalive and unacknowledged-data timeouts on the LISTENING socket;
/// Linux copies them onto every socket it accepts.
///
/// tiny_http owns the accepted sockets and exposes none of them, so this is the
/// one place a timeout can be attached. It bounds the case that leaks a request
/// thread for good: a peer that vanished (crashed, partitioned, NAT entry
/// expired) mid-request, which otherwise leaves a blocked `read` or `write`
/// waiting forever. A per-read `SO_RCVTIMEO` would bound a live-but-slow peer
/// too, but it cannot be set here: on a listener it also bounds `accept`, and
/// tiny_http's accept thread EXITS on the first accept error — it would stop
/// the server after one idle stretch. A slow-but-alive client is bounded
/// instead by the admission count, which keeps it from taking the server.
#[cfg(target_os = "linux")]
pub(crate) fn configure_listener(
    listener: &std::net::TcpListener,
    idle_secs: u64,
) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    const SOL_SOCKET: i32 = 1;
    const SO_KEEPALIVE: i32 = 9;
    const IPPROTO_TCP: i32 = 6;
    const TCP_KEEPIDLE: i32 = 4;
    const TCP_KEEPINTVL: i32 = 5;
    const TCP_KEEPCNT: i32 = 6;
    const TCP_USER_TIMEOUT: i32 = 18;
    extern "C" {
        fn setsockopt(
            fd: std::ffi::c_int,
            level: std::ffi::c_int,
            name: std::ffi::c_int,
            value: *const std::ffi::c_void,
            len: u32,
        ) -> std::ffi::c_int;
    }
    let fd = listener.as_raw_fd();
    let set = |level: i32, name: i32, value: i32| -> std::io::Result<()> {
        // SAFETY: `value` outlives the call and its size is passed with it.
        let rc = unsafe {
            setsockopt(
                fd,
                level,
                name,
                &value as *const i32 as *const std::ffi::c_void,
                std::mem::size_of::<i32>() as u32,
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    };
    let idle = idle_secs.clamp(1, i32::MAX as u64 / 1000) as i32;
    // Probe after `idle/2` of silence, every `idle/8`, giving up after 4: a dead
    // peer is noticed within about `idle`. A live one answers probes, so a
    // long-poll that writes nothing for minutes is never cut.
    set(SOL_SOCKET, SO_KEEPALIVE, 1)?;
    set(IPPROTO_TCP, TCP_KEEPIDLE, (idle / 2).max(1))?;
    set(IPPROTO_TCP, TCP_KEEPINTVL, (idle / 8).max(1))?;
    set(IPPROTO_TCP, TCP_KEEPCNT, 4)?;
    // Data written and never acknowledged for this long fails the write, so a
    // response to a peer that vanished does not block its thread forever.
    set(IPPROTO_TCP, TCP_USER_TIMEOUT, idle * 1000)?;
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn configure_listener(
    _listener: &std::net::TcpListener,
    _idle_secs: u64,
) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Saturated, the admission helper refuses (the accept loop answers that
    /// with `503`); a slot given back is usable again.
    #[test]
    fn a_full_admission_refuses_until_a_slot_is_released() {
        let admission = Admission::new(2);
        let first = admission.try_admit().expect("first slot");
        let second = admission.try_admit().expect("second slot");
        assert_eq!(admission.active(), 2);
        assert!(admission.try_admit().is_none(), "a third is refused");
        drop(first);
        assert_eq!(admission.active(), 1);
        let third = admission.try_admit().expect("a released slot is reused");
        assert!(admission.try_admit().is_none());
        drop((second, third));
        assert_eq!(admission.active(), 0);
    }

    /// Many threads racing for slots never over-admit.
    #[test]
    fn admission_never_exceeds_its_bound_under_contention() {
        let admission = Admission::new(8);
        let peak = Arc::new(AtomicUsize::new(0));
        std::thread::scope(|scope| {
            for _ in 0..32 {
                let (admission, peak) = (Arc::clone(&admission), Arc::clone(&peak));
                scope.spawn(move || {
                    for _ in 0..1000 {
                        if let Some(permit) = admission.try_admit() {
                            peak.fetch_max(admission.active(), Ordering::AcqRel);
                            drop(permit);
                        }
                    }
                });
            }
        });
        assert!(peak.load(Ordering::Acquire) <= 8);
        assert_eq!(admission.active(), 0);
    }

    #[test]
    fn a_declared_length_over_the_cap_is_refused_413() {
        assert!(check_declared_length(None, 10).is_ok());
        assert!(check_declared_length(Some(10), 10).is_ok());
        let error = check_declared_length(Some(11), 10).unwrap_err();
        assert_eq!(error.status, 413);
    }

    #[test]
    fn a_streamed_body_over_the_cap_is_refused_413() {
        assert_eq!(read_capped(&b"0123456789"[..], 10).unwrap().len(), 10);
        let error = read_capped(&b"0123456789x"[..], 10).unwrap_err();
        assert_eq!(error.status, 413);
        // Reading stops just past the cap rather than buffering the rest.
        let endless = std::io::repeat(b'x');
        let error = read_capped(endless, 1024).unwrap_err();
        assert_eq!(error.status, 413);
    }

    #[test]
    fn content_endpoints_get_the_upload_cap() {
        assert_eq!(body_class(&Method::Post, "/object"), BodyClass::Upload);
        assert_eq!(
            body_class(&Method::Post, "/git-receive-pack"),
            BodyClass::Upload
        );
        assert_eq!(body_class(&Method::Post, "/git/push"), BodyClass::Control);
        assert_eq!(
            body_class(&Method::Post, "/secrets/push"),
            BodyClass::Control
        );
        assert_eq!(
            body_class(&Method::Post, "/runner/result"),
            BodyClass::Control
        );
        assert_eq!(body_class(&Method::Post, "/submit"), BodyClass::Control);
        let limits = Limits {
            max_connections: 1,
            max_body_bytes: 1,
            max_upload_bytes: 2,
            tcp_idle_timeout_secs: 1,
        };
        assert_eq!(limits.body_cap(BodyClass::Upload), 2);
        assert_eq!(limits.body_cap(BodyClass::Control), 1);
    }

    /// The options set on a listener are the ones its accepted sockets carry.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_accepted_socket_inherits_the_listener_timeouts() {
        use std::os::fd::AsRawFd;
        extern "C" {
            fn getsockopt(
                fd: std::ffi::c_int,
                level: std::ffi::c_int,
                name: std::ffi::c_int,
                value: *mut std::ffi::c_void,
                len: *mut u32,
            ) -> std::ffi::c_int;
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        configure_listener(&listener, 40).unwrap();
        let _client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (accepted, _) = listener.accept().unwrap();
        let get = |level: i32, name: i32| {
            let mut value: i32 = 0;
            let mut len = std::mem::size_of::<i32>() as u32;
            let rc = unsafe {
                getsockopt(
                    accepted.as_raw_fd(),
                    level,
                    name,
                    &mut value as *mut i32 as *mut std::ffi::c_void,
                    &mut len,
                )
            };
            assert_eq!(rc, 0);
            value
        };
        assert_eq!(get(1, 9), 1, "SO_KEEPALIVE");
        assert_eq!(get(6, 4), 20, "TCP_KEEPIDLE");
        assert_eq!(get(6, 18), 40_000, "TCP_USER_TIMEOUT");
    }
}
