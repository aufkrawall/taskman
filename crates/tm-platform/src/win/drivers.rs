//! Kernel driver / system module enumeration (`NtQuerySystemInformation(SystemModuleInformation)`)
//! with path normalization, version metadata, and offline Authenticode verification.

use crate::actions::{DriverSignatureStatus, KernelDriver, KernelDriverList};
use crate::win::services::map_status;
use crate::win::version;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;
use tm_core::error::{Result, TmError};
use tm_core::i18n::{self, K};
use tm_core::model::ServiceStatus;
use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS};
use windows::Win32::Foundation::{self, ERROR_SUCCESS, HANDLE, HWND, STATUS_INFO_LENGTH_MISMATCH};
use windows::Win32::Security::WinTrust;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Services as scm;
use windows::Win32::System::SystemInformation::GetWindowsDirectoryW;
use windows::core::{GUID, PCWSTR, s, w};

const SYSTEM_MODULE_INFORMATION: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(11);
const MAX_BUFFER_BYTES: usize = 16 * 1024 * 1024;

#[repr(C)]
#[derive(Clone, Copy)]
struct RtlProcessModuleInformation {
    section: usize,
    mapped_base: usize,
    image_base: usize,
    image_size: u32,
    flags: u32,
    load_order_index: u16,
    init_order_index: u16,
    load_count: u16,
    offset_to_file_name: u16,
    full_path_name: [u8; 256],
}

#[repr(C)]
struct RtlProcessModules {
    number_of_modules: u32,
    modules: [RtlProcessModuleInformation; 1],
}

#[repr(C)]
struct WintrustFileInfo {
    cb_struct: u32,
    pcwsz_file_path: *const u16,
    h_file: HANDLE,
    pg_known_subject: *const GUID,
}

#[repr(C)]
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
    *FN.get_or_init(|| unsafe {
        let lib = LoadLibraryW(w!("wintrust.dll")).ok()?;
        let proc = GetProcAddress(lib, s!("WinVerifyTrust"))?;
        Some(std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            WinVerifyTrustFn,
        >(proc))
    })
}

fn windows_dir() -> String {
    let mut buf = [0u16; 260];
    let len = unsafe { GetWindowsDirectoryW(Some(&mut buf)) } as usize;
    if len > 0 && len <= buf.len() {
        String::from_utf16_lossy(&buf[..len])
    } else {
        r"C:\Windows".to_string()
    }
}

