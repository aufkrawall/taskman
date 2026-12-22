//! Desktop identity kept separate from setup's elevated administrator token.

use std::path::{Path, PathBuf};

use tm_core::error::{Result, TmError};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{
    DuplicateTokenEx, GetTokenInformation, SecurityImpersonation, TOKEN_ADJUST_DEFAULT,
    TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_ELEVATION,
    TOKEN_ELEVATION_TYPE, TOKEN_IMPERSONATE, TOKEN_QUERY, TokenElevation, TokenElevationType,
    TokenElevationTypeDefault, TokenPrimary,
};
use windows::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessWithTokenW, GetCurrentProcess, LOGON_WITH_PROFILE,
    OpenProcess, OpenProcessToken, PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
    STARTUPINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};
use windows::core::{PCWSTR, PWSTR};

struct Token(HANDLE);

struct Process(PROCESS_INFORMATION);

impl Drop for Process {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0.hThread);
            let _ = CloseHandle(self.0.hProcess);
        }
    }
}

impl Drop for Token {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Interactive setup targets the shell's user, including over-the-shoulder
/// UAC. Without a desktop (deployment), the calling account owns the install.
pub struct InstallUser {
    token: Token,
    /// Whether `token` came from the shell window (the desktop session) rather
    /// than from setup's own process (deployment, session 0).
    from_shell: bool,
}

fn error(context: &'static str, error: impl std::fmt::Display) -> TmError {
    TmError::platform(context, error.to_string())
}

impl InstallUser {
    pub fn resolve() -> Result<Self> {
        unsafe {
            let shell = GetShellWindow();
            let mut token = HANDLE::default();
            let from_shell = !shell.0.is_null();
            if !from_shell {
                OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)
                    .map_err(|e| error("setup user token", e))?;
            } else {
                // Credential-based UAC can put setup and the shell under
                // different accounts. Scoped to this lookup only.
                let _debug_priv = tm_platform::win::acquire_debug_privilege();
                let mut pid = 0;
                GetWindowThreadProcessId(shell, Some(&mut pid));
                let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
                    .map_err(|e| error("desktop user process", e))?;
                let result = OpenProcessToken(
                    process,
                    TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_IMPERSONATE,
                    &mut token,
                );
                let _ = CloseHandle(process);
                result.map_err(|e| error("desktop user token", e))?;
            }
            Ok(Self {
                token: Token(token),
                from_shell,
            })
        }
    }

    pub fn sid(&self) -> Result<String> {
        crate::win::sid_for_token(self.token.0)
    }

    pub fn start_menu_dir(&self) -> Result<PathBuf> {
        crate::win::known_folder_for_user(
            &windows::Win32::UI::Shell::FOLDERID_Programs,
            Some(self.token.0),
        )
    }

    pub fn desktop_dir(&self) -> Result<PathBuf> {
        crate::win::known_folder_for_user(
            &windows::Win32::UI::Shell::FOLDERID_Desktop,
            Some(self.token.0),
        )
    }

    pub fn ensure_launchable(&self) -> Result<()> {
        require_launchable(self.from_shell, self.elevation()?)
    }

    fn elevation(&self) -> Result<Elevation> {
        let mut elevation = TOKEN_ELEVATION::default();
        let mut size = 0;
        unsafe {
            GetTokenInformation(
                self.token.0,
                TokenElevation,
                Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut size,
            )
            .map_err(|e| error("desktop token elevation", e))?;
        }
        if elevation.TokenIsElevated == 0 {
            return Ok(Elevation::Unelevated);
        }
        // `TokenElevationTypeDefault` is the only value that describes a token
        // whose account has no filtered twin: UAC is disabled (`EnableLUA=0`),
        // or the process was started by a logon that never splits tokens. A
        // `Full` token is what a consent/credential prompt produces, and a
        // `Limited` one is the filtered everyday token (never elevated).
        let mut kind = TOKEN_ELEVATION_TYPE::default();
        let mut size = 0;
        unsafe {
            GetTokenInformation(
                self.token.0,
                TokenElevationType,
                Some((&mut kind as *mut TOKEN_ELEVATION_TYPE).cast()),
                std::mem::size_of::<TOKEN_ELEVATION_TYPE>() as u32,
                &mut size,
            )
            .map_err(|e| error("desktop token elevation type", e))?;
        }
        Ok(if kind == TokenElevationTypeDefault {
            Elevation::Native
        } else {
            Elevation::Split
        })
    }

