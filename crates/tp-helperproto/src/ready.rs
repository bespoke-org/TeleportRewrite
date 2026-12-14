//! A Darwin notification wakes the daemon after launchd starts the helper.
//! It carries no authority. The socket handshake still verifies readiness.

use std::ffi::{c_char, CStr};
use std::os::fd::RawFd;
use std::path::Path;
use std::time::Duration;
use tokio::io::unix::AsyncFd;
use tokio::net::UnixStream;

#[cfg(test)]
const READY: &CStr = c"self.dev.bespoke.teleport.helper.test";
#[cfg(not(test))]
const READY: &CStr = c"dev.bespoke.teleport.helper.ready";

extern "C" {
    fn notify_post(name: *const c_char) -> u32;
    fn notify_register_file_descriptor(
        name: *const c_char,
        fd: *mut RawFd,
        flags: i32,
        token: *mut i32,
    ) -> u32;
    fn notify_cancel(token: i32) -> u32;
}

pub fn announce() {
    // SAFETY: READY is a static, NUL-terminated name.
    unsafe { notify_post(READY.as_ptr()) };
}

struct Registration(i32);

impl Drop for Registration {
    fn drop(&mut self) {
        // SAFETY: libnotify owns the descriptor and closes it when we cancel this token.
        unsafe { notify_cancel(self.0) };
    }
}

/// Subscribe before connecting so a helper that starts during connect cannot be missed.
/// Only the initial socket open can be repeated. No command has been sent yet.
pub async fn connect(path: &Path) -> std::io::Result<UnixStream> {
    use std::io::ErrorKind::{ConnectionRefused, NotFound, PermissionDenied};

    let (mut fd, mut token) = (-1, -1);
    // SAFETY: both outputs are writable and the name is NUL-terminated.
    if unsafe { notify_register_file_descriptor(READY.as_ptr(), &mut fd, 0, &mut token) } != 0 {
        return UnixStream::connect(path).await;
    }
    let _registration = Registration(token);
    match UnixStream::connect(path).await {
        // The helper binds before granting the admin group access.
        Err(e) if matches!(e.kind(), NotFound | ConnectionRefused | PermissionDenied) => {
            // SAFETY: libnotify keeps fd open until _registration cancels the token.
            // This inner scope drops ready first, including on future cancellation.
            let ready = unsafe { AsyncFd::register(fd) }?;
            // A helper from an older installation may never post. Check once at the deadline.
            let _ = tokio::time::timeout(Duration::from_secs(10), ready.readable()).await;
            UnixStream::connect(path).await
        }
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stopped helper can leave a socket behind until its replacement binds.
    #[tokio::test]
    async fn waits_for_the_new_listener() {
        use tokio::net::UnixListener;

        let path = format!("/tmp/tp-ready-{}.sock", std::process::id());
        drop(UnixListener::bind(&path).unwrap());
        let stream = connect(Path::new(&path));
        tokio::pin!(stream);
        tokio::select! {
            biased;
            result = &mut stream => panic!("unexpected early result: {result:?}"),
            _ = tokio::task::yield_now() => {}
        }
        std::fs::remove_file(&path).unwrap();
        let listener = UnixListener::bind(&path).unwrap();
        announce();
        let result = tokio::time::timeout(Duration::from_secs(2), stream).await;
        std::fs::remove_file(&path).unwrap();
        result.unwrap().unwrap();
        drop(listener);
    }
}
