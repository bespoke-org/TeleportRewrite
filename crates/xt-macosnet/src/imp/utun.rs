//! Create a utun device using Darwin kernel control.
//!
//! macOS uses a kernel control socket in place of Linux's /dev/net/tun. The sequence is:
//!
//! ```text
//! fd = socket(PF_SYSTEM, SOCK_DGRAM, SYSPROTO_CONTROL)
//! fcntl(fd, F_SETFD, FD_CLOEXEC) // prevent leakage across exec
//! ioctl(fd, CTLIOCGINFO, &ctl_info{ "com.apple.net.utun_control" }) // name to control ID
//! connect(fd, &sockaddr_ctl{ sc_id, sc_unit }) // bind utunN
//! getsockopt(fd, SYSPROTO_CONTROL, UTUN_OPT_IFNAME, &buf) // read actual name
//! ```
//!
//! Three details affect callers:
//!
//! 1. The utun control has CTL_FLAG_PRIVILEGED. An unprivileged connect() returns EPERM; map it to
//!    [`ErrorCode::PermissionDenied`] so the UI can identify a privilege failure.
//! 2. Every read and write includes a four-byte big-endian AF_INET (2) or AF_INET6 (30) header
//!    before the IP packet. Omitting it can leave an apparently healthy tunnel unable to pass
//!    traffic.
//! 3. sc_unit is the interface number plus one. Zero asks the kernel to choose a free unit.
//!    [`create`] uses this choice to avoid collisions; read UTUN_OPT_IFNAME for the assigned name.
//!
//! Two additional ABI requirements:
//!
//! CTLIOCGINFO is 0xc0644e03 (IOC_INOUT). Using the value derived for IOC_IN causes ENOTSUP (45) instead of
//! the expected EPERM. sockaddr_ctl occupies 32 bytes and ctl_info 100. Assert both sizes in tests because
//! a layout mismatch can produce a misleading syscall error.

use std::io;
use std::os::fd::RawFd;

use xt_contract::error::{ErrorBody, ErrorCode};

/// Darwin uses 32 for PF_SYSTEM and AF_SYSTEM.
///
/// Define the value locally so it remains available across libc versions.
const PF_SYSTEM: libc::c_int = 32;
const AF_SYSTEM: u8 = 32;

/// SYSPROTO_CONTROL is the third socket() argument and the getsockopt level.
const SYSPROTO_CONTROL: libc::c_int = 2;

/// Value for struct sockaddr_ctl.ss_sysaddr.
const AF_SYS_CONTROL: u16 = 2;

/// getsockopt option for reading the kernel-assigned interface name.
const UTUN_OPT_IFNAME: libc::c_int = 2;

/// The utun control name must end in a NUL byte because ctl_name is a C string.
const UTUN_CONTROL_NAME: &[u8] = b"com.apple.net.utun_control\0";

/// _IOW('N', 3, struct ctl_info) resolves the control name to its ID.
///
/// The system header gives this value:
///
/// ```text
/// $ cc -E - <<< '#include <sys/kern_control.h>'   →  CTLIOCGINFO = 0xc0644e03
///   sizeof(struct ctl_info) = 100, MAX_KCTL_NAME = 96
/// ```
///
/// The BSD IOC_IN value 0x80000000 would yield 0x80644e03. Darwin actually uses IOC_INOUT (0xc0000000).
/// Using the other encoding produces a misleading ENOTSUP (45).
const CTLIOCGINFO: libc::c_ulong = 0xc064_4e03;

/// `struct ctl_info`: `{ u_int32_t ctl_id; char ctl_name[MAX_KCTL_NAME]; }`,
/// MAX_KCTL_NAME is 96, giving a size of 100.
#[repr(C)]
#[derive(Clone, Copy)]
struct CtlInfo {
    ctl_id: u32,
    ctl_name: [libc::c_char; 96],
}

/// `struct sockaddr_ctl`: u8 + u8 + u16 + u32 + u32 + u32[5], sizeof = 32.
#[repr(C)]
#[derive(Clone, Copy)]
struct SockaddrCtl {
    sc_len: u8,
    sc_family: u8,
    ss_sysaddr: u16,
    sc_id: u32,
    /// Zero asks the kernel to pick a unit. N + 1 requests utunN.
    sc_unit: u32,
    sc_reserved: [u32; 5],
}

