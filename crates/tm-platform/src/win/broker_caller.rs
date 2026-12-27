//! Who is asking the core service, and what they may ask for.
//!
//! The pipe's ACL and the image check only show that a program of the enrolled
//! user is talking, not that the user wants what it asks for: any program of
//! that user can run code inside the installed GUI. For an administrator that
//! gains nothing Windows treats as a boundary. For a standard user it would, so
//! the service does for one only what that user could do as well.

use tm_core::error::{Result, TmError};
use windows::Win32::Security::{TokenIsAppContainer, TokenSessionId};
use windows::Win32::System::SystemServices::SECURITY_MANDATORY_MEDIUM_RID;

use super::process_ops;
use super::win32::RawWin32;
use super::win32::pipe::ServerPipe;
use super::win32::security::{
    GroupState, Sid, pipe_client_token, token_group, token_information, token_integrity, token_user,
};

const SYSTEM: &str = "S-1-5-18";
const ADMINISTRATORS: &str = "S-1-5-32-544";

/// The account and rights behind one connection, read from the token the
/// kernel attached to it. A process id could be anyone's by now; this cannot.
#[derive(Clone)]
pub(super) struct Caller {
    sid: Sid,
    integrity: u32,
    session: u32,
    /// Member of Administrators, whether or not UAC has switched that off for
    /// this token.
    administrator: bool,
}

/// What a request changes, as far as permission goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reach {
    /// Reads, or a setting of the caller's own.
    Harmless,
    Process {
        pid: u32,
        created: Option<i64>,
        tree: bool,
    },
    Session(u32),
    /// Something every user of this computer shares.
    Machine,
}

impl Caller {
    /// Identify the client of `pipe`, which must have sent something already,
    /// and make sure it is `enrolled` or an administrator.
    pub(super) fn identify(pipe: &ServerPipe, enrolled: &str) -> Result<Self> {
        let failed = |error: windows::core::Error| {
            TmError::platform("broker client token", error.to_string())
        };
        let token = pipe_client_token(pipe.raw()).map_err(failed)?;
        let token = token.raw();
        let administrators = Sid::parse(ADMINISTRATORS)
            .ok_or_else(|| TmError::platform("broker client token", "no Administrators SID"))?;
        let group = token_group(token, &administrators).map_err(failed)?;
        let caller = Self {
            sid: token_user(token).map_err(failed)?,
            integrity: token_integrity(token).map_err(failed)?,
            session: token_information(token, TokenSessionId).map_err(failed)?,
            administrator: group != GroupState::Absent,
        };
        let sandboxed: u32 = token_information(token, TokenIsAppContainer).map_err(failed)?;
        let account = caller.sid.to_text().map_err(failed)?;
        if sandboxed != 0 || caller.integrity < SECURITY_MANDATORY_MEDIUM_RID as u32 {
            return Err(TmError::platform(
                "broker client",
                "sandboxed programs are not served",
            ));
        }
        if account != enrolled && account != SYSTEM && group != GroupState::Enabled {
            return Err(TmError::platform(
                "broker client",
                "this account is not authorized to use the core service",
            ));
        }
        Ok(caller)
    }

    pub(super) fn may(&self, reach: Reach) -> bool {
        if self.administrator || self.sid.to_text().as_deref() == Ok(SYSTEM) {
            return true;
        }
        match reach {
            Reach::Harmless => true,
            Reach::Machine => false,
            Reach::Session(session) => session == self.session,
            // Unreadable counts as somebody else's.
            Reach::Process { pid, created, tree } => {
                process_ops::runs_as(pid, created, tree, &self.sid, self.integrity).unwrap_or(false)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    fn standard_user(sid: Sid, integrity: u32) -> Caller {
        Caller {
            sid,
            integrity,
            session: 3,
            administrator: false,
        }
    }

    fn own() -> (Sid, u32) {
        let token = super::super::win32::handle::open_process_token(
            super::super::win32::api::GetCurrentProcess(),
            windows::Win32::Security::TOKEN_QUERY,
        )
        .expect("own token");
        (
            token_user(token.raw()).expect("own user"),
            token_integrity(token.raw()).expect("own integrity"),
        )
    }

    #[test]
    fn a_standard_user_reaches_only_their_own_processes_and_session() {
        let (sid, integrity) = own();
        let mut child = Command::new("cmd.exe")
            .args(["/d", "/q", "/k"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .expect("child");
        let target = |created, tree| Reach::Process {
            pid: child.id(),
            created,
            tree,
        };
        let created = process_ops::creation_epoch_of_pid(child.id());

        let user = standard_user(sid.clone(), integrity);
        let results = [
            user.may(target(created, false)),
            user.may(target(created, true)),
            user.may(target(created.map(|time| time + 1), false)),
            // An elevated program of the same user.
            standard_user(sid.clone(), integrity - 1).may(target(created, false)),
            standard_user(Sid::parse("S-1-5-21-1-2-3-1001").expect("SID"), integrity)
                .may(target(created, false)),
        ];
        let _ = child.kill();
        let _ = child.wait();

        assert_eq!(results, [true, true, false, false, false]);
        assert!(user.may(Reach::Harmless));
        assert!(user.may(Reach::Session(3)));
        assert!(!user.may(Reach::Session(4)));
        assert!(!user.may(Reach::Machine));
        let administrator = Caller {
            administrator: true,
            ..user
        };
        assert!(administrator.may(Reach::Machine));
    }
}
