//! SIDs, access tokens and security descriptors.

use windows::Win32::Foundation::{ERROR_SUCCESS, HANDLE, HLOCAL, LUID, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW, GetSecurityInfo,
    SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows::Win32::Security::{
    AdjustTokenPrivileges, DACL_SECURITY_INFORMATION, GetLengthSid, GetTokenInformation,
    ImpersonateLoggedOnUser, LUID_AND_ATTRIBUTES, LookupAccountSidW, LookupPrivilegeValueW,
    OBJECT_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    RevertToSelf, SE_PRIVILEGE_ENABLED, SECURITY_ATTRIBUTES, SID_AND_ATTRIBUTES, SID_NAME_USE,
    SetFileSecurityW, SetTokenInformation, TOKEN_ADJUST_PRIVILEGES, TOKEN_ELEVATION, TOKEN_GROUPS,
    TOKEN_INFORMATION_CLASS, TOKEN_MANDATORY_LABEL, TOKEN_PRIVILEGES, TOKEN_PRIVILEGES_ATTRIBUTES,
    TOKEN_QUERY, TOKEN_USER, TokenGroups, TokenIntegrityLevel, TokenUser,
};
use windows::Win32::System::Pipes::ImpersonateNamedPipeClient;
use windows::Win32::System::SystemServices::SE_GROUP_ENABLED;
use windows::Win32::System::Threading::OpenThreadToken;
use windows::core::{Error, PCWSTR, PWSTR, Result};

use super::api::{GetCurrentProcess, GetCurrentThread, GetLastError};
use super::buffer::{AlignedBuf, Pod, pod, zeroed};
use super::handle::{OwnedHandle, RawWin32, open_process_token, own};

pod! { SID_AND_ATTRIBUTES, TOKEN_ELEVATION, TOKEN_MANDATORY_LABEL, TOKEN_USER }

/// The largest SID Windows defines: 8 header bytes and 15 sub-authorities.
const MAX_SID_BYTES: usize = 8 + 15 * 4;

/// An owned copy of a SID whose length has been checked against its header.
#[derive(Clone, PartialEq, Eq)]
pub struct Sid(AlignedSid);

/// `u32` words, because sub-authorities are read as such.
#[derive(Clone, PartialEq, Eq)]
struct AlignedSid(Vec<u32>);

/// The account a SID belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub name: String,
    pub domain: String,
    pub kind: SID_NAME_USE,
}

impl Sid {
    /// Copy the SID at the start of `bytes`. `None` unless the whole SID its
    /// header describes is there.
    fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let (&[revision, count], _) = bytes.split_first_chunk::<2>()?;
        let length = 8 + usize::from(count) * 4;
        if revision != 1 || length > MAX_SID_BYTES {
            return None;
        }
        let (words, _) = bytes.get(..length)?.as_chunks::<4>();
        Some(Self(AlignedSid(
            words.iter().map(|word| u32::from_ne_bytes(*word)).collect(),
        )))
    }

    /// Parse the text form, such as `S-1-5-18`.
    pub fn parse(text: &str) -> Option<Self> {
        let text = super::wide(text);
        let mut sid = PSID::default();
        // SAFETY: `text` is NUL-terminated. On success `sid` points to a valid
        // SID on the local heap, which is copied and then freed exactly once.
        unsafe {
            ConvertStringSidToSidW(PCWSTR(text.as_ptr()), &mut sid).ok()?;
            let length = GetLengthSid(sid) as usize;
            let copy = Self::from_bytes(std::slice::from_raw_parts(sid.0.cast::<u8>(), length));
            let _ = LocalFree(Some(HLOCAL(sid.0)));
            copy
        }
    }

    fn as_psid(&self) -> PSID {
        PSID(self.0.0.as_ptr().cast_mut().cast())
    }

    /// The last number, which is the level in a mandatory-label SID.
    fn last_part(&self) -> Option<u32> {
        // The first two words are the header.
        self.0.0.get(2..)?.last().copied()
    }

    /// The text form, such as `S-1-5-18`.
    pub fn to_text(&self) -> Result<String> {
        let mut text = PWSTR::null();
        // SAFETY: `self` holds a complete SID, which is only read. On success
        // `text` is a NUL-terminated string on the local heap, which is copied
        // and then freed exactly once.
        unsafe {
            ConvertSidToStringSidW(self.as_psid(), &mut text)?;
            let copy = text.to_string();
            let _ = LocalFree(Some(HLOCAL(text.0.cast())));
            Ok(copy?)
        }
    }

    /// Ask Windows for the account. This can go to a domain controller.
    pub fn account(&self) -> Result<Account> {
        let mut kind = SID_NAME_USE::default();
        let (mut name_length, mut domain_length) = (0u32, 0u32);
        // SAFETY: `self` holds a complete SID. Without buffers the call only
        // reports the lengths it needs, and always fails.
        let _ = unsafe {
            LookupAccountSidW(
                None,
                self.as_psid(),
                None,
                &mut name_length,
                None,
                &mut domain_length,
                &mut kind,
            )
        };
        let mut name = vec![0u16; name_length.max(1) as usize];
        let mut domain = vec![0u16; domain_length.max(1) as usize];
        name_length = name.len() as u32;
        domain_length = domain.len() as u32;
        // SAFETY: as above, and each length is the capacity of its buffer.
        unsafe {
            LookupAccountSidW(
                None,
                self.as_psid(),
                Some(PWSTR(name.as_mut_ptr())),
                &mut name_length,
                Some(PWSTR(domain.as_mut_ptr())),
                &mut domain_length,
                &mut kind,
            )?;
        }
        Ok(Account {
            name: super::from_wide(&name),
            domain: super::from_wide(&domain),
            kind,
        })
    }
}