fn normalize_driver_path(raw: &str, win_dir: &str) -> String {
    let trimmed = raw.trim().trim_matches('"');
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with(r"\\?\unc\") || lower.starts_with(r"\??\unc\") {
        // Verbatim/NT-native UNC: rewrite both to the Win32 UNC form so the
        // local-path guard rejects them identically (8-byte prefix either way).
        format!(r"\\{}", &trimmed[8..])
    } else if lower.starts_with(r"\\?\volume{") {
        // Volume-GUID verbatim path: keep the verbatim form so the guard
        // rejects it rather than misreading it as a relative path.
        trimmed.to_string()
    } else if lower.starts_with(r"\??\volume{") {
        // NT-native volume-GUID: rewrite to the verbatim form so the guard
        // rejects it identically (cached terminal Unknown, not re-probed).
        format!(r"\\?\{}", &trimmed[4..])
    } else if lower.starts_with(r"\\?\") {
        // Verbatim drive path: canonicalize to the plain drive form so the
        // local-path guard classifies it correctly.
        trimmed[4..].to_string()
    } else if let Some(rest) = trimmed.strip_prefix(r"\??\") {
        rest.to_string()
    } else if lower.starts_with(r"\systemroot\") {
        format!(r"{win_dir}\{}", &trimmed[12..])
    } else if lower.starts_with(r"systemroot\") {
        format!(r"{win_dir}\{}", &trimmed[11..])
    } else if lower.starts_with(r"%systemroot%\") {
        format!(r"{win_dir}\{}", &trimmed[13..])
    } else if lower.starts_with(r"system32\")
        || lower.starts_with(r"syswow64\")
        || lower.starts_with(r"\system32\")
    {
        let stripped = trimmed.trim_start_matches('\\');
        format!(r"{win_dir}\{stripped}")
    } else if !trimmed.contains(':') && !trimmed.starts_with(r"\\") {
        format!(r"{win_dir}\System32\drivers\{trimmed}")
    } else {
        trimmed.to_string()
    }
}

#[repr(C)]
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

unsafe impl Send for CatApis {}
unsafe impl Sync for CatApis {}

fn cat_apis() -> Option<&'static CatApis> {
    static APIS: OnceLock<Option<CatApis>> = OnceLock::new();
    APIS.get_or_init(|| unsafe {
        let lib = LoadLibraryW(w!("wintrust.dll")).ok()?;
        let acquire = std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            CryptCATAdminAcquireContextFn,
        >(GetProcAddress(lib, s!("CryptCATAdminAcquireContext"))?);
        let acquire2 = GetProcAddress(lib, s!("CryptCATAdminAcquireContext2")).map(|proc| {
            std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                CryptCATAdminAcquireContext2Fn,
            >(proc)
        });
        let release = std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            CryptCATAdminReleaseContextFn,
        >(GetProcAddress(lib, s!("CryptCATAdminReleaseContext"))?);
        let calc_hash = std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            CryptCATAdminCalcHashFromFileHandleFn,
        >(GetProcAddress(
            lib,
            s!("CryptCATAdminCalcHashFromFileHandle"),
        )?);
        let calc_hash2 =
            GetProcAddress(lib, s!("CryptCATAdminCalcHashFromFileHandle2")).map(|proc| {
                std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    CryptCATAdminCalcHashFromFileHandle2Fn,
                >(proc)
            });
        let enum_cat = std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            CryptCATAdminEnumCatalogFromHashFn,
        >(GetProcAddress(lib, s!("CryptCATAdminEnumCatalogFromHash"))?);
        let release_cat = std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            CryptCATAdminReleaseCatalogContextFn,
        >(GetProcAddress(
            lib,
            s!("CryptCATAdminReleaseCatalogContext"),
        )?);
        let cat_info = std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            CryptCATCatalogInfoFromContextFn,
        >(GetProcAddress(lib, s!("CryptCATCatalogInfoFromContext"))?);
        Some(CatApis {
            acquire,
            acquire2,
            release,
            calc_hash,
            calc_hash2,
            enum_cat,
            release_cat,
            cat_info,
        })
    })
    .as_ref()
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

unsafe impl Send for CertApis {}
unsafe impl Sync for CertApis {}

fn cert_apis() -> Option<&'static CertApis> {
    static APIS: OnceLock<Option<CertApis>> = OnceLock::new();
    APIS.get_or_init(|| unsafe {
        let wintrust = LoadLibraryW(w!("wintrust.dll")).ok()?;
        let crypt32 = LoadLibraryW(w!("crypt32.dll")).ok()?;
        let prov_data = std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            WTHelperProvDataFromStateDataFn,
        >(GetProcAddress(
            wintrust,
            s!("WTHelperProvDataFromStateData"),
        )?);
        let prov_signer = std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            WTHelperGetProvSignerFromChainFn,
        >(GetProcAddress(
            wintrust,
            s!("WTHelperGetProvSignerFromChain"),
        )?);
        let prov_cert = std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            WTHelperGetProvCertFromChainFn,
        >(GetProcAddress(
            wintrust,
            s!("WTHelperGetProvCertFromChain"),
        )?);
        let cert_name = std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            CertGetNameStringWFn,
        >(GetProcAddress(crypt32, s!("CertGetNameStringW"))?);
        Some(CertApis {
            prov_data,
            prov_signer,
            prov_cert,
            cert_name,
        })
    })
    .as_ref()
}

fn extract_verified_signer(state_data: HANDLE) -> Option<String> {
    if state_data.is_invalid() || state_data.0.is_null() {
        return None;
    }
    let apis = cert_apis()?;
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
    /// Maps to DriverSignatureStatus::Unknown; distinct from outer `None`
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
fn classify_signature(outcome: Option<VerifyOutcome>) -> DriverSignatureStatus {
    match outcome {
        Some(VerifyOutcome::Verified { signer }) => match signer.as_deref() {
            Some(subject) if is_microsoft_subject(subject) => DriverSignatureStatus::Microsoft,
            _ => DriverSignatureStatus::Signed,
        },
        Some(VerifyOutcome::Unsigned) => DriverSignatureStatus::Unsigned,
        Some(VerifyOutcome::Invalid) | None => DriverSignatureStatus::Unknown,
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
    apis: &CatApis,
    verify: WinVerifyTrustFn,
    h_file: HANDLE,
    wide_path: &[u16],
    sha256: bool,
) -> CatalogProbe {
    let mut cat_admin: isize = 0;
    let acquired = if sha256 {
        let Some(acquire2) = apis.acquire2 else {
            return CatalogProbe::NotFound;
        };
        unsafe {
            acquire2(
                &mut cat_admin,
                std::ptr::null(),
                w!("SHA256"),
                std::ptr::null(),
                0,
            )
        }
    } else {
        unsafe { (apis.acquire)(&mut cat_admin, std::ptr::null(), 0) }
    };
    if acquired == 0 {
        return CatalogProbe::Failed;
    }

    let mut hash_len: u32 = 0;
    if sha256 {
        let Some(calc_hash2) = apis.calc_hash2 else {
            unsafe {
                (apis.release)(cat_admin, 0);
            }
            return CatalogProbe::NotFound;
        };
        let _ = unsafe { calc_hash2(cat_admin, h_file, &mut hash_len, std::ptr::null_mut(), 0) };
    } else {
        let _ = unsafe { (apis.calc_hash)(h_file, &mut hash_len, std::ptr::null_mut(), 0) };
    }
    if hash_len == 0 || hash_len > 256 {
        unsafe {
            (apis.release)(cat_admin, 0);
        }
        return CatalogProbe::Failed;
    }

    let mut hash = vec![0u8; hash_len as usize];
    let hashed = if sha256 {
        let calc_hash2 = apis.calc_hash2.expect("checked above");
        unsafe { calc_hash2(cat_admin, h_file, &mut hash_len, hash.as_mut_ptr(), 0) }
    } else {
        unsafe { (apis.calc_hash)(h_file, &mut hash_len, hash.as_mut_ptr(), 0) }
    };
    if hashed == 0 {
        unsafe {
            (apis.release)(cat_admin, 0);
        }
        return CatalogProbe::Failed;
    }
    hash.truncate(hash_len as usize);
    let member_tag = hash_member_tag_wide(&hash);

    let mut prev_cat: isize = 0;
    let mut saw_catalog = false;
    let mut last_status: i32 = 0;
    let mut probe_result = CatalogProbe::NotFound;

    loop {
        // Passing a non-zero `prev_cat` frees that previous handle inside
        // `CryptCATAdminEnumCatalogFromHash`; only an early break needs an
        // explicit `CryptCATAdminReleaseCatalogContext`.
        let cat_ctx =
            unsafe { (apis.enum_cat)(cat_admin, hash.as_mut_ptr(), hash_len, 0, &mut prev_cat) };
        if cat_ctx == 0 {
            break;
        }
        saw_catalog = true;
        let mut ci: CatalogInfo = unsafe { zeroed() };
        ci.cb_struct = size_of::<CatalogInfo>() as u32;
        if unsafe { (apis.cat_info)(cat_ctx, &mut ci, 0) } != 0 {
            let mut cat_info = WintrustCatalogInfo {
                cb_struct: size_of::<WintrustCatalogInfo>() as u32,
                dw_catalog_version: 0,
                pcwsz_catalog_file_path: ci.wsz_catalog_file.as_ptr(),
                pcwsz_member_tag: member_tag.as_ptr(),
                pcwsz_member_file_path: wide_path.as_ptr(),
                h_member_file: h_file,
                pb_calculated_file_hash: hash.as_mut_ptr(),
                cb_calculated_file_hash: hash_len,
                pc_catalog_context: std::ptr::null_mut(),
                h_cat_admin: cat_admin,
            };
            let mut data: WintrustData = unsafe { zeroed() };
            data.cb_struct = size_of::<WintrustData>() as u32;
            data.dw_ui_choice = WTD_UI_NONE;
            data.fdw_revocation_checks = WTD_REVOKE_NONE;
            data.dw_union_choice = WTD_CHOICE_CATALOG;
            data.p_file = (&raw mut cat_info).cast();
            data.dw_state_action = WTD_STATEACTION_VERIFY;
            data.dw_prov_flags = WTD_CACHE_ONLY_URL_RETRIEVAL;

            let action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
            let status = unsafe { verify(HWND::default(), &action, (&raw mut data).cast()) };
            if status == ERROR_SUCCESS.0 as i32 {
                let signer = extract_verified_signer(data.h_wvt_state_data);
                data.dw_state_action = WTD_STATEACTION_CLOSE;
                unsafe {
                    let _ = verify(HWND::default(), &action, (&raw mut data).cast());
                    (apis.release_cat)(cat_admin, cat_ctx, 0);
                }
                probe_result = CatalogProbe::Verified(signer);
                break;
            }
            data.dw_state_action = WTD_STATEACTION_CLOSE;
            unsafe {
                let _ = verify(HWND::default(), &action, (&raw mut data).cast());
            }
            last_status = status;
            if is_hard_trust_failure(status) {
                unsafe {
                    (apis.release_cat)(cat_admin, cat_ctx, 0);
                }
                probe_result = CatalogProbe::HardInvalid;
                break;
            }
        }
        prev_cat = cat_ctx;
    }

    unsafe {
        (apis.release)(cat_admin, 0);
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
    use std::os::windows::io::AsRawHandle;
    let apis = cat_apis()?;
    let verify = win_verify_trust_fn()?;
    let file = std::fs::File::open(path).ok()?;
    let h_file = HANDLE(file.as_raw_handle());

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
                    "driver catalog signature hard trust failure"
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
            "driver catalog signature did not verify"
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
            "driver signature present but not validating (no catalog entry)"
        );
        Some(VerifyOutcome::Invalid)
    }
}

fn is_local_driver_path(path: &str) -> bool {
    !(path.starts_with(r"\\") // UNC \\server\share
        || path.starts_with("//") // UNC //server/share (Win32 accepts '/')
        || path.contains(r"\..\") // mid-path traversal
        || path.contains("/../")
        || path.ends_with(r"\..") // trailing .. component
        || path.ends_with("/.."))
}

fn verify_authenticode_offline(path: &str) -> Option<VerifyOutcome> {
    // The local-path guard lives in `probe_meta`, the only caller; here only
    // the existence check remains.
    if !std::path::Path::new(path).exists() {
        return None;
    }
    let verify = win_verify_trust_fn()?;
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let mut file_info = WintrustFileInfo {
        cb_struct: size_of::<WintrustFileInfo>() as u32,
        pcwsz_file_path: wide.as_ptr(),
        h_file: HANDLE::default(),
        pg_known_subject: std::ptr::null(),
    };
    let mut data: WintrustData = unsafe { zeroed() };
    data.cb_struct = size_of::<WintrustData>() as u32;
    data.dw_ui_choice = WTD_UI_NONE;
    data.fdw_revocation_checks = WTD_REVOKE_NONE;
    data.dw_union_choice = WTD_CHOICE_FILE;
    data.p_file = &mut file_info;
    data.dw_state_action = WTD_STATEACTION_VERIFY;
    data.dw_prov_flags = WTD_CACHE_ONLY_URL_RETRIEVAL;

    let action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    let status = unsafe { verify(HWND::default(), &action, (&raw mut data).cast()) };
    if status == ERROR_SUCCESS.0 as i32 {
        let signer = extract_verified_signer(data.h_wvt_state_data);
        data.dw_state_action = WTD_STATEACTION_CLOSE;
        unsafe {
            let _ = verify(HWND::default(), &action, (&raw mut data).cast());
        }
        return Some(VerifyOutcome::Verified { signer });
    }
    data.dw_state_action = WTD_STATEACTION_CLOSE;
    unsafe {
        let _ = verify(HWND::default(), &action, (&raw mut data).cast());
    }
    if is_hard_trust_failure(status) {
        // Explicit distrust, a tampered digest or revocation must never be
        // laundered into "Verified" by consulting a second store.
        tracing::warn!(
            path,
            status = format_args!("{status:#010x}"),
            "driver signature hard trust failure"
        );
        return Some(VerifyOutcome::Invalid);
    }
    // Many Windows PnP / third-party drivers (e.g. oem*.cat) are catalog-signed
    // rather than embedded-signed; fall back to Security Catalog verification.
    // The embedded status travels along so the catalog path can distinguish
    // "no signature anywhere" (Unsigned) from real trust failures (Unknown).
    // Propagate `None` if catalog verification could not be performed so
    // `DriverSignatureStatus::Unknown` remains distinct from `Unsigned`.
    verify_catalog_signature_offline(path, &wide, status)
}

fn is_core_module(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "ntoskrnl.exe"
            | "ntkrnlpa.exe"
            | "hal.dll"
            | "kd.dll"
            | "kdcom.dll"
            | "kdstub.dll"
            | "win32k.sys"
            | "win32kbase.sys"
            | "win32kfull.sys"
            | "clfs.sys"
            | "cng.sys"
            | "ci.dll"
    ) || lower.starts_with("mcupdate_")
}

#[derive(Clone)]
struct CachedDriverMeta {
    description: String,
    publisher: String,
    signature: DriverSignatureStatus,
}

/// Size and modification time: they change when an update replaces a file.
type FileStamp = (u64, Option<SystemTime>);

/// `None` for a missing file and for a non-local path, which is never touched
/// (see [`probe_meta`]).
fn file_stamp(path: &str) -> Option<FileStamp> {
    if !is_local_driver_path(path) {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()))
}

type MetaCache = HashMap<String, (Option<FileStamp>, CachedDriverMeta)>;

static META_CACHE: Mutex<Option<MetaCache>> = Mutex::new(None);

fn meta_cache_key(path: &str) -> String {
    path.to_ascii_lowercase()
}

fn lookup_or_probe_meta(path: &str) -> CachedDriverMeta {
    // Taken before the probe: a file replaced meanwhile is probed again.
    let stamp = file_stamp(path);
    let key = meta_cache_key(path);
    {
        let guard = tm_core::sync::lock(&META_CACHE);
        if let Some((cached_stamp, cached)) = guard.as_ref().and_then(|map| map.get(&key))
            && *cached_stamp == stamp
        {
            return cached.clone();
        }
    }

    let (meta, cacheable) = probe_meta(path);

    // Cache terminal outcomes (Verified/Unsigned/Invalid and non-local paths):
    // they are stable, so caching avoids re-hashing and re-verifying on every
    // refresh and logs each trust failure only once per file. Transient
    // API/IO failures (outer None) are deliberately not cached — they are
    // re-probed on the next cycle.
    if cacheable {
        let mut guard = tm_core::sync::lock(&META_CACHE);
        guard
            .get_or_insert_with(HashMap::new)
            .insert(key, (stamp, meta.clone()));
    }
    meta
}

/// Single choke point for reading driver files: apart from [`file_stamp`], every
/// file access for this feature (version query AND signature verification)
/// happens here, behind the same local-path guard, so a UNC ImagePath can never trigger an SMB
/// probe. The path itself stays visible in the UI; only metadata is withheld.
/// Returns the metadata plus whether it is cacheable: terminal outcomes
/// (Verified/Unsigned/Invalid and non-local paths) are stable and cached;
/// outer-`None` transient API/IO failures are re-probed next cycle.
fn probe_meta(path: &str) -> (CachedDriverMeta, bool) {
    if !is_local_driver_path(path) {
        return (
            CachedDriverMeta {
                description: String::new(),
                publisher: String::new(),
                signature: DriverSignatureStatus::Unknown,
            },
            true,
        );
    }

    let [description, publisher] = version::query(path);
    let outcome = verify_authenticode_offline(path);
    if let Some(VerifyOutcome::Verified { signer: None }) = &outcome {
        tracing::warn!(
            path,
            "verified driver signature without extractable signer subject"
        );
    }
    if outcome.is_none() {
        // Transient API/IO failure — re-probed next cycle; debug-level only so
        // an inconclusive driver does not spam the daily log every refresh.
        tracing::debug!(
            path,
            "driver signature status inconclusive (transient failure)"
        );
    }
    let cacheable = outcome.is_some();
    let signature = classify_signature(outcome);

    (
        CachedDriverMeta {
            description,
            publisher,
            signature,
        },
        cacheable,
    )
}

fn startup_type_label(start_type: scm::SERVICE_START_TYPE) -> &'static str {
    match start_type {
        scm::SERVICE_BOOT_START => i18n::tr(K::StartupBoot),
        scm::SERVICE_SYSTEM_START => i18n::tr(K::StartupSystem),
        scm::SERVICE_AUTO_START => i18n::tr(K::StartupAutomatic),
        scm::SERVICE_DEMAND_START => i18n::tr(K::StartupManual),
        scm::SERVICE_DISABLED => i18n::tr(K::StartupDisabled),
        _ => "—",
    }
}

fn clean_service_binary_path(raw: &str, win_dir: &str) -> String {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() {
        return String::new();
    }
    normalize_driver_path(trimmed, win_dir)
}

/// One module the kernel has mapped, as `SystemModuleInformation` reports it.
///
/// `base_address` is the loaded image base — the value Windows zeroes for
/// callers without administrator rights on Windows 11 24H2 and later. It is
/// kept distinguishable from "not loaded": a module only appears here when the
/// kernel has it mapped, so a zero base always means "not disclosed", never
/// "no address".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoadedKernelModule {
    pub name: String,
    pub path: String,
    pub base_address: u64,
}

