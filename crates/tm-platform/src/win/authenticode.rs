//! Offline Authenticode signature verification (embedded + Security Catalog)
//! with a process-wide path+mtime cache.
//!
//! Shared by the kernel driver list ([`super::drivers`]) and the upcoming
//! autoruns scanner and process influence detection. Verification never goes
//! online (`WTD_CACHE_ONLY_URL_RETRIEVAL`) and never shows UI (`WTD_UI_NONE`);
//! a non-local path (UNC, traversal) is never touched, so a remote
//! `ImagePath` cannot trigger an SMB probe.

use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;
use windows::Win32::Foundation::{self, ERROR_SUCCESS, HANDLE, HWND};
use windows::Win32::Security::WinTrust;
use windows::core::{GUID, PCWSTR, w};

use super::win32::RawWin32;
use super::win32::buffer::{pod, zeroed};
use super::win32::module::Library;
use super::win32::wide;

/// Digital signature classification for a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SignatureStatus {
    /// Verified, signed by a known Microsoft subject.
    Microsoft,
    /// Verified, signed by any other publisher.
    Signed,
    /// No signature present (embedded or catalog).
    Unsigned,
    /// Signature present but not validating, or verification inconclusive.
    Unknown,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct WintrustFileInfo {
    cb_struct: u32,
    pcwsz_file_path: *const u16,
    h_file: HANDLE,
    pg_known_subject: *const GUID,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct WintrustData {
    cb_struct: u32,
    p_policy_callback_data: *mut c_void,
    p_sip_client_data: *mut c_void,
    dw_ui_choice: u32,
    fdw_revocation_checks: u32,
    dw_union_choice: u32,
    p_file: *mut WintrustFileInfo,
    dw_state_action: u32,
    h_wvt_state_data: HANDLE,
    pwsz_url_reference: *const u16,
    dw_prov_flags: u32,
    dw_ui_context: u32,
    p_signature_settings: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CatalogInfo {
    cb_struct: u32,
    wsz_catalog_file: [u16; 260],
}

#[repr(C)]
struct WintrustCatalogInfo {
    cb_struct: u32,
    dw_catalog_version: u32,
    pcwsz_catalog_file_path: *const u16,
    pcwsz_member_tag: *const u16,
    pcwsz_member_file_path: *const u16,
    h_member_file: HANDLE,
    pb_calculated_file_hash: *mut u8,
    cb_calculated_file_hash: u32,
    pc_catalog_context: *mut c_void,
    h_cat_admin: isize,
}

pod! { CatalogInfo, WintrustData }

type WinVerifyTrustFn = unsafe extern "system" fn(HWND, *const GUID, *mut c_void) -> i32;

// The values come from the `windows` crate: a mistyped flag still verifies, but
// not the way its name says.
const WINTRUST_ACTION_GENERIC_VERIFY_V2: GUID = WinTrust::WINTRUST_ACTION_GENERIC_VERIFY_V2;
const WTD_UI_NONE: u32 = WinTrust::WTD_UI_NONE.0;
const WTD_REVOKE_NONE: u32 = WinTrust::WTD_REVOKE_NONE.0;
const WTD_CHOICE_FILE: u32 = WinTrust::WTD_CHOICE_FILE.0;
const WTD_CHOICE_CATALOG: u32 = WinTrust::WTD_CHOICE_CATALOG.0;
const WTD_STATEACTION_VERIFY: u32 = WinTrust::WTD_STATEACTION_VERIFY.0;
const WTD_STATEACTION_CLOSE: u32 = WinTrust::WTD_STATEACTION_CLOSE.0;
/// Never go online for a certificate; use what this PC already has.
const WTD_CACHE_ONLY_URL_RETRIEVAL: u32 = WinTrust::WTD_CACHE_ONLY_URL_RETRIEVAL.0;

const TRUST_E_NOSIGNATURE: i32 = Foundation::TRUST_E_NOSIGNATURE.0;
const TRUST_E_BAD_DIGEST: i32 = Foundation::TRUST_E_BAD_DIGEST.0;
const CERT_E_REVOKED: i32 = Foundation::CERT_E_REVOKED.0;
const TRUST_E_EXPLICIT_DISTRUST: i32 = Foundation::TRUST_E_EXPLICIT_DISTRUST.0;

fn win_verify_trust_fn() -> Option<WinVerifyTrustFn> {
    static FN: OnceLock<Option<WinVerifyTrustFn>> = OnceLock::new();
    *FN.get_or_init(|| {
        let wintrust = Library::load_system("wintrust.dll").ok()?;
        // SAFETY: the type is the documented signature.
        unsafe { wintrust.export(c"WinVerifyTrust") }
    })
}

/// `WinVerifyTrust` with a state: the first call verifies, and dropping the
/// value makes the second one, which frees what the first allocated.
struct TrustCheck {
    verify: WinVerifyTrustFn,
    data: WintrustData,
}

impl TrustCheck {
    /// Verify the file or the catalog entry that `union_choice` says `subject`
    /// is, without any window and without going online.
    ///
    /// # Safety
    /// `subject` must point to the matching structure, and that structure with
    /// everything it points to has to outlive the returned value.
    unsafe fn run(
        verify: WinVerifyTrustFn,
        union_choice: u32,
        subject: *mut WintrustFileInfo,
    ) -> (Self, i32) {
        let mut check = Self {
            verify,
            data: WintrustData {
                cb_struct: size_of::<WintrustData>() as u32,
                dw_ui_choice: WTD_UI_NONE,
                fdw_revocation_checks: WTD_REVOKE_NONE,
                dw_union_choice: union_choice,
                p_file: subject,
                dw_state_action: WTD_STATEACTION_VERIFY,
                dw_prov_flags: WTD_CACHE_ONLY_URL_RETRIEVAL,
                ..zeroed()
            },
        };
        let status = check.call();
        (check, status)
    }

    fn call(&mut self) -> i32 {
        let action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        // SAFETY: `data` is complete, carries its own size, and the caller of
        // `run` guarantees the subject it points to.
        unsafe { (self.verify)(HWND::default(), &action, (&raw mut self.data).cast()) }
    }
}

impl Drop for TrustCheck {
    fn drop(&mut self) {
        self.data.dw_state_action = WTD_STATEACTION_CLOSE;
        let _ = self.call();
    }
}

type CryptCATAdminAcquireContextFn = unsafe extern "system" fn(*mut isize, *const GUID, u32) -> i32;
type CryptCATAdminAcquireContext2Fn =
    unsafe extern "system" fn(*mut isize, *const GUID, PCWSTR, *const c_void, u32) -> i32;
type CryptCATAdminReleaseContextFn = unsafe extern "system" fn(isize, u32) -> i32;
type CryptCATAdminCalcHashFromFileHandleFn =
    unsafe extern "system" fn(HANDLE, *mut u32, *mut u8, u32) -> i32;
type CryptCATAdminCalcHashFromFileHandle2Fn =
    unsafe extern "system" fn(isize, HANDLE, *mut u32, *mut u8, u32) -> i32;
type CryptCATAdminEnumCatalogFromHashFn =
    unsafe extern "system" fn(isize, *mut u8, u32, u32, *mut isize) -> isize;
type CryptCATAdminReleaseCatalogContextFn = unsafe extern "system" fn(isize, isize, u32) -> i32;
type CryptCATCatalogInfoFromContextFn =
    unsafe extern "system" fn(isize, *mut CatalogInfo, u32) -> i32;

struct CatApis {
    acquire: CryptCATAdminAcquireContextFn,
    acquire2: Option<CryptCATAdminAcquireContext2Fn>,
    release: CryptCATAdminReleaseContextFn,
    calc_hash: CryptCATAdminCalcHashFromFileHandleFn,
    calc_hash2: Option<CryptCATAdminCalcHashFromFileHandle2Fn>,
    enum_cat: CryptCATAdminEnumCatalogFromHashFn,
    release_cat: CryptCATAdminReleaseCatalogContextFn,
    cat_info: CryptCATCatalogInfoFromContextFn,
}

fn cat_apis() -> Option<&'static CatApis> {
    static APIS: OnceLock<Option<CatApis>> = OnceLock::new();
    APIS.get_or_init(|| {
        let wintrust = Library::load_system("wintrust.dll").ok()?;
        // SAFETY: each field's type is the documented signature of the export
        // it is loaded from.
        unsafe {
            Some(CatApis {
                acquire: wintrust.export(c"CryptCATAdminAcquireContext")?,
                acquire2: wintrust.export(c"CryptCATAdminAcquireContext2"),
                release: wintrust.export(c"CryptCATAdminReleaseContext")?,
                calc_hash: wintrust.export(c"CryptCATAdminCalcHashFromFileHandle")?,
                calc_hash2: wintrust.export(c"CryptCATAdminCalcHashFromFileHandle2"),
                enum_cat: wintrust.export(c"CryptCATAdminEnumCatalogFromHash")?,
                release_cat: wintrust.export(c"CryptCATAdminReleaseCatalogContext")?,
                cat_info: wintrust.export(c"CryptCATCatalogInfoFromContext")?,
            })
        }
    })
    .as_ref()
}

/// A catalog administrator context and, during an enumeration, the catalog it
/// currently stands on. Both are released when this is dropped.
struct CatalogAdmin {
    apis: &'static CatApis,
    context: isize,
    current: isize,
    sha256: bool,
}

impl CatalogAdmin {
    /// `Err` names the probe result: no such algorithm on this Windows, or a
    /// context that could not be had.
    fn acquire(apis: &'static CatApis, sha256: bool) -> std::result::Result<Self, CatalogProbe> {
        let mut context = 0isize;
        let acquired = if sha256 {
            let (Some(acquire2), Some(_)) = (apis.acquire2, apis.calc_hash2) else {
                return Err(CatalogProbe::NotFound);
            };
            // SAFETY: `context` is a live output, the algorithm a literal, and
            // the optional pointers are null.
            unsafe {
                acquire2(
                    &mut context,
                    std::ptr::null(),
                    w!("SHA256"),
                    std::ptr::null(),
                    0,
                )
            }
        } else {
            // SAFETY: as above.
            unsafe { (apis.acquire)(&mut context, std::ptr::null(), 0) }
        };
        if acquired == 0 {
            return Err(CatalogProbe::Failed);
        }
        Ok(Self {
            apis,
            context,
            current: 0,
            sha256,
        })
    }

    fn file_hash(&self, file: HANDLE) -> Option<Vec<u8>> {
        // The longest hash is far below this, so there is no size probe.
        let mut hash = vec![0u8; 256];
        let mut length = hash.len() as u32;
        // SAFETY: the context is open, and `length` is the capacity of `hash`.
        let hashed = unsafe {
            match (self.sha256, self.apis.calc_hash2) {
                (true, Some(calc_hash2)) => {
                    calc_hash2(self.context, file, &mut length, hash.as_mut_ptr(), 0)
                }
                _ => (self.apis.calc_hash)(file, &mut length, hash.as_mut_ptr(), 0),
            }
        };
        hash.truncate(length as usize);
        (hashed != 0 && !hash.is_empty()).then_some(hash)
    }

    /// Step to the next catalog that contains `hash`. `None` at the end.
    fn next(&mut self, hash: &mut [u8]) -> Option<()> {
        // SAFETY: the context is open, the pointer and the length describe
        // `hash`, and `current` is 0 or the catalog of the previous step. The
        // call takes that one over and frees it.
        self.current = unsafe {
            (self.apis.enum_cat)(
                self.context,
                hash.as_mut_ptr(),
                hash.len() as u32,
                0,
                &mut self.current,
            )
        };
        (self.current != 0).then_some(())
    }

    /// The file of the current catalog.
    fn info(&self) -> Option<CatalogInfo> {
        let mut info = CatalogInfo {
            cb_struct: size_of::<CatalogInfo>() as u32,
            ..zeroed()
        };
        // SAFETY: `current` is an open catalog, and `info` a live output that
        // carries its own size.
        (unsafe { (self.apis.cat_info)(self.current, &mut info, 0) } != 0).then_some(info)
    }
}

impl Drop for CatalogAdmin {
    fn drop(&mut self) {
        // SAFETY: both contexts are open and are released exactly once, the
        // catalog before the administrator context it belongs to.
        unsafe {
            if self.current != 0 {
                (self.apis.release_cat)(self.context, self.current, 0);
            }
            (self.apis.release)(self.context, 0);
        }
    }
}

type WTHelperProvDataFromStateDataFn = unsafe extern "system" fn(HANDLE) -> *mut c_void;
type WTHelperGetProvSignerFromChainFn =
    unsafe extern "system" fn(*mut c_void, u32, i32, u32) -> *mut c_void;
type WTHelperGetProvCertFromChainFn =
    unsafe extern "system" fn(*mut c_void, u32) -> *const CryptProviderCert;
type CertGetNameStringWFn =
    unsafe extern "system" fn(*const c_void, u32, u32, *const c_void, *mut u16, u32) -> u32;

const CERT_NAME_SIMPLE_DISPLAY_TYPE: u32 = 4;

#[repr(C)]
struct CryptProviderCert {
    cb_struct: u32,
    p_cert: *const c_void,
}

struct CertApis {
    prov_data: WTHelperProvDataFromStateDataFn,
    prov_signer: WTHelperGetProvSignerFromChainFn,
    prov_cert: WTHelperGetProvCertFromChainFn,
    cert_name: CertGetNameStringWFn,
}

fn cert_apis() -> Option<&'static CertApis> {
    static APIS: OnceLock<Option<CertApis>> = OnceLock::new();
    APIS.get_or_init(|| {
        let wintrust = Library::load_system("wintrust.dll").ok()?;
        let crypt32 = Library::load_system("crypt32.dll").ok()?;
        // SAFETY: each field's type is the documented signature of the export
        // it is loaded from.
        unsafe {
            Some(CertApis {
                prov_data: wintrust.export(c"WTHelperProvDataFromStateData")?,
                prov_signer: wintrust.export(c"WTHelperGetProvSignerFromChain")?,
                prov_cert: wintrust.export(c"WTHelperGetProvCertFromChain")?,
                cert_name: crypt32.export(c"CertGetNameStringW")?,
            })
        }
    })
    .as_ref()
}