/// `GetTokenInformation` for a fixed-size class.
pub fn token_information<T: Pod>(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> Result<T> {
    let mut value: T = zeroed();
    let mut returned = 0u32;
    // SAFETY: the pointer and the size describe `value`.
    unsafe {
        GetTokenInformation(
            token,
            class,
            Some((&raw mut value).cast()),
            size_of::<T>() as u32,
            &mut returned,
        )
    }
    .map(|()| value)
}

/// `SetTokenInformation` for a class that takes one number.
pub fn set_token_value(token: HANDLE, class: TOKEN_INFORMATION_CLASS, value: u32) -> Result<()> {
    // SAFETY: the pointer and the size describe `value`, which is only read.
    unsafe {
        SetTokenInformation(
            token,
            class,
            (&raw const value).cast(),
            size_of::<u32>() as u32,
        )
    }
}

/// The user a token belongs to.
pub fn token_user(token: HANDLE) -> Result<Sid> {
    // Large enough for the header and any SID, so there is no size probe.
    let mut buf = AlignedBuf::zeroed(size_of::<TOKEN_USER>() + MAX_SID_BYTES);
    let mut returned = 0u32;
    // SAFETY: the pointer and the length describe the buffer.
    unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            buf.len() as u32,
            &mut returned,
        )?;
    }
    buf.record::<TOKEN_USER>(0)
        .and_then(|user| buf.tail(user.User.Sid.0.cast_const().cast()))
        .and_then(Sid::from_bytes)
        .ok_or_else(|| {
            Error::new(
                windows::Win32::Foundation::ERROR_INVALID_SID.to_hresult(),
                "the token user has no valid SID",
            )
        })
}

/// `GetTokenInformation` for a class whose size varies.
fn token_records(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> Result<AlignedBuf> {
    let mut needed = 0u32;
    loop {
        let mut buf = AlignedBuf::zeroed(needed as usize);
        // SAFETY: the pointer and the length describe the buffer, which may be
        // empty.
        let result = unsafe {
            GetTokenInformation(
                token,
                class,
                (needed != 0).then(|| buf.as_mut_ptr().cast()),
                needed,
                &mut needed,
            )
        };
        match result {
            Ok(()) => return Ok(buf),
            // The size is new information only if it grew.
            Err(_) if needed as usize > buf.len() => {}
            Err(error) => return Err(error),
        }
    }
}

fn invalid_sid(what: &str) -> Error {
    Error::new(
        windows::Win32::Foundation::ERROR_INVALID_SID.to_hresult(),
        what,
    )
}

/// How a token holds a group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupState {
    Absent,
    /// Listed, but only to deny access. This is how UAC leaves Administrators
    /// in the everyday token of an administrator.
    Disabled,
    Enabled,
}