fn query_system_modules(win_dir: &str) -> Vec<LoadedKernelModule> {
    let mut modules: Vec<LoadedKernelModule> = Vec::new();
    let mut size: u32 = 64 * 1024;
    let mut buf: Vec<u64> = Vec::new();
    loop {
        buf.resize((size as usize).div_ceil(8), 0);
        let mut needed = 0u32;
        let status = unsafe {
            NtQuerySystemInformation(
                SYSTEM_MODULE_INFORMATION,
                buf.as_mut_ptr().cast(),
                (buf.len() * 8) as u32,
                &mut needed,
            )
        };
        if status.is_ok() {
            break;
        }
        if status == STATUS_INFO_LENGTH_MISMATCH && (needed as usize) <= MAX_BUFFER_BYTES {
            size = needed.saturating_add(4096);
            continue;
        }
        return modules;
    }

    let base = buf.as_ptr().cast::<u8>();
    let header = unsafe { &*base.cast::<RtlProcessModules>() };
    let count = header.number_of_modules as usize;
    let modules_ptr = std::ptr::addr_of!(header.modules).cast::<RtlProcessModuleInformation>();
    let max_fit = (buf.len() * 8).saturating_sub(std::mem::offset_of!(RtlProcessModules, modules))
        / size_of::<RtlProcessModuleInformation>();
    let count = count.min(max_fit);

    for i in 0..count {
        let m = unsafe { *modules_ptr.add(i) };
        let nul = m
            .full_path_name
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(m.full_path_name.len());
        let raw_path = String::from_utf8_lossy(&m.full_path_name[..nul]).to_string();
        let name_offset = (m.offset_to_file_name as usize).min(nul);
        let name = String::from_utf8_lossy(&m.full_path_name[name_offset..nul]).to_string();
        let path = normalize_driver_path(&raw_path, win_dir);
        if !name.is_empty() {
            modules.push(LoadedKernelModule {
                name,
                path,
                base_address: m.image_base as u64,
            });
        }
    }
    modules
}

