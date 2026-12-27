//! User sessions via WTS (Windows Terminal Services APIs).

use tm_core::error::{Result, TmError};
use tm_core::model::{UserSession, UserSessionState};
use windows::Win32::System::RemoteDesktop::{
    WTS_INFO_CLASS, WTS_SESSION_INFOW, WTSDisconnectSession, WTSDomainName, WTSEnumerateSessionsW,
    WTSFreeMemory, WTSLogoffSession, WTSQuerySessionInformationW, WTSUserName,
};

pub fn list_sessions() -> Result<Vec<UserSession>> {
    let sessions =
        sessions().map_err(|e| TmError::platform("WTSEnumerateSessionsW", e.to_string()))?;
    Ok(sessions
        .into_iter()
        .map(|(id, state)| {
            let user = query_string(id, WTSUserName);
            let domain = query_string(id, WTSDomainName);
            UserSession {
                id,
                user: if user.is_empty() {
                    format!("(session {id})")
                } else {
                    user
                },
                domain: (!domain.is_empty()).then_some(domain),
                state: map_state(state),
                logon_epoch_s: None,
                mem_bytes: 0,
                process_count: 0,
            }
        })
        .collect())
}

/// Id and connection state of every session.
fn sessions() -> windows::core::Result<Vec<(u32, i32)>> {
    let mut sessions: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
    let mut count: u32 = 0;
    // SAFETY: on success `sessions` points to `count` entries, which are read
    // here and then freed once. A server without sessions may leave it null.
    unsafe {
        WTSEnumerateSessionsW(None, 0, 1, &mut sessions, &mut count)?;
        if sessions.is_null() {
            return Ok(Vec::new());
        }
        let list = std::slice::from_raw_parts(sessions, count as usize)
            .iter()
            .map(|session| (session.SessionId, session.State.0))
            .collect();
        WTSFreeMemory(sessions.cast());
        Ok(list)
    }
}

/// A text property of a session, empty when there is none.
fn query_string(session_id: u32, class: WTS_INFO_CLASS) -> String {
    let mut text = windows::core::PWSTR::null();
    let mut length: u32 = 0;
    // SAFETY: the classes used here answer with a NUL-terminated string. It is
    // copied and then freed once.
    unsafe {
        if WTSQuerySessionInformationW(None, session_id, class, &mut text, &mut length).is_err()
            || text.is_null()
        {
            return String::new();
        }
        let copy = text.to_string().unwrap_or_default();
        WTSFreeMemory(text.0.cast());
        copy
    }
}

pub fn control_session(session_id: u32, action: crate::actions::UserSessionAction) -> Result<()> {
    use crate::actions::UserSessionAction::*;
    // SAFETY: these take a session number and no pointer.
    unsafe {
        match action {
            Disconnect => WTSDisconnectSession(None, session_id, false)
                .map_err(|e| TmError::platform("WTSDisconnectSession", e.to_string())),
            Logoff => WTSLogoffSession(None, session_id, false)
                .map_err(|e| TmError::platform("WTSLogoffSession", e.to_string())),
        }
    }
}

fn map_state(v: i32) -> UserSessionState {
    use windows::Win32::System::RemoteDesktop::*;
    match v {
        v if v == WTSActive.0 => UserSessionState::Active,
        v if v == WTSConnected.0 => UserSessionState::Connected,
        v if v == WTSDisconnected.0 => UserSessionState::Disconnected,
        v if v == WTSIdle.0 => UserSessionState::Idle,
        v if v == WTSReset.0 => UserSessionState::Reset,
        v if v == WTSDown.0 => UserSessionState::Down,
        v if v == WTSInit.0 => UserSessionState::Init,
        _ => UserSessionState::Unknown,
    }
}