    /// Launch with the desktop token and its environment, never with setup's
    /// own administrator token or administrator profile environment. With UAC
    /// disabled that desktop token is elevated as well; it is still the
    /// shell's token, so the result is exactly what the shortcut starts.
    pub fn launch(&self, exe: &Path) -> Result<()> {
        self.launch_process(exe, CREATE_UNICODE_ENVIRONMENT)?;
        Ok(())
    }

    fn launch_process(
        &self,
        exe: &Path,
        flags: windows::Win32::System::Threading::PROCESS_CREATION_FLAGS,
    ) -> Result<Process> {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::System::Environment::{
            CreateEnvironmentBlock, DestroyEnvironmentBlock,
        };

        self.ensure_launchable()?;
        let path: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
        let work: Vec<u16> = exe
            .parent()
            .unwrap_or(exe)
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect();
        let mut command: Vec<u16> = format!("\"{}\"", exe.display())
            .encode_utf16()
            .chain(Some(0))
            .collect();
        unsafe {
            let mut primary = HANDLE::default();
            DuplicateTokenEx(
                self.token.0,
                // Secondary Logon also adjusts the duplicated token's defaults
                // and session. Omitting either right causes access denied on
                // desktop launch even when the process-creation rights exist.
                TOKEN_QUERY
                    | TOKEN_DUPLICATE
                    | TOKEN_ASSIGN_PRIMARY
                    | TOKEN_ADJUST_DEFAULT
                    | TOKEN_ADJUST_SESSIONID,
                None,
                SecurityImpersonation,
                TokenPrimary,
                &mut primary,
            )
            .map_err(|e| error("duplicate desktop token", e))?;
            let primary = Token(primary);
            let mut environment = std::ptr::null_mut();
            CreateEnvironmentBlock(&mut environment, Some(primary.0), false)
                .map_err(|e| error("desktop environment", e))?;
            let startup = STARTUPINFOW {
                cb: std::mem::size_of::<STARTUPINFOW>() as u32,
                lpDesktop: PWSTR::null(),
                ..Default::default()
            };
            let mut process = PROCESS_INFORMATION::default();
            let result = CreateProcessWithTokenW(
                primary.0,
                LOGON_WITH_PROFILE,
                PCWSTR(path.as_ptr()),
                Some(PWSTR(command.as_mut_ptr())),
                flags,
                Some(environment.cast_const()),
                PCWSTR(work.as_ptr()),
                &startup,
                &mut process,
            );
            let _ = DestroyEnvironmentBlock(environment);
            result.map_err(|e| error("launch TRusty Task Man as desktop user", e))?;
            Ok(Process(process))
        }
    }
}

/// How the captured desktop token relates to UAC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Elevation {
    /// Not elevated: the shell's own everyday token.
    Unelevated,
    /// Elevated without a filtered twin: the account's only token. This is
    /// what an administrator gets when UAC is disabled (`EnableLUA=0`), where
    /// every process of that account runs with the full token.
    Native,
    /// Elevated by UAC from a split token: the target of a consent or
    /// credential prompt, not the desktop user's everyday token.
    Split,
}

/// Whether the captured token may start TRusty Task Man on the desktop.
///
/// - `Unelevated` always may: that is the shell's own token, whatever its
///   source.
/// - `Native` may only when it came from the shell. There it is the account's
///   everyday token, so launching is exactly what the Start menu shortcut
///   does; a native elevated token from setup's own process is a deployment
///   context (LocalSystem, session 0) with no desktop to launch onto.
/// - `Split` never may: that token is an elevation target (another
///   administrator, an over-the-shoulder consent), so launching with it would
///   start TRusty Task Man as that administrator instead of the desktop user.
fn launchable(from_shell: bool, elevation: Elevation) -> bool {
    match elevation {
        Elevation::Unelevated => true,
        Elevation::Native => from_shell,
        Elevation::Split => false,
    }
}

