//! Peer identity and code-signature verification.
//!
//! The root helper's AF_UNIX socket can grant system networking privileges, including changing
//! the default route. Before processing any request on an accepted connection, verify that the
//! peer is the expected daemon.
//!
//! # Access checks
//!
//! The filesystem check applies first. [`TrustPolicy`] then selects a signing policy based on the
//! identity available.
//!
//! | Check | Mechanism | Applies to | Limitation |
//! |---|---|---|---|
//! | Filesystem | Socket owned by `root:admin`, mode `0660` (see `server`) | All connections | Any process in the admin group can pass. |
//! | Certificate chain and Team ID | `anchor apple generic`, bundle ID and OU | Developer ID releases | Requires a certificate. |
//! | Pinned cdhash | Compare the peer's cdhash byte for byte with the installed component | Ad-hoc builds used by this repository | Assumes the application under `/Applications` is protected from replacement. |
//! | Deny service | Reject every peer | Neither certificate nor installed app available | Privileged functions are unavailable. |
//!
//! There is no runtime option to trust every peer.
//!
//! # Why use an audit token?
//!
//! `SecCodeCopyGuestWithAttributes(kSecGuestAttributePid)` looks up a process by PID, which could
//! be reassigned before the signing check. [`crate::fdpass::peer_audit_token`] obtains the
//! kernel-supplied identity of the peer from the connected socket.

use core_foundation::{
    array::CFArray,
    base::{CFType, TCFType},
    data::CFData,
    dictionary::{CFDictionary, CFDictionaryRef},
    string::CFStringRef,
    url::CFURL,
};
use security_framework::os::macos::code_signing::{
    Flags, GuestAttributes, SecCode, SecRequirement, SecStaticCode,
};
use security_framework_sys::code_signing::{SecCodeRef, SecStaticCodeRef};
use std::os::fd::RawFd;
use std::path::{Path, PathBuf};
use tp_contract::error::{ErrorBody, ErrorCode};

#[repr(C)]
struct AuditToken {
    val: [u32; 8],
}

#[link(name = "Security", kind = "framework")]
extern "C" {
    static kSecCodeInfoUnique: CFStringRef;
    static kSecCodeInfoCdHashes: CFStringRef;
    fn SecCodeCreateWithAuditToken(
        audit: *const AuditToken,
        flags: u32,
        code: *mut SecCodeRef,
    ) -> i32;
    fn SecCodeCopyStaticCode(code: SecCodeRef, flags: u32, out: *mut SecStaticCodeRef) -> i32;
    fn SecCodeCopySigningInformation(
        code: SecStaticCodeRef,
        flags: u32,
        info: *mut CFDictionaryRef,
    ) -> i32;
}

// Identity and policy.

/// Kernel credentials for the peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerIdentity {
    pub uid: libc::uid_t,
    pub gid: libc::gid_t,
    /// Peer PID for diagnostic output. A PID alone cannot establish identity.
    pub pid: libc::pid_t,
}

/// Fixed path to the installed Teleport component.
/// Never accept the reference binary's path from a request. The package places tp-daemon in
/// Contents/Resources. Until the 2026-10-01 correction, the Contents/MacOS path caused policy_for
/// to select RefuseService even after installation.
pub const INSTALLED_APP_BINARY: &str = "/Applications/Teleport.app/Contents/Resources/tp-daemon";

/// Daemon bundle identifier used by the signing requirement. Verify it against the packaged binary
/// on macOS.
pub const FALLBACK_DAEMON_BUNDLE_ID: &str = "dev.x.teleport.tp-daemon";

/// Override the bundle ID at build time with TP_DAEMON_ID.
pub fn daemon_bundle_id() -> &'static str {
    option_env!("TP_DAEMON_ID").unwrap_or(FALLBACK_DAEMON_BUNDLE_ID)
}

/// Peer authorization policy with no AllowAny variant.
#[derive(Debug, Clone)]
pub enum TrustPolicy {
    /// Require an Apple certificate chain, bundle ID and Team ID.
    RequireSignature { requirement: String },
    /// For ad-hoc signatures, match the peer's cdhash against the signed bytes of
    /// [`INSTALLED_APP_BINARY`]. No Team ID is required.
    RequireInstalledAppCdHash { app_binary: PathBuf },
    /// Refuse all privileged operations when peer identity cannot be established.
    RefuseService { reason: String },
}

