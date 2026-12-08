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
//!
//! # Checks that still require a Mac
//!
//! 1. The `Security.framework` and `CoreFoundation` FFI declarations have been type-checked.
//!    Verify the behavior and constants for `SecCodeCopyGuestWithAttributes`, `SecCodeCheckValidity`,
//!    `SecCodeCopySigningInformation` and `kSecCodeInfoUnique` on hardware.
//! 2. Testing successful authorization requires an installed, signed app whose daemon connects
//!    to the helper. The development machine lacked that app. Test denial of an unauthorized
//!    peer using `SecCodeCopySelf` on a Mac.
//! 3. [`INSTALLED_APP_BINARY`] and the bundle ID are placeholders until S3/S4 packaging. Match
//!    them exactly to the packaged app or cdhash and requirement checks will reject valid peers.
//! 4. Verify that `getsockopt` returns 32 bytes for `LOCAL_PEERTOKEN` on macOS. The code checks
//!    the returned length at runtime.

use std::ffi::c_void;
use std::os::fd::RawFd;
use std::path::{Path, PathBuf};

use xt_contract::error::{ErrorBody, ErrorCode};

// CoreFoundation and Security opaque pointer aliases.

type CFAllocatorRef = *const c_void;
type CFDataRef = *const c_void;
type CFArrayRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFRawStringRef = *const c_void;
type CFURLRef = *const c_void;
type CFIndex = isize;
type OSStatus = i32;
type SecCodeRef = *const c_void;
type SecStaticCodeRef = *const c_void;
type SecRequirementRef = *const c_void;
type SecCSFlags = u32;

/// Security.framework reads audit_token_t as a C struct of eight u32 values, exactly 32 bytes
/// without padding.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AuditToken {
    val: [u32; 8],
}

/// `kSecCSDefaultFlags`.
const K_SEC_CS_DEFAULT_FLAGS: SecCSFlags = 0;
/// Signing information flag for SecCodeCopySigningInformation, including cdhash.
const K_SEC_CS_SIGNING_INFORMATION: SecCSFlags = 1 << 1;
/// CFNumber type for the kSecGuestAttributePid value.
const K_CF_NUMBER_SINT32_TYPE: i32 = 3;

/// CoreFoundation exports callback structures. Their addresses alone are needed for
/// CFDictionaryCreate, so declare zero-sized placeholders.
#[repr(C)]
struct OpaqueCallbacks {
    _private: [u8; 0],
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFTypeDictionaryKeyCallBacks: OpaqueCallbacks;
    static kCFTypeDictionaryValueCallBacks: OpaqueCallbacks;

