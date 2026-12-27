//! SIDs, access tokens and security descriptors.

use windows::Win32::Foundation::{ERROR_SUCCESS, HANDLE, HLOCAL, LUID, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    ConvertStringSidToSidW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    AdjustTokenPrivileges, GetLengthSid, GetTokenInformation, LUID_AND_ATTRIBUTES,
    LookupAccountSidW, LookupPrivilegeValueW, OBJECT_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    PSID, SE_PRIVILEGE_ENABLED, SECURITY_ATTRIBUTES, SID_NAME_USE, SetFileSecurityW,
    SetTokenInformation, TOKEN_ADJUST_PRIVILEGES, TOKEN_ELEVATION, TOKEN_INFORMATION_CLASS,
    TOKEN_PRIVILEGES, TOKEN_PRIVILEGES_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows::core::{Error, PCWSTR, PWSTR, Result};

use super::api::{GetCurrentProcess, GetLastError};
use super::buffer::{AlignedBuf, Pod, pod, zeroed};
use super::handle::{RawWin32, open_process_token};

pod! { TOKEN_ELEVATION, TOKEN_USER }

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
    fn a_security_descriptor_comes_from_sddl_only() {
        assert!(SecurityDescriptor::from_sddl("D:(A;;GA;;;SY)").is_ok());
        assert!(SecurityDescriptor::from_sddl("nonsense").is_err());
    }
}