/// Create a utun with a kernel-selected unit number (sc_unit = 0).
///
/// Return (fd, interface name). On success the caller owns the fd and closes it to destroy the interface.
/// On failure this function closes it.
///
/// Use the returned name, such as utun4, when assigning addresses and routes.
///
/// # Errors
///
/// EPERM from connect() maps to [`ErrorCode::PermissionDenied`]. Other syscall failures map to
/// [`ErrorCode::Io`] with errno and the operation in detail.
pub(crate) fn create() -> Result<(std::os::fd::RawFd, String), ErrorBody> {
    // SAFETY: arguments match the Darwin ABI and all buffers remain alive throughout their syscalls.
    // FdGuard closes the fd on failure.
    unsafe {
        let fd = libc::socket(PF_SYSTEM, libc::SOCK_DGRAM, SYSPROTO_CONTROL);
        if fd < 0 {
            return Err(syscall_err("socket(PF_SYSTEM)", io::Error::last_os_error()));
        }
        // The guard owns the fd from this point and closes it on early returns.
        let guard = FdGuard(fd);

        set_cloexec(guard.0)?;

        // Copy the NUL-terminated control name into the zero-initialized fixed-size array.
        let mut info = CtlInfo { ctl_id: 0, ctl_name: [0; 96] };
        for (slot, byte) in info.ctl_name.iter_mut().zip(UTUN_CONTROL_NAME) {
            *slot = *byte as libc::c_char;
        }

        // SAFETY: info points to a valid CtlInfo matching CTLIOCGINFO's argument type.
        if libc::ioctl(guard.0, CTLIOCGINFO, &mut info as *mut CtlInfo as *mut libc::c_void) < 0 {
            return Err(syscall_err("ioctl(CTLIOCGINFO)", io::Error::last_os_error()));
        }

        let addr = SockaddrCtl {
            sc_len: std::mem::size_of::<SockaddrCtl>() as u8,
            sc_family: AF_SYSTEM,
            ss_sysaddr: AF_SYS_CONTROL,
            sc_id: info.ctl_id,
            // Zero lets the kernel assign the unit.
            sc_unit: 0,
            sc_reserved: [0; 5],
        };

        // SAFETY: addr has Darwin's sockaddr_ctl layout and the length is its size.
        if libc::connect(
            guard.0,
            &addr as *const SockaddrCtl as *const libc::sockaddr,
            std::mem::size_of::<SockaddrCtl>() as libc::socklen_t,
        ) < 0
        {
            let e = io::Error::last_os_error();
            // EPERM is common; explain what permission is required.
            return Err(if e.raw_os_error() == Some(libc::EPERM) {
                ErrorBody::new(
                    ErrorCode::PermissionDenied,
                    format!(
                        "connect(utun) requires root privileges (EPERM). If already running as root, check helper sandbox and signing settings ({e})"
                    ),
                )
                .with_detail(serde_json::json!({
                    "syscall": "connect(utun)",
                    "errno": e.raw_os_error(),
                }))
            } else {
                syscall_err("connect(utun)", e)
            });
        }

        // Read the assigned interface name (for example utun4).
        let mut name_buf = [0 as libc::c_char; 64];
        let mut len = name_buf.len() as libc::socklen_t;
        // SAFETY: name_buf is writable and len describes its capacity, limiting the kernel write.
        if libc::getsockopt(
            guard.0,
            SYSPROTO_CONTROL,
            UTUN_OPT_IFNAME,
            name_buf.as_mut_ptr() as *mut libc::c_void,
            &mut len,
        ) < 0
        {
            return Err(syscall_err("getsockopt(UTUN_OPT_IFNAME)", io::Error::last_os_error()));
        }

        let name = interface_name(&name_buf, len)?;
        Ok((guard.into_raw(), name))
    }
}