/// Every module the kernel currently has mapped, with the base address it was
/// loaded at.
///
/// This is the list that makes a driver's base address knowable at all: a
/// registered driver that is not loaded has no entry.
///
/// Windows 11 24H2 and later zero every `ImageBase` unless
/// `SeDebugPrivilege` is ENABLED in the calling token. Merely being elevated
/// is not enough — an administrator token holds the privilege disabled — and
/// the service deliberately keeps it disabled while idle, so the enumeration
/// takes the scoped guard itself. For an ordinary token the guard is a no-op
/// and the list comes back with zero addresses, which is why the caller
/// derives "addresses known" from the data instead of from its own elevation.
pub fn loaded_kernel_modules() -> Vec<LoadedKernelModule> {
    let _debug_privilege = super::process_ops::acquire_debug_privilege();
    let win_dir = windows_dir();
    let mut modules = query_system_modules(&win_dir);
    if !modules.is_empty() && modules.iter().all(|module| module.base_address == 0) {
        // A running kernel is never mapped at 0, so this is Windows withholding
        // the addresses rather than a machine without modules: either this
        // token cannot hold SeDebugPrivilege, or enabling it was refused.
        tracing::debug!(
            modules = modules.len(),
            "kernel module bases withheld by Windows (SeDebugPrivilege not enabled)"
        );
    }
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    modules.retain(|module| seen.insert(module.name.to_ascii_lowercase()));
    modules.sort_by_key(|module| module.name.to_ascii_lowercase());
    modules
}