pub fn token_group(token: HANDLE, group: &Sid) -> Result<GroupState> {
    let buf = token_records(token, TokenGroups)?;
    let count: u32 = *buf
        .record(0)
        .ok_or_else(|| invalid_sid("the token lists no groups"))?;
    let first = std::mem::offset_of!(TOKEN_GROUPS, Groups);
    for index in 0..count as usize {
        let entry = buf
            .record::<SID_AND_ATTRIBUTES>(first + index * size_of::<SID_AND_ATTRIBUTES>())
            .ok_or_else(|| invalid_sid("the token's group list is cut off"))?;
        let sid = buf
            .tail(entry.Sid.0.cast_const().cast())
            .and_then(Sid::from_bytes)
            .ok_or_else(|| invalid_sid("a token group has no valid SID"))?;
        if sid == *group {
            return Ok(if entry.Attributes & SE_GROUP_ENABLED as u32 != 0 {
                GroupState::Enabled
            } else {
                GroupState::Disabled
            });
        }
    }
    Ok(GroupState::Absent)
}

/// The integrity level of a token, as one of the `SECURITY_MANDATORY_*_RID`
/// values.
pub fn token_integrity(token: HANDLE) -> Result<u32> {
    let buf = token_records(token, TokenIntegrityLevel)?;
    buf.record::<TOKEN_MANDATORY_LABEL>(0)
        .and_then(|label| buf.tail(label.Label.Sid.0.cast_const().cast()))
        .and_then(Sid::from_bytes)
        .and_then(|sid| sid.last_part())
        .ok_or_else(|| invalid_sid("the token has no integrity level"))
}

/// While this exists, the thread that made it acts as somebody else.
struct Impersonation(std::marker::PhantomData<*const ()>);

impl Drop for Impersonation {
    fn drop(&mut self) {
        // SAFETY: no arguments.
        if unsafe { RevertToSelf() }.is_err() {
            // Everything after this would run with the wrong rights.
            std::process::abort();
        }
    }
}

/// The token of the client at the other end of a named pipe, as it was when the
/// client connected. Something must have been read from the pipe already.
pub fn pipe_client_token(pipe: HANDLE) -> Result<OwnedHandle> {
    // SAFETY: the kernel checks the handle.
    unsafe { ImpersonateNamedPipeClient(pipe)? };
    let _client = Impersonation(std::marker::PhantomData);
    let mut token = HANDLE::default();
    // The access check runs as this process: the client may not be allowed to
    // open its own token this way.
    // SAFETY: `token` is a live output; success stores a new handle in it.
    unsafe {
        OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut token).map(|()| own(token))
    }
}

/// Run `job` with the rights of the user `token` belongs to.
pub fn as_user<T>(token: HANDLE, job: impl FnOnce() -> T) -> Result<T> {
    // SAFETY: the kernel checks the handle.
    unsafe { ImpersonateLoggedOnUser(token)? };
    let _user = Impersonation(std::marker::PhantomData);
    Ok(job())
}

/// Whether only administrators, SYSTEM and Windows' own installer have any
/// right to an open file or directory, its owner included.
pub fn only_administrators_can_open(file: HANDLE) -> Result<bool> {
    let parts = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `descriptor` is a live output. On success it points to a
    // descriptor on the local heap, which `SecurityDescriptor` frees.
    let descriptor = unsafe {
        GetSecurityInfo(
            file,
            SE_FILE_OBJECT,
            parts,
            None,
            None,
            None,
            None,
            Some(&mut descriptor),
        )
        .ok()?;
        SecurityDescriptor(descriptor)
    };
    let mut text = PWSTR::null();
    // SAFETY: the descriptor is valid. On success `text` is a NUL-terminated
    // string on the local heap, which is copied and then freed exactly once.
    let sddl = unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor.0,
            SDDL_REVISION_1,
            parts,
            &mut text,
            None,
        )?;
        let copy = text.to_string();
        let _ = LocalFree(Some(HLOCAL(text.0.cast())));
        copy?
    };
    Ok(names_only_administrators(&sddl))
}