impl TrustPolicy {
    /// Choose a policy from the build-time Team ID and the installed component on disk.
    /// Treat None and an empty TP_TEAM_ID as unconfigured. option_env! can return Some("") for
    /// an empty build environment variable. Require the cdhash policy or refuse service.
    pub fn policy_for(team: Option<&str>, app_binary: &Path) -> Self {
        match team.map(str::trim).filter(|t| !t.is_empty()) {
            Some(team) => TrustPolicy::RequireSignature { requirement: requirement_for(team) },
            None if app_binary.is_file() => {
                TrustPolicy::RequireInstalledAppCdHash { app_binary: app_binary.to_path_buf() }
            }
            None => TrustPolicy::RefuseService {
                reason: format!(
                    "TP_TEAM_ID is missing or empty, and the installed component is unavailable: {}",
                    app_binary.display()
                ),
            },
        }
    }

    /// Packaged helpers authenticate the daemon signed alongside them. Standalone builds use
    /// the configured Team ID or the installed reference binary.
    pub fn from_build_env() -> Self {
        if let Some(requirement) = option_env!("TP_DAEMON_REQUIREMENT") {
            return TrustPolicy::RequireSignature {
                requirement: requirement.to_owned(),
            };
        }
        let team = option_env!("TP_TEAM_ID");
        TrustPolicy::policy_for(team, Path::new(INSTALLED_APP_BINARY))
    }

    /// Readable, searchable policy identifier for startup logs and artifact checks.
    pub fn describe(&self) -> String {
        match self {
            TrustPolicy::RequireSignature { requirement } => {
                format!("require-signature ({requirement})")
            }
            TrustPolicy::RequireInstalledAppCdHash { app_binary } => {
                format!("cdhash-binding ({})", app_binary.display())
            }
            TrustPolicy::RefuseService { reason } => format!("refuse-service ({reason})"),
        }
    }
}

/// Build the production signing requirement.
fn requirement_for(team: &str) -> String {
    format!(
        "anchor apple generic and identifier \"{id}\" and certificate leaf[subject.OU] = \"{team}\"",
        id = daemon_bundle_id(),
    )
}

// Authorization entry point.

/// Return the peer identity when authorized, or PermissionDenied otherwise.
/// Called after accept and before dispatching any command. See [`crate::server`].
pub fn authorize(fd: RawFd, policy: &TrustPolicy) -> Result<PeerIdentity, ErrorBody> {
    let identity = identify(fd)?;

    // Root already has equivalent privileges. A normally deployed client is the ordinary-user
    // daemon.
    if identity.uid == 0 {
        tracing::debug!(
            pid = identity.pid,
            "Peer is root. Skipping signature verification."
        );
        return Ok(identity);
    }

    match policy {
        TrustPolicy::RequireSignature { requirement } => {
            verify_signature(fd, requirement).map_err(|error| {
                unauthorized(format!(
                    "Peer signature verification failed (uid={} pid={}): {error}",
                    identity.uid, identity.pid
                ))
            })?;
            tracing::debug!(
                uid = identity.uid,
                pid = identity.pid,
                "Peer signature verification succeeded"
            );
        }
        TrustPolicy::RequireInstalledAppCdHash { app_binary } => {
            verify_installed_app_cdhash(fd, app_binary).map_err(|error| {
                unauthorized(format!(
                    "Peer does not match the installed Teleport component (cdhash binding, uid={} pid={}): {error}",
                    identity.uid, identity.pid
                ))
            })?;
            tracing::debug!(
                uid = identity.uid,
                pid = identity.pid,
                "Peer cdhash matches installed component"
            );
        }
        TrustPolicy::RefuseService { reason } => {
            return Err(unauthorized(format!(
                "Cannot verify peer identity. Refusing service: {reason}"
            )));
        }
    }

    Ok(identity)
}

/// Read UID and GID using getpeereid and the diagnostic PID using LOCAL_PEERPID.
fn identify(fd: RawFd) -> Result<PeerIdentity, ErrorBody> {
    if fd < 0 {
        return Err(unauthorized("Invalid peer socket descriptor (< 0)"));
    }
    let (uid, gid) = crate::fdpass::peer_credentials(fd)
        .map_err(|e| unauthorized(format!("getpeereid failed: {e}")))?;
    let pid = crate::fdpass::peer_pid(fd).unwrap_or(-1);
    Ok(PeerIdentity { uid, gid, pid })
}

// Signature verification.