/// Extract the interface name from the UTUN_OPT_IFNAME buffer.
///
/// Bound the search for NUL by the reported length. CStr::from_ptr would assume the kernel had provided a
/// terminator.
fn interface_name(buf: &[libc::c_char], len: libc::socklen_t) -> Result<String, ErrorBody> {
    // SAFETY: Darwin c_char is i8. Reading its bytes as u8 preserves their bits and alignment.
    let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, buf.len()) };
    let n = (len as usize).min(bytes.len());
    let end = bytes[..n].iter().position(|&b| b == 0).unwrap_or(n);
    let name = String::from_utf8_lossy(&bytes[..end]).into_owned();
    if name.is_empty() {
        return Err(ErrorBody::new(
            ErrorCode::Io,
            "getsockopt(UTUN_OPT_IFNAME) succeeded but returned an empty interface name".to_string(),
        ));
    }
    Ok(name)
}

/// Set FD_CLOEXEC on the descriptor.
///
/// The helper passes this fd to the daemon via SCM_RIGHTS. Do not let unrelated exec calls for route,
/// ifconfig or xray inherit a live tunnel.
fn set_cloexec(fd: RawFd) -> Result<(), ErrorBody> {
    // SAFETY: fcntl changes only the descriptor flags and does not access memory.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags < 0 {
            return Err(syscall_err("fcntl(F_GETFD)", io::Error::last_os_error()));
        }
        if libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) < 0 {
            return Err(syscall_err("fcntl(F_SETFD)", io::Error::last_os_error()));
        }
    }
    Ok(())
}

/// Convert syscall failures to [`ErrorBody`], distinguishing EPERM from I/O errors.
///
/// Preserve errno and the operation in detail alongside the user-facing message.
fn syscall_err(op: &str, e: io::Error) -> ErrorBody {
    let code = if e.raw_os_error() == Some(libc::EPERM) {
        ErrorCode::PermissionDenied
    } else {
        ErrorCode::Io
    };
    ErrorBody::new(code, format!("{op} failed: {e}")).with_detail(serde_json::json!({
        "syscall": op,
        "errno": e.raw_os_error(),
        "kind": format!("{:?}", e.kind()),
    }))
}

/// Own the fd until success transfers it via into_raw. Close it automatically on early return.
struct FdGuard(RawFd);

impl FdGuard {
    /// Transfer ownership so Drop no longer closes the fd.
    fn into_raw(mut self) -> RawFd {
        let fd = self.0;
        self.0 = -1;
        fd
    }
}

impl Drop for FdGuard {
    fn drop(&mut self) {
        if self.0 >= 0 {
            // SAFETY: the guard exclusively owns this fd and closes it only once.
            unsafe {
                libc::close(self.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctl_info_layout_matches_darwin() {
        // 4 + MAX_KCTL_NAME (96) = 100, as required by the CTLIOCGINFO encoding.
        assert_eq!(std::mem::size_of::<CtlInfo>(), 100, "struct ctl_info must occupy 4 + 96 bytes");
    }

    #[test]
    fn sockaddr_ctl_layout_matches_darwin() {
        // u_char + u_char + u_int16_t + u_int32_t + u_int32_t + u_int32_t[5]
        assert_eq!(std::mem::size_of::<SockaddrCtl>(), 32);
    }

    #[test]
    fn ctliocginfo_matches_system_header() {
        assert_eq!(CTLIOCGINFO, 0xc064_4e03u64 as libc::c_ulong);
        // The top two bits encode IOC_INOUT.
        assert_eq!((CTLIOCGINFO >> 30) as u32, 0b11);
    }

    #[test]
    fn control_name_is_nul_terminated() {
        assert_eq!(UTUN_CONTROL_NAME.last().copied(), Some(0));
        assert!(UTUN_CONTROL_NAME.len() <= 96, "control name must fit in ctl_name[96]");
    }

    /// An unprivileged caller should fail at connect(), since querying the control ID requires no
    /// privilege. With root privileges, allow successful creation and skip that assertion.
    #[test]
    fn create_without_root_is_permission_denied() {
        match create() {
            Ok((fd, name)) => {
                // SAFETY: this test freshly created and exclusively owns the fd.
                unsafe { libc::close(fd) };
                eprintln!("running as root; skipping privilege assertion (created {name})");
            }
            Err(e) => {
                assert!(
                    e.message.contains("connect(utun)"),
                    "expected non-root connect(utun) to fail; got {e}"
                );
                assert_eq!(e.code, ErrorCode::PermissionDenied, "EPERM must map to PermissionDenied");
            }
        }
    }
}