fn extract_verified_signer(check: &TrustCheck) -> Option<String> {
    let state_data = check.data.h_wvt_state_data;
    if state_data.is_invalid() || state_data.0.is_null() {
        return None;
    }
    let apis = cert_apis()?;
    // SAFETY: `check` keeps the verification state open, and with it the
    // provider data, the signer and the certificate reached from it. Every
    // step is checked for null, and `len` is the capacity of `buf`.
    unsafe {
        let prov_data = (apis.prov_data)(state_data);
        if prov_data.is_null() {
            return None;
        }
        let signer = (apis.prov_signer)(prov_data, 0, 0, 0);
        if signer.is_null() {
            return None;
        }
        let prov_cert = (apis.prov_cert)(signer, 0);
        if prov_cert.is_null() || (*prov_cert).p_cert.is_null() {
            return None;
        }
        let p_cert = (*prov_cert).p_cert;
        let len = (apis.cert_name)(
            p_cert,
            CERT_NAME_SIMPLE_DISPLAY_TYPE,
            0,
            std::ptr::null(),
            std::ptr::null_mut(),
            0,
        );
        if len <= 1 || len > 1024 {
            return None;
        }
        let mut buf = vec![0u16; len as usize];
        let written = (apis.cert_name)(
            p_cert,
            CERT_NAME_SIMPLE_DISPLAY_TYPE,
            0,
            std::ptr::null(),
            buf.as_mut_ptr(),
            len,
        );
        if written <= 1 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..(written as usize - 1)]))
    }
}