fn query_service_config(mgr: scm::SC_HANDLE, svc_name: PCWSTR) -> (String, String) {
    let Ok(svc) = (unsafe { scm::OpenServiceW(mgr, svc_name, scm::SERVICE_QUERY_CONFIG) }) else {
        return ("—".to_string(), String::new());
    };
    let mut needed = 0u32;
    let _ = unsafe { scm::QueryServiceConfigW(svc, None, 0, &mut needed) };
    if needed == 0 {
        unsafe {
            let _ = scm::CloseServiceHandle(svc);
        }
        return ("—".to_string(), String::new());
    }
    let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
    let ok = unsafe {
        scm::QueryServiceConfigW(
            svc,
            Some(buf.as_mut_ptr().cast()),
            (buf.len() * 8) as u32,
            &mut needed,
        )
    };
    let result = if ok.is_ok() {
        let cfg = unsafe { &*buf.as_ptr().cast::<scm::QUERY_SERVICE_CONFIGW>() };
        let startup = startup_type_label(cfg.dwStartType).to_string();
        let bin_path = if cfg.lpBinaryPathName.is_null() {
            String::new()
        } else {
            unsafe { cfg.lpBinaryPathName.to_string().unwrap_or_default() }
        };
        (startup, bin_path)
    } else {
        ("—".to_string(), String::new())
    };
    unsafe {
        let _ = scm::CloseServiceHandle(svc);
    }
    result
}