    fn CFDataCreate(allocator: CFAllocatorRef, bytes: *const u8, length: CFIndex) -> CFDataRef;
    fn CFDataGetBytePtr(data: CFDataRef) -> *const u8;
    fn CFDataGetLength(data: CFDataRef) -> CFIndex;
    fn CFArrayGetCount(array: CFArrayRef) -> CFIndex;
    fn CFArrayGetValueAtIndex(array: CFArrayRef, index: CFIndex) -> *const c_void;
    fn CFDictionaryCreate(
        allocator: CFAllocatorRef,
        keys: *const *const c_void,
        values: *const *const c_void,
        num_values: CFIndex,
        key_callbacks: *const OpaqueCallbacks,
        value_callbacks: *const OpaqueCallbacks,
    ) -> CFDictionaryRef;
    fn CFDictionaryGetValue(dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
    /// Create a CFURL to read a binary's cdhash from disk.
    fn CFURLCreateFromFileSystemRepresentation(
        allocator: CFAllocatorRef,
        buffer: *const u8,
        buf_len: CFIndex,
        is_directory: bool,
    ) -> CFURLRef;
    fn CFStringCreateWithBytes(
        allocator: CFAllocatorRef,
        bytes: *const u8,
        num_bytes: CFIndex,
        encoding: u32,
        is_external: bool,
    ) -> CFRawStringRef;
    fn CFNumberCreate(
        allocator: CFAllocatorRef,
        number_type: i32,
        value_ptr: *const c_void,
    ) -> *const c_void;
    fn CFRelease(cf: *const c_void);
}

#[link(name = "Security", kind = "framework")]
extern "C" {
    /// Audit-token attribute for looking up the peer.
    static kSecGuestAttributeAudit: CFRawStringRef;
    /// PID attribute used only for compatibility if audit-token lookup fails.
    static kSecGuestAttributePid: CFRawStringRef;

    /// The unique cdhash (CFData) derives from the signed binary's bytes, including ad-hoc
    /// signatures.
    static kSecCodeInfoUnique: CFRawStringRef;
    /// Per-architecture cdhash array. For a universal binary, kSecCodeInfoUnique alone can identify
    /// a different slice from the running process.
    static kSecCodeInfoCdHashes: CFRawStringRef;

    fn SecRequirementCreateWithString(
        text: CFRawStringRef,
        flags: SecCSFlags,
        requirement: *mut SecRequirementRef,
    ) -> OSStatus;
    fn SecCodeCopyGuestWithAttributes(
        guest: SecCodeRef,
        attributes: CFDictionaryRef,
        flags: SecCSFlags,
        code: *mut SecCodeRef,
    ) -> OSStatus;
    /// Create SecCode directly from the kernel audit token. This securityd API avoids assembling an
    /// attribute dictionary for generic lookup.
    fn SecCodeCreateWithAuditToken(
        audit: *const AuditToken,
        flags: SecCSFlags,
        code: *mut SecCodeRef,
    ) -> OSStatus;
    fn SecCodeCopyStaticCode(
        code: SecCodeRef,
        flags: SecCSFlags,
        static_code: *mut SecStaticCodeRef,
    ) -> OSStatus;
    fn SecCodeCopySigningInformation(
        code: SecStaticCodeRef,
        flags: SecCSFlags,
        information: *mut CFDictionaryRef,
    ) -> OSStatus;
    fn SecStaticCodeCreateWithPath(
        path: CFURLRef,
        flags: SecCSFlags,
        code: *mut SecStaticCodeRef,
    ) -> OSStatus;
    fn SecCodeCheckValidity(
        code: SecCodeRef,
        flags: SecCSFlags,
        requirement: SecRequirementRef,
    ) -> OSStatus;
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

/// Fixed path to the installed XrayTun component.
/// Never accept the reference binary's path from a request. The package places xt-daemon in
/// Contents/Resources. Until the 2026-10-01 correction, the Contents/MacOS path caused policy_for
/// to select RefuseService even after installation.
pub const INSTALLED_APP_BINARY: &str = "/Applications/XrayTun.app/Contents/Resources/xt-daemon";

/// Daemon bundle identifier used by the signing requirement. Verify it against the packaged binary
/// on macOS.
pub const FALLBACK_DAEMON_BUNDLE_ID: &str = "com.xraytun.xt-daemon";

/// Override the bundle ID at build time with XRAYTUN_DAEMON_ID.
pub fn daemon_bundle_id() -> &'static str {
    option_env!("XRAYTUN_DAEMON_ID").unwrap_or(FALLBACK_DAEMON_BUNDLE_ID)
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
    /// Treat None and an empty XRAYTUN_TEAM_ID as unconfigured. option_env! can return Some("") for
    /// an empty build environment variable. Require the cdhash policy or refuse service.
    pub fn policy_for(team: Option<&str>, app_binary: &Path) -> Self {
        match team.map(str::trim).filter(|t| !t.is_empty()) {
            Some(team) => TrustPolicy::RequireSignature { requirement: requirement_for(team) },
            None if app_binary.is_file() => {
                TrustPolicy::RequireInstalledAppCdHash { app_binary: app_binary.to_path_buf() }
            }
            None => TrustPolicy::RefuseService {
                reason: format!(
                    "XRAYTUN_TEAM_ID is missing or empty, and the installed component is unavailable: {}",
                    app_binary.display()
                ),
            },
        }
    }

    /// Choose the default policy using the Team ID from the build.
    pub fn from_build_env() -> Self {
        let team = option_env!("XRAYTUN_TEAM_ID");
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
        tracing::debug!(pid = identity.pid, "Peer is root. Skipping signature verification.");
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
            tracing::debug!(uid = identity.uid, pid = identity.pid, "Peer signature verification succeeded");
        }
        TrustPolicy::RequireInstalledAppCdHash { app_binary } => {
            verify_installed_app_cdhash(fd, app_binary).map_err(|error| {
                unauthorized(format!(
                    "Peer does not match the installed XrayTun component (cdhash binding, uid={} pid={}): {error}",
                    identity.uid, identity.pid
                ))
            })?;
            tracing::debug!(uid = identity.uid, pid = identity.pid, "Peer cdhash matches installed component");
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

/// Return SecCode for the peer. The caller must call CFRelease.
/// On 2026-10-17, SecCodeCopyGuestWithAttributes returned errSecCSBadObjectFormat (-67049) for a
/// valid peer on a real Mac. First call SecCodeCreateWithAuditToken directly, then try generic
/// lookup using the audit-token dictionary. Use PID lookup only if both fail. Preserve each
/// OSStatus to distinguish framework errors from mismatched signatures.
fn peer_guest(fd: RawFd) -> Result<SecCodeRef, ErrorBody> {
    let token = crate::fdpass::peer_audit_token(fd)
        .map_err(|e| unauthorized(format!("Could not read peer audit token: {e}")))?;

    let mut attempts = Vec::new();

    match peer_guest_with_audit_token(&token) {
        Ok(guest) => return Ok(guest),
        Err(error) => attempts.push(format!("SecCodeCreateWithAuditToken: {error}")),
    }
    match peer_guest_with_audit_attributes(&token) {
        Ok(guest) => return Ok(guest),
        Err(error) => attempts.push(format!("SecCodeCopyGuestWithAttributes(audit): {error}")),
    }

    // Last resort after both token lookups fail: locate the peer by PID.
    if let Some(pid) = crate::fdpass::peer_pid(fd) {
        match peer_guest_with_pid(pid) {
            Ok(guest) => return Ok(guest),
            Err(error) => attempts.push(format!("SecCodeCopyGuestWithAttributes(pid={pid}): {error}")),
        }
    } else {
        attempts.push("LOCAL_PEERPID is also unavailable".to_string());
    }

    Err(unauthorized(format!(
        "Could not obtain peer SecCode by audit token or PID: {}",
        attempts.join("; ")
    )))
}

/// Preferred lookup via SecCodeCreateWithAuditToken.
fn peer_guest_with_audit_token(token: &[u32; 8]) -> Result<SecCodeRef, ErrorBody> {
    let audit = AuditToken { val: *token };
    let mut guest: SecCodeRef = std::ptr::null();
    // SAFETY: audit lives through the call. Security.framework reads it and writes to the supplied
    // guest pointer.
    let status = unsafe { SecCodeCreateWithAuditToken(&audit, K_SEC_CS_DEFAULT_FLAGS, &mut guest) };
    if status != 0 || guest.is_null() {
        return Err(unauthorized(format!("OSStatus {status}")));
    }
    Ok(guest)
}

/// Compatibility lookup via the generic API and a dictionary containing kSecGuestAttributeAudit and
/// CFData(token).
fn peer_guest_with_audit_attributes(token: &[u32; 8]) -> Result<SecCodeRef, ErrorBody> {
    // SAFETY: token lives until CFDataCreate returns. Release the temporary CFData and dictionary
    // below. The caller releases the returned SecCode.
    unsafe {
        let token_data = CFDataCreate(
            std::ptr::null(),
            token.as_ptr() as *const u8,
            std::mem::size_of_val(token) as CFIndex,
        );
        if token_data.is_null() {
            return Err(internal_error("CFDataCreate failed"));
        }

        let keys: [*const c_void; 1] = [kSecGuestAttributeAudit];
        let values: [*const c_void; 1] = [token_data];
        let attributes = CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            1,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        );
        if attributes.is_null() {
            CFRelease(token_data);
            return Err(internal_error("CFDictionaryCreate failed"));
        }

        let mut guest: SecCodeRef = std::ptr::null();
        let status = SecCodeCopyGuestWithAttributes(
            std::ptr::null(),
            attributes,
            K_SEC_CS_DEFAULT_FLAGS,
            &mut guest,
        );
        CFRelease(attributes);
        CFRelease(token_data);
        if status != 0 || guest.is_null() {
            return Err(unauthorized(format!("OSStatus {status}")));
        }
        Ok(guest)
    }
}

/// Use PID lookup only after audit-token lookup fails.
/// PID reuse weakens identity binding. The caller still verifies the code signature or compares
/// cdhashes, and only authorizes at connection time. Log a warning whenever this path is used.
fn peer_guest_with_pid(pid: libc::pid_t) -> Result<SecCodeRef, ErrorBody> {
    tracing::warn!(
        pid,
        "Audit-token SecCode lookup failed. Using weaker PID lookup for compatibility."
    );
    // SAFETY: the CFNumber and dictionary have standard CoreFoundation lifetimes and remain valid
    // in this scope.
    unsafe {
        let number = CFNumberCreate(
            std::ptr::null(),
            K_CF_NUMBER_SINT32_TYPE,
            &pid as *const libc::pid_t as *const c_void,
        );
        if number.is_null() {
            return Err(internal_error("CFNumberCreate failed"));
        }
        let keys: [*const c_void; 1] = [kSecGuestAttributePid];
        let values: [*const c_void; 1] = [number];
        let attributes = CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            1,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        );
        if attributes.is_null() {
            CFRelease(number);
            return Err(internal_error("CFDictionaryCreate failed"));
        }
        let mut guest: SecCodeRef = std::ptr::null();
        let status = SecCodeCopyGuestWithAttributes(
            std::ptr::null(),
            attributes,
            K_SEC_CS_DEFAULT_FLAGS,
            &mut guest,
        );
        CFRelease(attributes);
        CFRelease(number);
        if status != 0 || guest.is_null() {
            return Err(unauthorized(format!("OSStatus {status}")));
        }
        Ok(guest)
    }
}

fn verify_signature(fd: RawFd, requirement: &str) -> Result<(), ErrorBody> {
    let guest = peer_guest(fd)?;
    let verdict = sec_code_satisfies(guest, requirement);
    // SAFETY: release the Security object returned by peer_guest.
    unsafe { CFRelease(guest) };
    verdict
}

/// Check a SecCode against the requirement and return a readable failure reason.
fn sec_code_satisfies(code: SecCodeRef, requirement: &str) -> Result<(), ErrorBody> {
    if code.is_null() {
        return Err(internal_error("SecCode is null (kernel returned no peer code object)"));
    }
    // SAFETY: release the CFString and SecRequirement created within this function.
    unsafe {
        let text = cfstring(requirement);
        if text.is_null() {
            return Err(internal_error("Could not create CFString"));
        }
        let mut req: SecRequirementRef = std::ptr::null();
        let status = SecRequirementCreateWithString(text, K_SEC_CS_DEFAULT_FLAGS, &mut req);
        CFRelease(text);
        if status != 0 || req.is_null() {
            return Err(unauthorized(format!(
                "Invalid code signing requirement (OSStatus {status}): {requirement}"
            )));
        }

        let status = SecCodeCheckValidity(code, K_SEC_CS_DEFAULT_FLAGS, req);
        CFRelease(req);
        if status != 0 {
            return Err(unauthorized(format!(
                "SecCodeCheckValidity returned {status} (peer is not a trusted XrayTun build)"
            )));
        }
    }
    Ok(())
}

/// Construct a CFString from UTF-8 bytes, returning null on failure.
fn cfstring(s: &str) -> CFRawStringRef {
    // kCFStringEncodingUTF8 = 0x08000100
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    // SAFETY: the bytes of s remain valid during the call. The input is not an external
    // representation.
    unsafe {
        CFStringCreateWithBytes(
            std::ptr::null(),
            s.as_ptr(),
            s.len() as CFIndex,
            K_CF_STRING_ENCODING_UTF8,
            false,
        )
    }
}

// Identity binding via cdhash without a Developer ID certificate.

/// Copy CFData bytes. Null or empty data yields None.
fn cfdata_bytes(data: CFDataRef) -> Option<Vec<u8>> {
    if data.is_null() {
        return None;
    }
    // SAFETY: the buffer is readable for the CFData object's lifetime. Copy it before returning.
    unsafe {
        let len = CFDataGetLength(data);
        if len <= 0 {
            return None;
        }
        let ptr = CFDataGetBytePtr(data);
        if ptr.is_null() {
            return None;
        }
        Some(std::slice::from_raw_parts(ptr, len as usize).to_vec())
    }
}

/// Get cdhashes for every architecture from a dynamic SecCode.
/// Convert the dynamic SecCode to SecStaticCode as required by SecCodeCopySigningInformation.
fn code_cdhashes(code: SecCodeRef) -> Result<Vec<Vec<u8>>, ErrorBody> {
    if code.is_null() {
        return Err(internal_error("SecCode is null"));
    }
    // SAFETY: SecCodeCopyStaticCode reads code and writes the supplied static_code. We release its
    // returned object.
    let mut static_code: SecStaticCodeRef = std::ptr::null();
    let status = unsafe {
        SecCodeCopyStaticCode(code, K_SEC_CS_DEFAULT_FLAGS, &mut static_code)
    };
    if status != 0 || static_code.is_null() {
        return Err(unauthorized(format!(
            "SecCodeCopyStaticCode failed (OSStatus {status})"
        )));
    }
    let result = code_cdhashes_from_static(static_code);
    // SAFETY: release the retained Security object returned above.
    unsafe { CFRelease(static_code) };
    result
}

/// Get the cdhash for each architecture from a SecStaticCode.
/// kSecCodeInfoUnique provides a single cdhash and can identify a different universal slice. Read
/// kSecCodeInfoCdHashes for all architectures and require the two sets to overlap.
fn code_cdhashes_from_static(code: SecStaticCodeRef) -> Result<Vec<Vec<u8>>, ErrorBody> {
    if code.is_null() {
        return Err(internal_error("SecStaticCode is null"));
    }
    // SAFETY: read info and unique within this scope and copy the bytes before releasing the owning
    // object.
    unsafe {
        let mut info: CFDictionaryRef = std::ptr::null();
        let status = SecCodeCopySigningInformation(
            code,
            K_SEC_CS_SIGNING_INFORMATION,
            &mut info,
        );
        if status != 0 || info.is_null() {
            return Err(unauthorized(format!(
                "Could not obtain signing information (OSStatus {status}). The peer may be unsigned."
            )));
        }

        let mut hashes = Vec::new();
        let unique = CFDictionaryGetValue(info, kSecCodeInfoUnique) as CFDataRef;
        if let Some(bytes) = cfdata_bytes(unique) {
            hashes.push(bytes);
        }
        let array = CFDictionaryGetValue(info, kSecCodeInfoCdHashes) as CFArrayRef;
        if !array.is_null() {
            let count = CFArrayGetCount(array);
            for index in 0..count {
                let value = CFArrayGetValueAtIndex(array, index) as CFDataRef;
                if let Some(bytes) = cfdata_bytes(value) {
                    if !hashes.contains(&bytes) {
                        hashes.push(bytes);
                    }
                }
            }
        }
        CFRelease(info);
        if hashes.is_empty() {
            return Err(unauthorized(
                "Signing information has no cdhash (kSecCodeInfoUnique / kSecCodeInfoCdHashes)",
            ));
        }
        Ok(hashes)
    }
}

/// Read the cdhashes for all architectures in the installed file.
fn static_cdhashes(path: &Path) -> Result<Vec<Vec<u8>>, ErrorBody> {
    use std::os::unix::ffi::OsStrExt;

    let bytes = path.as_os_str().as_bytes();
    // SAFETY: follow CoreFoundation create/release ownership rules.
    unsafe {
        let url = CFURLCreateFromFileSystemRepresentation(
            std::ptr::null(),
            bytes.as_ptr(),
            bytes.len() as CFIndex,
            false,
        );
        if url.is_null() {
            return Err(internal_error("CFURLCreateFromFileSystemRepresentation failed"));
        }
        let mut code: SecStaticCodeRef = std::ptr::null();
        let status = SecStaticCodeCreateWithPath(url, K_SEC_CS_DEFAULT_FLAGS, &mut code);
        CFRelease(url);
        if status != 0 || code.is_null() {
            return Err(unauthorized(format!(
                "Could not read the code signature for {} (OSStatus {status})",
                path.display()
            )));
        }
        let hashes = code_cdhashes_from_static(code);
        CFRelease(code);
        hashes
    }
}

/// Compare cdhash bytes. Empty or differently sized hashes never match.
fn cdhashes_match(a: &[u8], b: &[u8]) -> bool {
    !a.is_empty() && a == b
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hex_all(hashes: &[Vec<u8>]) -> String {
    hashes.iter().map(|hash| hex(hash)).collect::<Vec<_>>().join(",")
}

/// Require at least one matching architecture slice between the running peer and installed binary.
/// A universal binary can return a different kSecCodeInfoUnique slice for its static file and its
/// running process. Comparing all architecture hashes identifies a matching slice.
fn verify_installed_app_cdhash(fd: RawFd, app_binary: &Path) -> Result<(), ErrorBody> {
    // Read the expected identity first. Reject if it cannot be read.
    let want = static_cdhashes(app_binary)?;
    let guest = peer_guest(fd)?;
    let got = code_cdhashes(guest);
    // SAFETY: peer_guest returns a Security object that we must release.
    unsafe { CFRelease(guest) };
    let got = got?;
    if !got.iter().any(|hash| want.iter().any(|want_hash| cdhashes_match(hash, want_hash))) {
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
    /// Normal test runs have no XT_TRUST_PEER_SOCKET and return immediately. The signing test
    /// copies and ad-hoc signs its own Mach-O executable and runs this exact test with the socket
    /// path, modeling a packaged Contents/Resources/xt-daemon without the system shared cache.
    #[test]
    fn peer_child_connects_and_parks() {
        let Some(socket) = std::env::var_os("XT_TRUST_PEER_SOCKET") else {
            return;
        };
        let _stream = UnixStream::connect(socket).expect("Child could not connect to parent socket");
        std::thread::park();
    }

    #[test]
    fn ad_hoc_signed_peer_is_located_by_audit_token_and_cdhash_matches() {
        let dir = std::env::temp_dir().join(format!(
            "xt-trust-peer-{}-{}",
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
        let peer = dir.join("xt-adhoc-peer");
        std::fs::copy(&source, &peer).expect("copy test executable");
        let signed = Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-"])
            .arg(&peer)
            .output()
            .expect("run codesign");
        assert!(
            signed.status.success(),
            "ad-hoc signing failed: stdout={} stderr={}",
            String::from_utf8_lossy(&signed.stdout),
            String::from_utf8_lossy(&signed.stderr)
        );
        let want = static_cdhashes(&peer).expect("signed file on disk must have a readable cdhash");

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
            .env("XT_TRUST_PEER_SOCKET", &socket)
            .spawn()
            .expect("start ad-hoc-signed peer");

        let (stream, _) = rx
            .recv_timeout(Duration::from_secs(15))
            .expect("peer did not connect within 15 seconds")
            .expect("accept failed");
        let guest = peer_guest(stream.as_raw_fd()).expect("must locate the valid ad-hoc-signed peer");
        let got = code_cdhashes(guest).expect("peer cdhash must be readable");
        unsafe { CFRelease(guest) };
        assert!(
            got.iter().any(|hash| want.iter().any(|want_hash| cdhashes_match(hash, want_hash))),
            "the running slice must belong to the signed file: got={} want={}",
            hex_all(&got),
            hex_all(&want)
        );

        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cdhash_reader_rejects_unsigned_file() {
        let dir = std::env::temp_dir().join(format!("xt-unsigned-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create test directory");
        let path = dir.join("plain.txt");
        std::fs::write(&path, b"not a mach-o").expect("write test file");
        assert!(static_cdhashes(&path).is_err(), "unsigned file must not yield a cdhash");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