enum VerifyOutcome {
    Verified {
        signer: Option<String>,
    },
    Unsigned,
    /// Present but not validating (expired, untrusted root, distrust, …) or a
    /// catalog that itself failed verification. Terminal: safe to cache.
    /// Maps to `SignatureStatus::Unknown`; distinct from outer `None`
    /// (transient API/IO failure, re-probed next cycle).
    Invalid,
}

/// Explicit distrust, a tampered digest or revocation must never be laundered
/// into "Verified" by consulting a second store.
fn is_hard_trust_failure(status: i32) -> bool {
    matches!(
        status,
        TRUST_E_EXPLICIT_DISTRUST | TRUST_E_BAD_DIGEST | CERT_E_REVOKED
    )
}

/// Known Microsoft leaf-certificate subjects (SimpleDisplay names), matched
/// case-insensitively after normalization. Unknown Microsoft subjects fall
/// back to plain "Signed" — never a false "Microsoft" badge. Extend this list
/// with evidence from the near-miss debug log in `is_microsoft_subject`.
const MICROSOFT_SUBJECTS: &[&str] = &[
    "microsoft windows",
    "microsoft windows publisher",
    "microsoft corporation",
    "microsoft windows hardware compatibility publisher",
    "microsoft windows hardware abstraction layer publisher",
    // The Visual C++ runtime that Windows ships in System32.
    "microsoft windows software compatibility publisher",
];