/// Retain the direct lookup and the dictionary fallback. On some macOS builds
/// the latter alone failed to identify a valid ad-hoc signed peer.
fn peer_guest(fd: RawFd) -> Result<SecCode, ErrorBody> {
    let val = crate::fdpass::peer_audit_token(fd)
        .map_err(|e| unauthorized(format!("Could not read peer audit token: {e}")))?;
    let token = AuditToken { val };
    let mut guest = std::ptr::null_mut();
    // SAFETY: token has the kernel audit_token_t layout. Create transfers ownership.
    let status = unsafe { SecCodeCreateWithAuditToken(&token, 0, &mut guest) };
    if status == 0 && !guest.is_null() {
        return Ok(unsafe { SecCode::wrap_under_create_rule(guest) });
    }
    let bytes = val.map(u32::to_ne_bytes);
    let data = CFData::from_buffer(bytes.as_flattened());
    let mut attrs = GuestAttributes::new();
    attrs.set_audit_token(data.as_concrete_TypeRef());
    SecCode::copy_guest_with_attribues(None, &attrs, Flags::empty()).map_err(|e| {
        unauthorized(format!(
            "Could not obtain peer SecCode by audit token: SecCodeCreateWithAuditToken OSStatus {status}, SecCodeCopyGuestWithAttributes OSStatus {}",
            e.code()
        ))
    })
}

fn verify_signature(fd: RawFd, requirement: &str) -> Result<(), ErrorBody> {
    let guest = peer_guest(fd)?;
    let req = requirement.parse::<SecRequirement>().map_err(|e| {
        unauthorized(format!(
            "Invalid code signing requirement (OSStatus {}): {requirement}",
            e.code()
        ))
    })?;
    guest.check_validity(Flags::empty(), &req).map_err(|e| {
        unauthorized(format!(
            "SecCodeCheckValidity returned {} (peer is not a trusted Teleport build)",
            e.code()
        ))
    })
}

fn code_cdhashes(code: SecCode) -> Result<Vec<Vec<u8>>, ErrorBody> {
    let mut raw = std::ptr::null_mut();
    // SAFETY: code remains live through the call and Copy transfers ownership.
    let status = unsafe { SecCodeCopyStaticCode(code.as_concrete_TypeRef(), 0, &mut raw) };
    if status != 0 || raw.is_null() {
        return Err(unauthorized(format!(
            "SecCodeCopyStaticCode failed (OSStatus {status})"
        )));
    }
    code_cdhashes_from_static(unsafe { SecStaticCode::wrap_under_create_rule(raw) })
}

fn code_cdhashes_from_static(code: SecStaticCode) -> Result<Vec<Vec<u8>>, ErrorBody> {
    const SIGNING_INFORMATION: u32 = 1 << 1;
    let mut raw = std::ptr::null();
    // SAFETY: code remains live through the call and Copy returns an owned dictionary.
    let status = unsafe {
        SecCodeCopySigningInformation(code.as_concrete_TypeRef(), SIGNING_INFORMATION, &mut raw)
    };
    if status != 0 || raw.is_null() {
        return Err(unauthorized(format!(
            "Could not obtain signing information (OSStatus {status}). The peer may be unsigned."
        )));
    }
    let info: CFDictionary = unsafe { CFDictionary::wrap_under_create_rule(raw) };
    let field = |key: CFStringRef| {
        let item = info.find(key.cast::<std::ffi::c_void>())?;
        // SAFETY: values in the signing dictionary are retained CoreFoundation objects.
        Some(unsafe { CFType::wrap_under_get_rule(*item) })
    };
    let mut hashes = Vec::new();
    let mut add = |item: CFType| {
        if let Some(data) = item.downcast_into::<CFData>() {
            if !data.is_empty()
                && !hashes
                    .iter()
                    .any(|h: &Vec<u8>| h.as_slice() == data.bytes())
            {
                hashes.push(data.bytes().to_vec());
            }
        }
    };
    // SAFETY: Security provides both constant keys. The array holds CFData for the signed digest algorithms.
    unsafe {
        if let Some(unique) = field(kSecCodeInfoUnique) {
            add(unique);
        }
        if let Some(all) = field(kSecCodeInfoCdHashes).and_then(|v| v.downcast_into::<CFArray>()) {
            for item in all.iter() {
                add(CFType::wrap_under_get_rule(*item));
            }
        }
    }
    if hashes.is_empty() {
        return Err(unauthorized(
            "Signing information has no cdhash (kSecCodeInfoUnique / kSecCodeInfoCdHashes)",
        ));
    }
    Ok(hashes)
}