/// The module names an SCM driver row can match, in order: the file name of its
/// `ImagePath`, then `<service name>.sys`.
///
/// `SystemModuleInformation` names files, not services, and a driver's
/// `ImagePath` may be missing or disagree with the module's file name, so the
/// service name is the fallback rather than the only key.
fn driver_module_keys(path: &str, service_name: &str) -> [String; 2] {
    [
        path.rsplit(['\\', '/'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase(),
        format!("{}.sys", service_name.to_ascii_lowercase()),
    ]
}

pub fn list_kernel_drivers() -> Result<KernelDriverList> {
    list_kernel_drivers_with_bases(None)
}

/// Enumerate every registered driver plus every loaded kernel module.
///
/// `loaded` is a module list a privileged caller already read — the
/// authenticated broker, for the default unelevated GUI. `None` reads it in
/// this process through [`loaded_kernel_modules`], which only yields real base
/// addresses when the token can enable `SeDebugPrivilege`; the list itself (and
/// every non-address column) is the same either way, because
/// `SystemModuleInformation` reports paths to everyone.
pub fn list_kernel_drivers_with_bases(
    loaded: Option<&[LoadedKernelModule]>,
) -> Result<KernelDriverList> {
    use windows::Win32::Foundation::ERROR_MORE_DATA;

    // The module map is the authority on whether addresses are real: a running
    // kernel is never mapped at 0, so an all-zero map is Windows withholding
    // them. Deriving it from the data keeps elevation, the service and unusual
    // tokens from having to be modelled here, and a zero base then means
    // "not mapped" only when this flag holds.
    let win_dir = windows_dir();
    let modules: Vec<LoadedKernelModule> = match loaded {
        Some(modules) => modules.to_vec(),
        None => loaded_kernel_modules(),
    };
    let base_addresses_known = modules.iter().any(|module| module.base_address != 0);
    let loaded_mods: HashMap<String, (String, u64, String)> = modules
        .into_iter()
        .map(|module| {
            (
                module.name.to_ascii_lowercase(),
                (module.name, module.base_address, module.path),
            )
        })
        .collect();

    // Modules that belong to a registered driver. Several drivers can share one
    // file (`wudfrd.sys`, `vmswitch.sys`), so a match does not use a module up.
    let mut registered: HashSet<String> = HashSet::new();

    let mgr = unsafe {
        scm::OpenSCManagerW(
            PCWSTR::null(),
            PCWSTR::null(),
            scm::SC_MANAGER_ENUMERATE_SERVICE,
        )
    }
    .map_err(|e| TmError::platform("OpenSCManagerW", e.to_string()))?;

    let mut needed = 0u32;
    let mut returned = 0u32;
    let _ = unsafe {
        scm::EnumServicesStatusExW(
            mgr,
            scm::SC_ENUM_PROCESS_INFO,
            scm::SERVICE_DRIVER,
            scm::SERVICE_STATE_ALL,
            None,
            &mut needed,
            &mut returned,
            None,
            PCWSTR::null(),
        )
    };

    let mut buf = super::aligned::AlignedBuf::zeroed(0);
    let mut ok = false;
    for _ in 0..4 {
        if needed == 0 {
            ok = true;
            break;
        }
        buf = super::aligned::AlignedBuf::zeroed(needed as usize + 8192);
        returned = 0;
        let res = unsafe {
            scm::EnumServicesStatusExW(
                mgr,
                scm::SC_ENUM_PROCESS_INFO,
                scm::SERVICE_DRIVER,
                scm::SERVICE_STATE_ALL,
                Some(buf.as_mut_slice()),
                &mut needed,
                &mut returned,
                None,
                PCWSTR::null(),
            )
        };
        match res {
            Ok(()) => {
                ok = true;
                break;
            }
            Err(e) if e.code() == ERROR_MORE_DATA.to_hresult() => continue,
            Err(e) => {
                unsafe {
                    let _ = scm::CloseServiceHandle(mgr);
                }
                return Err(TmError::platform("EnumServicesStatusExW", e.to_string()));
            }
        }
    }

    if !ok {
        // The list outgrew the buffer every time. Going on without it would
        // show registered drivers as missing.
        unsafe {
            let _ = scm::CloseServiceHandle(mgr);
        }
        return Err(TmError::platform(
            "EnumServicesStatusExW",
            "the driver list kept changing while it was read",
        ));
    }

    let mut out = Vec::with_capacity(returned as usize + loaded_mods.len());
    if returned > 0 {
        let entries = unsafe {
            std::slice::from_raw_parts(
                buf.as_ptr().cast::<scm::ENUM_SERVICE_STATUS_PROCESSW>(),
                returned as usize,
            )
        };
        for entry in entries {
            let service_name = unsafe { entry.lpServiceName.to_string().unwrap_or_default() };
            let display_name = unsafe { entry.lpDisplayName.to_string().unwrap_or_default() };
            let status = map_status(entry.ServiceStatusProcess.dwCurrentState.0);
            let can_stop =
                (entry.ServiceStatusProcess.dwControlsAccepted & scm::SERVICE_ACCEPT_STOP) != 0;
            let (startup_type, raw_bin_path) =
                query_service_config(mgr, PCWSTR(entry.lpServiceName.0));
            let mut path = clean_service_binary_path(&raw_bin_path, &win_dir);

            let mut base_address = 0u64;
            let hit = driver_module_keys(&path, &service_name)
                .into_iter()
                .find_map(|key| loaded_mods.get(&key).map(|module| (key, module)));
            if let Some((key, (_, loaded_base, loaded_path))) = hit {
                base_address = *loaded_base;
                if path.is_empty() {
                    path = loaded_path.clone();
                }
                registered.insert(key);
            }

            let meta = if !path.is_empty() {
                lookup_or_probe_meta(&path)
            } else {
                CachedDriverMeta {
                    description: String::new(),
                    publisher: String::new(),
                    signature: DriverSignatureStatus::Unknown,
                }
            };

            let name = if !display_name.is_empty() {
                display_name
            } else {
                service_name.clone()
            };
            let is_core = is_core_module(path.rsplit('\\').next().unwrap_or(&service_name));

            out.push(KernelDriver {
                name,
                service_name,
                status,
                startup_type,
                can_stop,
                base_address,
                path,
                description: meta.description,
                publisher: meta.publisher,
                signature: meta.signature,
                is_core,
            });
        }
    }

    unsafe {
        let _ = scm::CloseServiceHandle(mgr);
    }

    // Append loaded kernel modules not registered as SCM drivers (e.g. ntoskrnl.exe, hal.dll).
    for (key, (name, base_address, path)) in loaded_mods {
        if registered.contains(&key) {
            continue;
        }
        let meta = lookup_or_probe_meta(&path);
        let is_core = is_core_module(&name);
        out.push(KernelDriver {
            name: name.clone(),
            service_name: String::new(),
            status: ServiceStatus::Running,
            startup_type: if is_core {
                i18n::tr(K::StartupCore).to_string()
            } else {
                "—".to_string()
            },
            can_stop: false,
            base_address,
            path,
            description: meta.description,
            publisher: meta.publisher,
            signature: meta.signature,
            is_core,
        });
    }

    out.sort_by_key(|a| a.name.to_ascii_lowercase());
    Ok(KernelDriverList {
        drivers: out,
        base_addresses_known,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_kernel_driver_paths() {
        let win = r"C:\Windows";
        assert_eq!(
            normalize_driver_path(r"\SystemRoot\system32\drivers\ACPI.sys", win),
            r"C:\Windows\system32\drivers\ACPI.sys"
        );
        assert_eq!(
            normalize_driver_path(r"\??\C:\Program Files\Vendor\drv.sys", win),
            r"C:\Program Files\Vendor\drv.sys"
        );
        assert_eq!(
            normalize_driver_path("foo.sys", win),
            r"C:\Windows\System32\drivers\foo.sys"
        );
        assert_eq!(
            normalize_driver_path(r"system32\drivers\ucx01000.sys", win),
            r"C:\Windows\system32\drivers\ucx01000.sys"
        );
        assert_eq!(
            normalize_driver_path(r"System32\DRIVERS\ACPI.sys", win),
            r"C:\Windows\System32\DRIVERS\ACPI.sys"
        );
    }

    #[test]
    fn module_keys_match_the_image_path_then_the_service_name() {
        // The normal case: the SCM ImagePath names the same file the module
        // list reports, so the file-name key matches directly.
        assert_eq!(
            driver_module_keys(r"C:\Windows\System32\drivers\ACPI.sys", "ACPI"),
            ["acpi.sys".to_string(), "acpi.sys".to_string()]
        );
        // A missing ImagePath leaves only the service-name fallback, which is
        // the key that finds `<service>.sys` in the module list.
        assert_eq!(
            driver_module_keys("", "Disk"),
            [String::new(), "disk.sys".to_string()]
        );
        // An ImagePath that disagrees with the module's file name still finds
        // it under the service name, and the file-name key never does.
        assert_eq!(
            driver_module_keys(r"C:\Vendor\Other Name.sys", "Vendor Driver"),
            [
                "other name.sys".to_string(),
                "vendor driver.sys".to_string()
            ]
        );
        // Forward-slash paths must not defeat the file-name split.
        assert_eq!(
            driver_module_keys("C:/Windows/System32/drivers/rdbss.sys", "rdbss")[0],
            "rdbss.sys"
        );
    }

    /// The kernel list is the source both the elevated GUI and the broker read:
    /// it must name every entry and never repeat a module.
    #[test]
    fn loaded_kernel_modules_are_named_and_unique() {
        let modules = loaded_kernel_modules();
        assert!(
            !modules.is_empty(),
            "SystemModuleInformation returned no modules"
        );
        let mut seen = std::collections::HashSet::new();
        for module in &modules {
            assert!(!module.name.is_empty(), "unnamed module: {module:?}");
            assert!(!module.path.is_empty(), "pathless module: {module:?}");
            assert!(
                seen.insert(module.name.to_ascii_lowercase()),
                "duplicate module: {module:?}"
            );
        }
        assert!(
            modules
                .iter()
                .any(|module| module.name.eq_ignore_ascii_case("ntoskrnl.exe")),
            "the kernel itself is missing from {modules:?}"
        );
    }

    /// The join is the whole point of the brokered path: a module map read by a
    /// privileged caller turns into base addresses on the SCM rows that own
    /// those modules, while this process never sees an address of its own.
    #[test]
    fn a_supplied_module_map_fills_the_base_addresses() {
        // What the broker sends: the kernel's list, with real addresses.
        let privileged: Vec<LoadedKernelModule> = loaded_kernel_modules()
            .into_iter()
            .enumerate()
            .map(|(index, module)| LoadedKernelModule {
                base_address: 0xFFFF_F800_0000_0000 + (index as u64 * 0x1000),
                ..module
            })
            .collect();
        let list = list_kernel_drivers_with_bases(Some(&privileged)).expect("driver list");
        assert!(
            list.base_addresses_known,
            "a supplied module map is a disclosed answer"
        );
        assert!(
            list.drivers.iter().any(|driver| driver.base_address != 0),
            "no SCM row picked up a supplied base address"
        );
        // Regression: drivers sharing one file (Tcpip and Tcpip6, for one) all
        // have its address; only the first used to, and a running driver was
        // then called "not loaded".
        for driver in &list.drivers {
            let [file_name, _] = driver_module_keys(&driver.path, &driver.service_name);
            if let Some(module) = privileged
                .iter()
                .find(|module| module.name.eq_ignore_ascii_case(&file_name))
            {
                assert_eq!(driver.base_address, module.base_address, "{driver:?}");
            }
        }
        // ... and each module without a service is listed once.
        let mut unregistered = HashSet::new();
        for driver in list.drivers.iter().filter(|d| d.service_name.is_empty()) {
            assert!(
                unregistered.insert(&driver.name),
                "{driver:?} is listed twice"
            );
        }
        // Only rows whose module is in the supplied map may carry an address,
        // and the module list keys them by file name.
        for driver in list
            .drivers
            .iter()
            .filter(|driver| driver.base_address != 0)
        {
            let file_name = driver
                .path
                .rsplit('\\')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            let service_module = format!("{}.sys", driver.service_name);
            assert!(
                privileged
                    .iter()
                    .any(|module| module.name.eq_ignore_ascii_case(&file_name)
                        || module.name.eq_ignore_ascii_case(&service_module)),
                "row {} carries a base address no supplied module matches",
                driver.name
            );
        }
        // Rows that exist only as loaded modules come straight from that map, so
        // they always carry an address — the kernel itself is one of them.
        assert!(
            list.drivers
                .iter()
                .filter(|driver| driver.service_name.is_empty())
                .all(|driver| driver.base_address != 0),
            "an appended module row lost its base address"
        );
        assert!(
            list.drivers
                .iter()
                .any(|driver| driver.name.eq_ignore_ascii_case("ntoskrnl.exe")),
            "the kernel itself is missing from the driver list"
        );
    }

    /// The regression this page was reported for twice: Windows 11 24H2 zeroes
    /// every `ImageBase` unless `SeDebugPrivilege` is enabled, so a map can come
    /// back complete and still carry no addresses. That must read as "unknown",
    /// never as "no driver is loaded" — and no row may keep a stale address.
    #[test]
    fn an_undisclosed_module_map_leaves_the_addresses_unknown() {
        let withheld: Vec<LoadedKernelModule> = loaded_kernel_modules()
            .into_iter()
            .map(|module| LoadedKernelModule {
                base_address: 0,
                ..module
            })
            .collect();
        assert!(!withheld.is_empty(), "no modules to withhold");
        let list = list_kernel_drivers_with_bases(Some(&withheld)).expect("driver list");
        assert!(
            !list.base_addresses_known,
            "an all-zero module map must not count as disclosed"
        );
        assert!(
            list.drivers.iter().all(|driver| driver.base_address == 0),
            "an undisclosed map must not leave an address behind"
        );
        // The rows themselves are untouched: the column is unknown, not the list.
        assert!(
            list.drivers
                .iter()
                .any(|driver| driver.name.eq_ignore_ascii_case("ntoskrnl.exe")),
            "the kernel itself is still enumerated"
        );
    }

    /// Regression: results were kept by path alone, so a driver replaced in
    /// place kept the old file's signature until the app was restarted.
    #[test]
    fn a_replaced_file_is_verified_again() {
        let path = std::env::temp_dir().join(format!("tm-driver-{}.sys", std::process::id()));
        std::fs::copy(format!(r"{}\System32\ntdll.dll", windows_dir()), &path).unwrap();
        let text = path.to_str().unwrap();
        let signed = lookup_or_probe_meta(text).signature;
        let again = lookup_or_probe_meta(text).signature;
        std::fs::write(&path, b"not a driver").unwrap();
        let replaced = lookup_or_probe_meta(text).signature;
        std::fs::remove_file(&path).unwrap();
        assert_eq!(signed, DriverSignatureStatus::Microsoft);
        assert_eq!(again, signed);
        assert_ne!(replaced, signed);
    }

    #[test]
    fn identifies_core_kernel_modules() {
        assert!(is_core_module("ntoskrnl.exe"));
        assert!(is_core_module("HAL.DLL"));
        assert!(is_core_module("win32kfull.sys"));
        assert!(is_core_module("mcupdate_AuthenticAMD.dll"));
        assert!(!is_core_module("nvlddmkm.sys"));
    }

    #[test]
    fn canonicalizes_verbatim_paths() {
        let win = r"C:\Windows";
        assert_eq!(
            normalize_driver_path(r"\\?\C:\Vendor\drv.sys", win),
            r"C:\Vendor\drv.sys"
        );
        // Both UNC spellings are rewritten to the Win32 UNC form so the
        // local-path guard rejects them identically.
        assert_eq!(
            normalize_driver_path(r"\\?\UNC\server\share\drv.sys", win),
            r"\\server\share\drv.sys"
        );
        assert!(!is_local_driver_path(&normalize_driver_path(
            r"\\?\UNC\server\share\drv.sys",
            win
        )));
        // NT-native UNC is rewritten to the same Win32 UNC form (guard rejects both).
        assert_eq!(
            normalize_driver_path(r"\??\UNC\server\share\drv.sys", win),
            r"\\server\share\drv.sys"
        );
        assert!(!is_local_driver_path(&normalize_driver_path(
            r"\??\UNC\server\share\drv.sys",
            win
        )));
        // Volume-GUID verbatim paths stay verbatim so the guard rejects them.
        assert_eq!(
            normalize_driver_path(
                r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\drv.sys",
                win
            ),
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\drv.sys"
        );
        // NT-native volume-GUID is rewritten to the verbatim form (guard rejects both).
        assert_eq!(
            normalize_driver_path(
                r"\??\Volume{12345678-1234-1234-1234-123456789abc}\drv.sys",
                win
            ),
            r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\drv.sys"
        );
        assert!(!is_local_driver_path(&normalize_driver_path(
            r"\??\Volume{12345678-1234-1234-1234-123456789abc}\drv.sys",
            win
        )));
    }

    #[test]
    fn rejects_non_local_driver_paths() {
        assert!(!is_local_driver_path(r"\\server\share\drv.sys"));
        assert!(!is_local_driver_path("//server/share/drv.sys"));
        assert!(!is_local_driver_path(r"C:\drivers\..\secret.sys"));
        assert!(!is_local_driver_path(r"C:\drivers\.."));
        assert!(!is_local_driver_path("C:/drivers/../secret.sys"));
        assert!(!is_local_driver_path("C:/drivers/.."));
        assert!(is_local_driver_path(
            r"C:\Windows\System32\drivers\ACPI.sys"
        ));
        assert!(is_local_driver_path(r"C:\Vendor\drv.sys"));
    }

    #[test]
    fn classifies_signature_outcomes() {
        use DriverSignatureStatus::*;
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
    fn meta_cache_keys_are_case_insensitive_for_windows_paths() {
        assert_eq!(
            meta_cache_key(r"C:\Windows\System32\drivers\ACPI.sys"),
            meta_cache_key(r"c:\windows\system32\drivers\acpi.sys")
        );
    }

    #[test]
    fn rtl_process_modules_offset_accounts_for_alignment_padding() {
        assert_eq!(
            std::mem::offset_of!(RtlProcessModules, modules),
            std::mem::align_of::<RtlProcessModuleInformation>()
        );
    }
}