fn require_launchable(from_shell: bool, elevation: Elevation) -> Result<()> {
    if launchable(from_shell, elevation) {
        return Ok(());
    }
    // The reason names what the user can do next: the launch is optional and
    // everything is installed, so "start it from the Start menu" is the
    // actionable advice for both the wizard and a silent run.
    Err(error(
        "start TRusty Task Man",
        if from_shell {
            "the desktop session is UAC-elevated, so setup will not start another \
             elevated copy; start it from the Start menu"
        } else {
            "setup has no interactive desktop to start it on (deployment); start \
             it from the Start menu"
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires elevated setup privileges and an interactive desktop"]
    fn desktop_launch_creates_an_unelevated_process_for_the_shell_user() {
        use windows::Win32::Foundation::WAIT_OBJECT_0;
        use windows::Win32::System::Threading::{
            CREATE_SUSPENDED, TerminateProcess, WaitForSingleObject,
        };

        assert!(crate::win::is_elevated(), "run this test elevated");
        assert!(!unsafe { GetShellWindow() }.0.is_null());
        let user = InstallUser::resolve().unwrap();
        let exe = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32\\cmd.exe");
        let process = user
            .launch_process(&exe, CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED)
            .unwrap();
        // Never execute cmd: inspect the child token, then stop the suspended
        // process before asserting so a failed assertion cannot orphan it.
        let mut token = HANDLE::default();
        let opened = unsafe { OpenProcessToken(process.0.hProcess, TOKEN_QUERY, &mut token) };
        let terminated = unsafe { TerminateProcess(process.0.hProcess, 0) };
        let waited = unsafe { WaitForSingleObject(process.0.hProcess, 5000) };
        terminated.unwrap();
        assert_eq!(waited, WAIT_OBJECT_0);
        opened.unwrap();
        let child = InstallUser {
            token: Token(token),
            from_shell: true,
        };
        child.ensure_launchable().unwrap();
        assert_eq!(child.sid().unwrap(), user.sid().unwrap());
    }

    /// Report of a real machine: UAC fully disabled (`EnableLUA=0`) makes the
    /// shell token elevated, and setup refused every install with "no
    /// unelevated desktop token is available". That token is the account's
    /// only token, so launching with it is what the shortcut does.
    #[test]
    fn uac_disabled_shell_token_is_launchable() {
        assert!(launchable(true, Elevation::Native));
        assert!(require_launchable(true, Elevation::Native).is_ok());
    }

    #[test]
    fn uac_consent_elevation_is_refused_even_from_the_shell() {
        for from_shell in [true, false] {
            let error = require_launchable(from_shell, Elevation::Split).unwrap_err();
            assert!(
                error.to_string().contains("Start menu"),
                "{from_shell}: {error}"
            );
        }
    }

    /// Deployment (LocalSystem in session 0) has no interactive desktop, so an
    /// elevated native token from setup's own process must not spawn a GUI.
    #[test]
    fn desktopless_native_elevated_token_is_refused() {
        assert!(!launchable(false, Elevation::Native));
        assert!(require_launchable(false, Elevation::Native).is_err());
    }

    #[test]
    fn unelevated_tokens_stay_launchable_from_any_source() {
        for from_shell in [true, false] {
            assert!(launchable(from_shell, Elevation::Unelevated));
        }
    }

    #[test]
    fn desktop_identity_resolves_user_folders_without_machine_writes() {
        let shell = unsafe { GetShellWindow() };
        if shell.0.is_null() {
            return; // headless CI has no desktop user
        }
        let user = InstallUser::resolve().unwrap();
        assert!(user.sid().unwrap().starts_with("S-1-"));
        assert!(user.start_menu_dir().unwrap().is_absolute());
        assert!(user.desktop_dir().unwrap().is_absolute());
        // An interactive desktop may be unelevated (standard interactive
        // session), UAC-disabled (launchable native token) or consent-elevated
        // (refused, with the reason). Never an unexplained failure.
        match user.ensure_launchable() {
            Ok(()) => {}
            Err(err) => assert!(err.to_string().contains("Start menu"), "{err}"),
        }
    }
}