/// Reads only the plain form, and takes everything else for unsafe.
fn names_only_administrators(sddl: &str) -> bool {
    const TRUSTED_INSTALLER: &str =
        "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";
    let trusted = |sid: &str| matches!(sid, "SY" | "BA" | TRUSTED_INSTALLER);
    let Some((owner, acl)) = sddl
        .strip_prefix("O:")
        .and_then(|rest| rest.split_once("D:"))
    else {
        return false;
    };
    // A missing list, unlike an empty one, lets everybody in.
    if !trusted(owner) || acl.contains("NO_ACCESS_CONTROL") {
        return false;
    }
    let entries = acl.find('(').map_or("", |start| &acl[start..]);
    entries.split_terminator(')').all(|entry| {
        let fields: Vec<&str> = entry.trim_start_matches('(').split(';').collect();
        matches!(fields.as_slice(), ["A" | "D", _, _, _, _, sid] if trusted(sid))
    })
}

/// Turn a privilege of this process's token on or off.
///
/// `true` only if this call switched it on: the privilege was granted AND was
/// off before, so the caller is the one who has to switch it off again.
pub fn set_own_privilege(name: &str, enable: bool) -> bool {
    let access = TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY;
    let Ok(token) = open_process_token(GetCurrentProcess(), access) else {
        return false;
    };
    let name = super::wide(name);
    let mut luid = LUID::default();
    // SAFETY: `name` is NUL-terminated and `luid` is a live output.
    if unsafe { LookupPrivilegeValueW(None, PCWSTR(name.as_ptr()), &mut luid) }.is_err() {
        return false;
    }
    let privileges = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: luid,
            Attributes: if enable {
                SE_PRIVILEGE_ENABLED
            } else {
                TOKEN_PRIVILEGES_ATTRIBUTES(0)
            },
        }],
    };
    let mut previous = TOKEN_PRIVILEGES::default();
    let mut returned = 0u32;
    // SAFETY: `privileges` holds the one entry it announces, and the size
    // describes `previous`, which has room for that entry's old state.
    let adjusted = unsafe {
        AdjustTokenPrivileges(
            token.raw(),
            false,
            Some(&raw const privileges),
            size_of::<TOKEN_PRIVILEGES>() as u32,
            Some(&raw mut previous),
            Some(&raw mut returned),
        )
    }
    .is_ok();
    // Success with ERROR_NOT_ALL_ASSIGNED means the token lacks the privilege.
    let granted = adjusted && GetLastError() == ERROR_SUCCESS;
    // Windows lists only what it changed: no entry means the privilege was
    // enabled already and is not the caller's to disable.
    enable
        && granted
        && previous.PrivilegeCount > 0
        && (previous.Privileges[0].Attributes.0 & SE_PRIVILEGE_ENABLED.0) == 0
}

/// A self-relative security descriptor that Windows parsed from SDDL.
pub struct SecurityDescriptor(PSECURITY_DESCRIPTOR);

impl SecurityDescriptor {
    pub fn from_sddl(sddl: &str) -> Result<Self> {
        let sddl = super::wide(sddl);
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `sddl` is NUL-terminated and `descriptor` is a live output.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )?;
        }
        Ok(Self(descriptor))
    }

    /// Attributes for a call that creates an object. They point to this
    /// descriptor, so it has to outlive their use.
    pub fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0.0,
            bInheritHandle: false.into(),
        }
    }

    /// Put this descriptor on the file or directory at `path`.
    pub fn apply_to_file(
        &self,
        path: &std::path::Path,
        parts: OBJECT_SECURITY_INFORMATION,
    ) -> Result<()> {
        let path = super::wide(path);
        // SAFETY: `path` is NUL-terminated and the descriptor is valid; both
        // are only read.
        if unsafe { SetFileSecurityW(PCWSTR(path.as_ptr()), parts, self.0) }.as_bool() {
            Ok(())
        } else {
            Err(Error::from_thread())
        }
    }
}

impl Drop for SecurityDescriptor {
    fn drop(&mut self) {
        // SAFETY: the descriptor came from the local heap and is freed once.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.0.0)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sid_survives_the_round_trip_through_text() {
        for text in ["S-1-5-18", "S-1-5-32-544", "S-1-15-2-1"] {
            let sid = Sid::parse(text).expect("valid SID");
            assert_eq!(sid.to_text().as_deref(), Ok(text));
        }
        assert!(Sid::parse("not a SID").is_none());
    }