/// `CertGetNameStringW` returns SimpleDisplay names verbatim, including
/// trademark glyphs ("Microsoft® Windows® Publisher"); strip those and
/// collapse whitespace so exact allowlist matching actually matches.
fn normalize_subject(subject: &str) -> String {
    subject
        .chars()
        .filter(|c| !matches!(c, '®' | '™' | '©'))
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn is_microsoft_subject(subject: &str) -> bool {
    let normalized = normalize_subject(subject);
    if MICROSOFT_SUBJECTS.contains(&normalized.as_str()) {
        return true;
    }
    if normalized.contains("microsoft") {
        // Near-miss: mentions Microsoft but is not a known Microsoft subject.
        // Logged so real-world subjects can extend the allowlist with evidence.
        tracing::debug!(
            subject,
            "verified signer mentions microsoft but is not on the allowlist"
        );
    }
    false
}

/// Deterministic outcome → status mapping (no file I/O; may emit one debug
/// line via `is_microsoft_subject`), unit-tested in `mod tests`.
/// `Invalid` (terminal trust failure) and outer `None` (transient API/IO
/// failure) both render as `Unknown`; they differ only in cacheability.
fn classify_signature(outcome: Option<VerifyOutcome>) -> SignatureStatus {
    match outcome {
        Some(VerifyOutcome::Verified { signer }) => match signer.as_deref() {
            Some(subject) if is_microsoft_subject(subject) => SignatureStatus::Microsoft,
            _ => SignatureStatus::Signed,
        },
        Some(VerifyOutcome::Unsigned) => SignatureStatus::Unsigned,
        Some(VerifyOutcome::Invalid) | None => SignatureStatus::Unknown,
    }
}

/// Encode a calculated file hash as the NUL-terminated uppercase hex member tag
/// that Windows catalog files (`Inf2Cat`/`MakeCat`) store.
fn hash_member_tag_wide(hash: &[u8]) -> Vec<u16> {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut wide = Vec::with_capacity(hash.len() * 2 + 1);
    for &byte in hash {
        wide.push(u16::from(HEX[(byte >> 4) as usize]));
        wide.push(u16::from(HEX[(byte & 0x0f) as usize]));
    }
    wide.push(0);
    wide
}

enum CatalogProbe {
    /// At least one catalog contained the hash and verified cleanly.
    Verified(Option<String>),
    /// A catalog contained the hash, and verification returned a hard failure
    /// (revoked, tampered digest, explicit distrust) that must not be laundered
    /// by trying a weaker hash algorithm.
    HardInvalid,
    /// One or more catalogs contained the hash, but none validated cleanly.
    Invalid { last_status: i32 },
    /// No catalog contained the file's hash for this algorithm.
    NotFound,
    /// Transient API failure (could not acquire context or compute hash).
    Failed,
}

/// Probe all catalogs matching `h_file` under one hash algorithm (`sha256` or
/// legacy SHA-1).
fn probe_catalog_algorithm(
    apis: &'static CatApis,
    verify: WinVerifyTrustFn,
    h_file: HANDLE,
    wide_path: &[u16],
    sha256: bool,
) -> CatalogProbe {
    let mut admin = match CatalogAdmin::acquire(apis, sha256) {
        Ok(admin) => admin,
        Err(probe) => return probe,
    };
    let Some(mut hash) = admin.file_hash(h_file) else {
        return CatalogProbe::Failed;
    };
    let member_tag = hash_member_tag_wide(&hash);

    let mut saw_catalog = false;
    let mut last_status: i32 = 0;
    let mut probe_result = CatalogProbe::NotFound;

    while admin.next(&mut hash).is_some() {
        saw_catalog = true;
        let Some(ci) = admin.info() else {
            continue;
        };
        let mut cat_info = WintrustCatalogInfo {
            cb_struct: size_of::<WintrustCatalogInfo>() as u32,
            dw_catalog_version: 0,
            pcwsz_catalog_file_path: ci.wsz_catalog_file.as_ptr(),
            pcwsz_member_tag: member_tag.as_ptr(),
            pcwsz_member_file_path: wide_path.as_ptr(),
            h_member_file: h_file,
            pb_calculated_file_hash: hash.as_mut_ptr(),
            cb_calculated_file_hash: hash.len() as u32,
            pc_catalog_context: std::ptr::null_mut(),
            h_cat_admin: admin.context,
        };
        // SAFETY: `WTD_CHOICE_CATALOG` goes with this structure. It and the
        // strings, the hash and the contexts it refers to live until the end
        // of this iteration, and `check` is dropped before them.
        let (check, status) =
            unsafe { TrustCheck::run(verify, WTD_CHOICE_CATALOG, (&raw mut cat_info).cast()) };
        if status == ERROR_SUCCESS.0 as i32 {
            probe_result = CatalogProbe::Verified(extract_verified_signer(&check));
            break;
        }
        last_status = status;
        if is_hard_trust_failure(status) {
            probe_result = CatalogProbe::HardInvalid;
            break;
        }
    }

    match probe_result {
        CatalogProbe::NotFound if saw_catalog => CatalogProbe::Invalid { last_status },
        other => other,
    }
}

fn verify_catalog_signature_offline(
    path: &str,
    wide_path: &[u16],
    embedded_status: i32,
) -> Option<VerifyOutcome> {
    let apis = cat_apis()?;
    let verify = win_verify_trust_fn()?;
    let file = std::fs::File::open(path).ok()?;
    let h_file = file.raw();

    // Modern Windows 10/11 and WHQL driver catalogs store SHA-256 hashes only;
    // try SHA-256 first and fall back to legacy SHA-1 only if no SHA-256
    // catalog validated (or matched).
    let mut saw_invalid: Option<i32> = None;
    let mut saw_failure = false;
    for sha256 in [true, false] {
        match probe_catalog_algorithm(apis, verify, h_file, wide_path, sha256) {
            CatalogProbe::Verified(signer) => return Some(VerifyOutcome::Verified { signer }),
            CatalogProbe::HardInvalid => {
                tracing::warn!(
                    path,
                    embedded_status = format_args!("{embedded_status:#010x}"),
                    "catalog signature hard trust failure"
                );
                return Some(VerifyOutcome::Invalid);
            }
            CatalogProbe::Invalid { last_status } => {
                saw_invalid = Some(last_status);
            }
            CatalogProbe::NotFound => {}
            CatalogProbe::Failed => {
                saw_failure = true;
            }
        }
    }

    if let Some(status) = saw_invalid {
        // The file IS in a catalog, but no matching catalog validated.
        // Honest bucket: Unknown, with the codes logged for diagnosability.
        tracing::warn!(
            path,
            status = format_args!("{status:#010x}"),
            embedded_status = format_args!("{embedded_status:#010x}"),
            "catalog signature did not verify"
        );
        return Some(VerifyOutcome::Invalid);
    }
    if saw_failure {
        return None;
    }
    // No catalog contains this file hash. "Unsigned" is only honest when
    // the embedded check also positively reported "no signature present";
    // any other embedded failure means the file may be signed but not
    // validating, which is Unknown, not Unsigned.
    if embedded_status == TRUST_E_NOSIGNATURE {
        Some(VerifyOutcome::Unsigned)
    } else {
        tracing::warn!(
            path,
            embedded_status = format_args!("{embedded_status:#010x}"),
            "signature present but not validating (no catalog entry)"
        );
        Some(VerifyOutcome::Invalid)
    }
}

/// Whether `path` is a local file path safe to open for verification.
///
/// UNC paths (`\\server\share`, `//server/share`) and paths with `..`
/// traversal components are refused, so a remote or malicious path can never
/// trigger an SMB probe or escape its directory.
pub fn is_local_path(path: &str) -> bool {
    !(path.starts_with(r"\\") // UNC \\server\share
        || path.starts_with("//") // UNC //server/share (Win32 accepts '/')
        || path.contains(r"\..\") // mid-path traversal
        || path.contains("/../")
        || path.ends_with(r"\..") // trailing .. component
        || path.ends_with("/.."))
}

fn verify_offline(path: &str) -> Option<VerifyOutcome> {
    // The local-path guard lives in `probe_signature`, the only caller; here
    // only the existence check remains.
    if !std::path::Path::new(path).exists() {
        return None;
    }
    let verify = win_verify_trust_fn()?;
    let wide = wide(path);
    let mut file_info = WintrustFileInfo {
        cb_struct: size_of::<WintrustFileInfo>() as u32,
        pcwsz_file_path: wide.as_ptr(),
        h_file: HANDLE::default(),
        pg_known_subject: std::ptr::null(),
    };
    // SAFETY: `WTD_CHOICE_FILE` goes with this structure. It and the path it
    // points to outlive `check`.
    let (check, status) = unsafe { TrustCheck::run(verify, WTD_CHOICE_FILE, &mut file_info) };
    if status == ERROR_SUCCESS.0 as i32 {
        let signer = extract_verified_signer(&check);
        return Some(VerifyOutcome::Verified { signer });
    }
    drop(check);
    if is_hard_trust_failure(status) {
        // Explicit distrust, a tampered digest or revocation must never be
        // laundered into "Verified" by consulting a second store.
        tracing::warn!(
            path,
            status = format_args!("{status:#010x}"),
            "signature hard trust failure"
        );
        return Some(VerifyOutcome::Invalid);
    }
    // Many Windows PnP / third-party drivers (e.g. oem*.cat) are catalog-signed
    // rather than embedded-signed; fall back to Security Catalog verification.
    // The embedded status travels along so the catalog path can distinguish
    // "no signature anywhere" (Unsigned) from real trust failures (Unknown).
    // Propagate `None` if catalog verification could not be performed so
    // `SignatureStatus::Unknown` remains distinct from `Unsigned`.
    verify_catalog_signature_offline(path, &wide, status)
}

/// Size and modification time: they change when an update replaces a file.
type FileStamp = (u64, Option<SystemTime>);

/// `None` for a missing file and for a non-local path, which is never touched
/// (see [`is_local_path`]).
fn file_stamp(path: &str) -> Option<FileStamp> {
    if !is_local_path(path) {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()))
}

type SignatureCache = HashMap<String, (Option<FileStamp>, SignatureStatus)>;

/// Upper bound on cached signature results. A long-running session sees many
/// distinct files (every process image, every module); without a cap the map
/// grows without bound. When the cap is hit, half the entries — arbitrary
/// victims, since HashMap iteration order is unspecified — are dropped; a
/// cache miss only costs one re-verification.
const SIGNATURE_CACHE_CAP: usize = 4096;

static SIGNATURE_CACHE: Mutex<Option<SignatureCache>> = Mutex::new(None);

fn cache_key(path: &str) -> String {
    path.to_ascii_lowercase()
}

/// Single choke point for reading file signatures: every file access for
/// verification happens here, behind the same local-path guard, so a UNC path
/// can never trigger an SMB probe.
///
/// Returns the status plus whether it is cacheable: terminal outcomes
/// (Verified/Unsigned/Invalid and non-local paths) are stable and cached;
/// outer-`None` transient API/IO failures are re-probed next call.
fn probe_signature(path: &str) -> (SignatureStatus, bool) {
    if !is_local_path(path) {
        return (SignatureStatus::Unknown, true);
    }

    let outcome = verify_offline(path);
    if let Some(VerifyOutcome::Verified { signer: None }) = &outcome {
        tracing::warn!(
            path,
            "verified signature without extractable signer subject"
        );
    }
    if outcome.is_none() {
        // Transient API/IO failure — re-probed next cycle; debug-level only so
        // an inconclusive file does not spam the daily log every refresh.
        tracing::debug!(path, "signature status inconclusive (transient failure)");
    }
    let cacheable = outcome.is_some();
    let status = classify_signature(outcome);
    (status, cacheable)
}

/// Verify the Authenticode signature of the file at `path`, offline.
///
/// Embedded signatures are checked first; when none validates, Security
/// Catalog entries are probed (SHA-256 first, then legacy SHA-1). No network
/// access is performed and no UI is shown.
///
/// Results are cached process-wide by path + file size + mtime: an unchanged
/// file is not re-verified, a replaced file is. Terminal outcomes (verified,
/// unsigned, invalid, non-local path) are cached; transient API/IO failures
/// are re-probed on the next call.
pub fn verify_file_signature(path: &str) -> SignatureStatus {
    // Taken before the probe: a file replaced meanwhile is probed again.
    let stamp = file_stamp(path);
    let key = cache_key(path);
    {
        let guard = tm_core::sync::lock(&SIGNATURE_CACHE);
        if let Some((cached_stamp, cached)) = guard.as_ref().and_then(|map| map.get(&key))
            && *cached_stamp == stamp
        {
            return *cached;
        }
    }

    let (status, cacheable) = probe_signature(path);

    // Cache terminal outcomes (Verified/Unsigned/Invalid and non-local paths):
    // they are stable, so caching avoids re-hashing and re-verifying on every
    // refresh and logs each trust failure only once per file. Transient
    // API/IO failures (outer None) are deliberately not cached — they are
    // re-probed on the next cycle.
    if cacheable {
        let mut guard = tm_core::sync::lock(&SIGNATURE_CACHE);
        let map = guard.get_or_insert_with(HashMap::new);
        if map.len() >= SIGNATURE_CACHE_CAP && !map.contains_key(&key) {
            // Evict half the entries (arbitrary victims) to stay bounded.
            let old = std::mem::take(map);
            let skip = old.len() / 2;
            *map = old.into_iter().skip(skip).collect();
        }
        map.insert(key, (stamp, status));
    }
    status
}

/// Verify many files at once, so that [`verify_file_signature`] finds them in
/// the cache. A program easily loads hundreds of DLLs, and the first check of
/// each one reads the whole file.
pub fn warm_signature_cache(paths: &[&str]) {
    for_each_in_parallel(paths, |path| {
        verify_file_signature(path);
    });
}

/// Run `work` for every item on several threads, and return when all are done.
pub(super) fn for_each_in_parallel<T: Sync>(items: &[T], work: impl Fn(&T) + Sync) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    // Half the processors, so that a page being opened does not make the rest
    // of the desktop stutter.
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get() / 2)
        .clamp(1, 8);
    let next = AtomicUsize::new(0);
    let drain = || {
        while let Some(item) = items.get(next.fetch_add(1, Ordering::Relaxed)) {
            work(item);
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..threads {
            // Without the thread the others do its share.
            let _ = std::thread::Builder::new()
                .name("tm-signatures".into())
                .spawn_scoped(scope, drain);
        }
        drain();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_work_visits_every_item_once() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let items: Vec<AtomicU32> = (0..500).map(|_| AtomicU32::new(0)).collect();
        for_each_in_parallel(&items, |item| {
            item.fetch_add(1, Ordering::Relaxed);
        });
        assert!(items.iter().all(|item| item.load(Ordering::Relaxed) == 1));
    }

    #[test]
    fn classifies_signature_outcomes() {
        use SignatureStatus::*;
        assert_eq!(classify_signature(None), Unknown);
        assert_eq!(classify_signature(Some(VerifyOutcome::Invalid)), Unknown);
        assert_eq!(classify_signature(Some(VerifyOutcome::Unsigned)), Unsigned);
        assert_eq!(
            classify_signature(Some(VerifyOutcome::Verified { signer: None })),
            Signed
        );
        // Trademark glyphs and casing must not defeat the allowlist.
        assert_eq!(
            classify_signature(Some(VerifyOutcome::Verified {
                signer: Some("Microsoft® Windows® Publisher".to_string())
            })),
            Microsoft
        );
        assert_eq!(
            classify_signature(Some(VerifyOutcome::Verified {
                signer: Some("Microsoft Windows Hardware Compatibility Publisher".to_string())
            })),
            Microsoft
        );
        assert_eq!(
            classify_signature(Some(VerifyOutcome::Verified {
                signer: Some("Some Vendor GmbH".to_string())
            })),
            Signed
        );
        // Near-miss subjects must not earn the Microsoft badge.
        assert_eq!(
            classify_signature(Some(VerifyOutcome::Verified {
                signer: Some("microsoft-verify.example.com".to_string())
            })),
            Signed
        );
    }

    #[test]
    fn catalog_member_tag_is_uppercase_hex_utf16_with_nul() {
        let tag = hash_member_tag_wide(&[0x00, 0x0a, 0x9f, 0xff]);
        let expected: Vec<u16> = "000A9FFF\0".encode_utf16().collect();
        assert_eq!(tag, expected);
    }

    #[test]
    fn rejects_non_local_paths() {
        assert!(!is_local_path(r"\\server\share\drv.sys"));
        assert!(!is_local_path("//server/share/drv.sys"));
        assert!(!is_local_path(r"C:\drivers\..\secret.sys"));
        assert!(!is_local_path(r"C:\drivers\.."));
        assert!(!is_local_path("C:/drivers/../secret.sys"));
        assert!(!is_local_path("C:/drivers/.."));
        assert!(is_local_path(r"C:\Windows\System32\drivers\ACPI.sys"));
        assert!(is_local_path(r"C:\Vendor\drv.sys"));
    }

    #[test]
    fn cache_keys_are_case_insensitive_for_windows_paths() {
        assert_eq!(
            cache_key(r"C:\Windows\System32\drivers\ACPI.sys"),
            cache_key(r"c:\windows\system32\drivers\acpi.sys")
        );
    }

    #[test]
    fn hard_trust_failures_are_recognized() {
        assert!(is_hard_trust_failure(TRUST_E_EXPLICIT_DISTRUST));
        assert!(is_hard_trust_failure(TRUST_E_BAD_DIGEST));
        assert!(is_hard_trust_failure(CERT_E_REVOKED));
        assert!(!is_hard_trust_failure(TRUST_E_NOSIGNATURE));
        assert!(!is_hard_trust_failure(0));
    }

    #[test]
    fn normalize_subject_strips_trademark_glyphs_and_collapses_whitespace() {
        assert_eq!(
            normalize_subject("Microsoft® Windows® Publisher"),
            "microsoft windows publisher"
        );
        assert_eq!(
            normalize_subject("  Microsoft   Corporation  "),
            "microsoft corporation"
        );
        assert_eq!(normalize_subject("Some Vendor GmbH"), "some vendor gmbh");
    }

    /// Regression: results were kept by path alone, so a file replaced in
    /// place kept the old file's signature until the app was restarted.
    #[test]
    fn a_replaced_file_is_verified_again() {
        let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
        let path = std::env::temp_dir().join(format!("tm-sig-{}.sys", std::process::id()));
        std::fs::copy(format!(r"{system_root}\System32\ntdll.dll"), &path).unwrap();
        let text = path.to_str().unwrap();
        let signed = verify_file_signature(text);
        let again = verify_file_signature(text);
        std::fs::write(&path, b"not a driver").unwrap();
        let replaced = verify_file_signature(text);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(signed, SignatureStatus::Microsoft);
        assert_eq!(again, signed);
        assert_ne!(replaced, signed);
    }

    /// A non-local path is never touched: no file access, no SMB probe, and
    /// the result is cached as terminal.
    #[test]
    fn a_non_local_path_is_not_probed() {
        let unc = r"\\nonexistent-server-xyz\share\file.sys";
        assert_eq!(verify_file_signature(unc), SignatureStatus::Unknown);
        // Cached: a second call returns the same answer without re-probing.
        assert_eq!(verify_file_signature(unc), SignatureStatus::Unknown);
        // The stamp of a non-local path is always None.
        assert_eq!(file_stamp(unc), None);
    }

    /// A missing local file is a transient condition: it is not cached, so a
    /// file that appears later is verified on the next call.
    #[test]
    fn a_missing_file_is_not_cached() {
        let path = std::env::temp_dir().join(format!("tm-missing-{}.sys", std::process::id()));
        let text = path.to_str().unwrap();
        // Missing file: transient, not cached.
        let first = verify_file_signature(text);
        assert_eq!(first, SignatureStatus::Unknown);
        // The cache must not hold an entry for this path.
        {
            let guard = tm_core::sync::lock(&SIGNATURE_CACHE);
            assert!(
                guard
                    .as_ref()
                    .is_none_or(|map| !map.contains_key(&cache_key(text)))
            );
        }
    }
}