fn static_cdhashes(path: &Path) -> Result<Vec<Vec<u8>>, ErrorBody> {
    let url = CFURL::from_path(path, false)
        .ok_or_else(|| internal_error("CFURLCreateFromFileSystemRepresentation failed"))?;
    let code = SecStaticCode::from_path(&url, Flags::empty()).map_err(|e| {
        unauthorized(format!(
            "Could not read the code signature for {} (OSStatus {})",
            path.display(),
            e.code()
        ))
    })?;
    code_cdhashes_from_static(code)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hex_all(hashes: &[Vec<u8>]) -> String {
    hashes
        .iter()
        .map(|hash| hex(hash))
        .collect::<Vec<_>>()
        .join(",")
}

/// Compare the nonempty hashes returned for the available digest algorithms.
fn verify_installed_app_cdhash(fd: RawFd, app_binary: &Path) -> Result<(), ErrorBody> {
    // Read the expected identity first. Reject if it cannot be read.
    let want = static_cdhashes(app_binary)?;
    let guest = peer_guest(fd)?;
    let got = code_cdhashes(guest)?;
    if !got.iter().any(|hash| want.contains(hash)) {
        return Err(unauthorized(format!(
            "cdhash mismatch: peer {}, installed component {} ({})",
            hex_all(&got),
            hex_all(&want),
            app_binary.display()
        )));
    }
    Ok(())
}

// Error construction.

fn unauthorized(message: impl Into<String>) -> ErrorBody {
    ErrorBody::new(ErrorCode::PermissionDenied, message)
}

fn internal_error(message: impl Into<String>) -> ErrorBody {
    ErrorBody::new(ErrorCode::Internal, message)
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::os::unix::io::AsRawFd;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::process::Command;
    use std::sync::mpsc;
    use std::time::Duration;

    /// Child entry point for the copied test executable. Connect to the parent socket, then park.
    /// Normal test runs have no TP_TRUST_PEER_SOCKET and return immediately. The signing test
    /// copies and ad-hoc signs its own Mach-O executable and runs this exact test with the socket
    /// path, modeling a packaged Contents/Resources/tp-daemon without the system shared cache.
    #[test]
    fn peer_child_connects_and_parks() {
        let Some(socket) = std::env::var_os("TP_TRUST_PEER_SOCKET") else {
            return;
        };
        let _stream =
            UnixStream::connect(socket).expect("Child could not connect to parent socket");
        std::thread::park();
    }

    #[test]
    fn ad_hoc_signed_peer_is_located_by_audit_token_and_cdhash_matches() {
        let dir = std::env::temp_dir().join(format!(
            "tp-trust-peer-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("create test directory");

        // Copy, ad-hoc sign and launch the current test binary as the peer. A copied system binary
        // such as /bin/sleep might still resolve to its cached original at runtime.
        let source = std::env::current_exe().expect("current_exe");
        let peer = dir.join("tp-adhoc-peer");
        std::fs::copy(&source, &peer).expect("copy test executable");
        let signed = Command::new("/usr/bin/codesign")
            .args([
                "--force",
                "--sign",
                "-",
                "--identifier",
                "dev.bespoke.teleport.test-peer",
            ])
            .arg(&peer)
            .output()
            .expect("run codesign");
        assert!(
            signed.status.success(),
            "ad-hoc signing failed: stdout={} stderr={}",
            String::from_utf8_lossy(&signed.stdout),
            String::from_utf8_lossy(&signed.stderr)
        );
        let socket = dir.join("peer.sock");
        let listener = UnixListener::bind(&socket).expect("bind test socket");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let accepted = listener.accept();
            let _ = tx.send(accepted);
        });

        let mut child = Command::new(&peer)
            .args([
                "--exact",
                "trust::tests::peer_child_connects_and_parks",
                "--nocapture",
            ])
            .env("TP_TRUST_PEER_SOCKET", &socket)
            .spawn()
            .expect("start ad-hoc-signed peer");

        let peer_checks = rx.recv_timeout(Duration::from_secs(15)).map(|accepted| {
            let (stream, _) = accepted.expect("accept failed");
            let fd = stream.as_raw_fd();
            (
                verify_signature(fd, r#"identifier "dev.bespoke.teleport.test-peer""#),
                verify_signature(fd, r#"identifier "dev.invalid.wrong""#),
                verify_installed_app_cdhash(fd, &peer),
                verify_installed_app_cdhash(fd, &source),
            )
        });
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
        let (matching, wrong, installed, different) = peer_checks.expect("peer did not connect");
        matching.unwrap();
        assert_eq!(wrong.unwrap_err().code, ErrorCode::PermissionDenied);
        installed.unwrap();
        assert_eq!(different.unwrap_err().code, ErrorCode::PermissionDenied);
    }

    #[test]
    fn cdhash_reader_rejects_unsigned_file() {
        let dir = std::env::temp_dir().join(format!("tp-unsigned-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create test directory");
        let path = dir.join("plain.txt");
        std::fs::write(&path, b"not a mach-o").expect("write test file");
        assert!(
            static_cdhashes(&path).is_err(),
            "unsigned file must not yield a cdhash"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