    #[test]
    fn a_sid_that_claims_more_than_the_buffer_holds_is_refused() {
        let mut bytes = vec![1u8, 2, 0, 0, 0, 0, 0, 5];
        bytes.extend([32, 0, 0, 0, 32, 2, 0, 0]);
        let sid = Sid::from_bytes(&bytes).expect("complete");
        assert_eq!(sid.to_text().as_deref(), Ok("S-1-5-32-544"));
        assert!(Sid::from_bytes(&bytes[..15]).is_none(), "cut off");
        assert!(Sid::from_bytes(&bytes[..1]).is_none(), "no header");
        bytes[1] = 16;
        bytes.resize(200, 0);
        assert!(Sid::from_bytes(&bytes).is_none(), "too many authorities");
        bytes[..2].copy_from_slice(&[2, 1]);
        assert!(Sid::from_bytes(&bytes).is_none(), "unknown revision");
    }

    #[test]
    fn the_own_token_names_the_logged_on_user() {
        let token = open_process_token(GetCurrentProcess(), TOKEN_QUERY).expect("own token");
        let user = token_user(token.raw()).expect("token user");
        assert!(user.to_text().expect("text").starts_with("S-1-5-"));
        assert!(!user.account().expect("account").name.is_empty());
    }

    #[test]
    fn the_own_token_has_groups_and_an_integrity_level() {
        let token = open_process_token(GetCurrentProcess(), TOKEN_QUERY).expect("own token");
        let state = |sid| token_group(token.raw(), &Sid::parse(sid).expect("SID")).expect("groups");
        assert_eq!(state("S-1-1-0"), GroupState::Enabled, "Everyone");
        assert_eq!(state("S-1-5-21-1-2-3-4"), GroupState::Absent);
        let level = token_integrity(token.raw()).expect("integrity");
        assert!((0x1000..=0x4000).contains(&level), "{level:#x}");
        // Only an administrator's token names the group at all.
        if super::super::super::is_elevated() {
            assert_eq!(state("S-1-5-32-544"), GroupState::Enabled);
            assert!(level >= 0x3000);
        } else {
            assert_ne!(state("S-1-5-32-544"), GroupState::Enabled);
        }
    }

    #[test]
    fn only_a_list_of_administrators_counts_as_protected() {
        for protected in [
            "O:BAD:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)",
            "O:SYD:P",
            "O:BAD:(D;;FA;;;SY)",
        ] {
            assert!(names_only_administrators(protected), "{protected}");
        }
        for open in [
            "",
            "D:PAI(A;OICI;FA;;;SY)",
            "O:S-1-5-21-1-2-3-1001D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)",
            "O:BAD:PAI(A;OICI;FA;;;SY)(A;OICI;0x1200a9;;;BU)",
            "O:BAD:(A;;FA;;;SY)(A;OICIIO;GA;;;CO)",
            "O:BAD:NO_ACCESS_CONTROL",
            "O:BAD:(XA;;FA;;;SY;(Member_of {SID(BU)}))",
        ] {
            assert!(!names_only_administrators(open), "{open}");
        }
    }

    #[test]
    fn protection_is_read_from_the_open_object() {
        use std::os::windows::fs::OpenOptionsExt;
        const BACKUP_SEMANTICS: u32 = 0x0200_0000;
        let open = |path: &std::path::Path| {
            std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(BACKUP_SEMANTICS)
                .open(path)
                .expect("open")
        };
        let own = open(&std::env::temp_dir());
        assert!(!only_administrators_can_open(own.raw()).expect("own folder"));
        let system = open(std::path::Path::new(r"C:\Windows"));
        assert!(!only_administrators_can_open(system.raw()).expect("users may read this"));
    }

    #[test]
    fn work_as_a_user_ends_with_the_job() {
        use windows::Win32::Security::{TOKEN_DUPLICATE, TOKEN_IMPERSONATE};
        let access = TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_IMPERSONATE;
        let token = open_process_token(GetCurrentProcess(), access).expect("own token");
        let impersonating = || {
            let mut token = HANDLE::default();
            // SAFETY: `token` is a live output; success stores a new handle.
            unsafe {
                OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut token)
                    .map(|()| own(token))
            }
            .is_ok()
        };
        assert!(!impersonating());
        assert_eq!(as_user(token.raw(), impersonating), Ok(true));
        assert!(!impersonating());
    }

    #[test]
    fn a_security_descriptor_comes_from_sddl_only() {
        assert!(SecurityDescriptor::from_sddl("D:(A;;GA;;;SY)").is_ok());
        assert!(SecurityDescriptor::from_sddl("nonsense").is_err());
    }
}
