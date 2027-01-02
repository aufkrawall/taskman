//! Service-manager handles and the queries made through them.

use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_MORE_DATA};
use windows::Win32::System::Services::{
    self as raw, ENUM_SERVICE_STATE, ENUM_SERVICE_STATUS_PROCESSW, ENUM_SERVICE_TYPE,
    QUERY_SERVICE_CONFIGW, SC_HANDLE, SERVICE_CONFIG, SERVICE_STATUS, SERVICE_STATUS_PROCESS,
};
use windows::core::{Error, PCWSTR, Result};

use super::buffer::{AlignedBuf, Pod, pod};

pod! {
    ENUM_SERVICE_STATUS_PROCESSW,
    QUERY_SERVICE_CONFIGW,
    SERVICE_STATUS_PROCESS,
    raw::SERVICE_DELAYED_AUTO_START_INFO,
    raw::SERVICE_DESCRIPTIONW,
    raw::SERVICE_TRIGGER_INFO,
}

/// An `SC_HANDLE` that closes itself. Unlike a kernel handle it refers to
/// memory in this process, so nothing outside this module gets to supply one.
struct Handle(SC_HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle came from the service manager and is closed once.
        let _ = unsafe { raw::CloseServiceHandle(self.0) };
    }
}

/// Standard Win32 `DELETE` access right for `OpenServiceW` / `DeleteService`.
pub const SERVICE_DELETE: u32 = 0x0001_0000;

/// A connection to this machine's service manager.
pub struct Manager(Handle);

/// One open service.
pub struct Service(Handle);

/// The services an enumeration found.
pub struct ServiceList {
    buf: AlignedBuf,
    count: usize,
}

/// A structure with the strings it points to.
pub struct Config<T> {
    buf: AlignedBuf,
    kind: std::marker::PhantomData<T>,
}

/// One entry of a [`ServiceList`].
pub struct ServiceEntry {
    pub name: String,
    pub display_name: String,
    pub status: SERVICE_STATUS_PROCESS,
}

impl Manager {
    pub fn connect(access: u32) -> Result<Self> {
        // SAFETY: the two names are absent, which selects this machine.
        unsafe { raw::OpenSCManagerW(None, None, access) }.map(|handle| Self(Handle(handle)))
    }

    pub fn open(&self, service: &str, access: u32) -> Result<Service> {
        let service = super::wide(service);
        // SAFETY: the manager handle is open and the name NUL-terminated.
        unsafe { raw::OpenServiceW(self.0.0, PCWSTR(service.as_ptr()), access) }
            .map(|handle| Service(Handle(handle)))
    }

    /// Every service of the given type and state.
    ///
    /// The size probe and the read are two calls, and a service registered in
    /// between makes the read fail with `ERROR_MORE_DATA`. That is retried with
    /// the newly reported size; an exhausted retry or any other failure is an
    /// error, never an empty list.
    pub fn services(
        &self,
        kind: ENUM_SERVICE_TYPE,
        state: ENUM_SERVICE_STATE,
    ) -> Result<ServiceList> {
        let mut buf = AlignedBuf::zeroed(0);
        for _ in 0..5 {
            let (mut needed, mut count) = (0u32, 0u32);
            let target = (!buf.is_empty()).then(|| buf.as_mut_slice());
            // SAFETY: the manager handle is open, the slice carries its own
            // length, and the other pointers are live outputs or absent.
            let result = unsafe {
                raw::EnumServicesStatusExW(
                    self.0.0,
                    raw::SC_ENUM_PROCESS_INFO,
                    kind,
                    state,
                    target,
                    &mut needed,
                    &mut count,
                    None,
                    None,
                )
            };
            match result {
                Ok(()) => {
                    let count = count as usize;
                    return Ok(ServiceList { buf, count });
                }
                Err(error) if error.code() == ERROR_MORE_DATA.to_hresult() => {
                    // Headroom for services that appear before the next call.
                    buf = AlignedBuf::zeroed(needed as usize + 8192);
                }
                Err(error) => return Err(error),
            }
        }
        Err(Error::new(
            ERROR_MORE_DATA.to_hresult(),
            "the service list kept growing while it was read",
        ))
    }
}

impl ServiceList {
    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn iter(&self) -> impl Iterator<Item = ServiceEntry> {
        let entries: &[ENUM_SERVICE_STATUS_PROCESSW] =
            self.buf.records(0, self.count).unwrap_or_default();
        entries.iter().map(|entry| ServiceEntry {
            name: self.buf.text(entry.lpServiceName).unwrap_or_default(),
            display_name: self.buf.text(entry.lpDisplayName).unwrap_or_default(),
            status: entry.ServiceStatusProcess,
        })
    }
}

impl<T: Pod> Config<T> {
    fn new(buf: AlignedBuf) -> Option<Self> {
        buf.record::<T>(0)?;
        let kind = std::marker::PhantomData;
        Some(Self { buf, kind })
    }

    pub fn get(&self) -> &T {
        self.buf.record(0).expect("checked by `new`")
    }

    /// A string the structure points to, empty when it has none.
    pub fn text(&self, pointer: windows::core::PWSTR) -> String {
        self.buf.text(pointer).unwrap_or_default()
    }
}

/// Run a query that reports the size it needs, first without a buffer.
fn sized(
    mut query: impl FnMut(Option<&mut AlignedBuf>, &mut u32) -> Result<()>,
) -> Option<AlignedBuf> {
    let mut needed = 0u32;
    match query(None, &mut needed) {
        Err(error) if error.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() => {}
        _ => return None,
    }
    let mut buf = AlignedBuf::zeroed(needed as usize);
    query(Some(&mut buf), &mut needed).ok()?;
    Some(buf)
}

impl Service {
    /// The configuration, or `None` when it cannot be read.
    pub fn config(&self) -> Option<Config<QUERY_SERVICE_CONFIGW>> {
        // SAFETY: the service handle is open, and the pointer and the length
        // describe the buffer.
        let buf = sized(|buf, needed| unsafe {
            match buf {
                Some(buf) => {
                    let length = buf.len() as u32;
                    raw::QueryServiceConfigW(
                        self.0.0,
                        Some(buf.as_mut_ptr().cast()),
                        length,
                        needed,
                    )
                }
                None => raw::QueryServiceConfigW(self.0.0, None, 0, needed),
            }
        })?;
        Config::new(buf)
    }

    /// An optional part of the configuration. `level` selects it and has to
    /// match `T`; a structure that is too large for the answer yields `None`.
    pub fn config2<T: Pod>(&self, level: SERVICE_CONFIG) -> Option<Config<T>> {
        // SAFETY: the service handle is open and the slice carries its length.
        let buf = sized(|buf, needed| unsafe {
            let target = buf.map(AlignedBuf::as_mut_slice);
            raw::QueryServiceConfig2W(self.0.0, level, target, needed)
        })?;
        Config::new(buf)
    }

    pub fn status(&self) -> Result<SERVICE_STATUS_PROCESS> {
        let mut buf = AlignedBuf::zeroed(size_of::<SERVICE_STATUS_PROCESS>());
        let mut needed = 0u32;
        // SAFETY: the service handle is open and the slice carries its length.
        unsafe {
            raw::QueryServiceStatusEx(
                self.0.0,
                raw::SC_STATUS_PROCESS_INFO,
                Some(buf.as_mut_slice()),
                &mut needed,
            )?;
        }
        Ok(*buf.record(0).expect("sized for this structure"))
    }

    /// Change when the service starts and nothing else.
    pub fn set_start_type(&self, start: u32) -> Result<()> {
        // SAFETY: the service handle is open and every pointer is absent,
        // which leaves its field as it is.
        unsafe {
            raw::ChangeServiceConfigW(
                self.0.0,
                ENUM_SERVICE_TYPE(raw::SERVICE_NO_CHANGE),
                raw::SERVICE_START_TYPE(start),
                raw::SERVICE_ERROR(raw::SERVICE_NO_CHANGE),
                PCWSTR::null(),
                PCWSTR::null(),
                None,
                PCWSTR::null(),
                PCWSTR::null(),
                PCWSTR::null(),
                PCWSTR::null(),
            )
        }
    }

    pub fn start(&self) -> Result<()> {
        // SAFETY: the service handle is open and there are no arguments.
        unsafe { raw::StartServiceW(self.0.0, None) }
    }

    pub fn stop(&self, status: &mut SERVICE_STATUS) -> Result<()> {
        // SAFETY: the service handle is open and `status` a live output.
        unsafe { raw::ControlService(self.0.0, raw::SERVICE_CONTROL_STOP, status) }
    }

    /// Mark the service for deletion with the Service Control Manager.
    pub fn delete(&self) -> Result<()> {
        // SAFETY: the service handle is open with `DELETE` access.
        unsafe { raw::DeleteService(self.0.0) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn running_services_have_names_and_a_configuration() {
        let access = raw::SC_MANAGER_ENUMERATE_SERVICE | raw::SC_MANAGER_CONNECT;
        let manager = Manager::connect(access).expect("service manager");
        let list = manager
            .services(raw::SERVICE_WIN32, raw::SERVICE_ACTIVE)
            .expect("service list");
        let entries: Vec<_> = list.iter().collect();
        assert_eq!(entries.len(), list.len());
        assert!(entries.iter().all(|entry| !entry.name.is_empty()));
        // The event log runs on every Windows and lets everyone read it.
        let service = manager
            .open(
                "EventLog",
                raw::SERVICE_QUERY_CONFIG | raw::SERVICE_QUERY_STATUS,
            )
            .expect("open EventLog");
        let config = service.config().expect("configuration");
        let command = config.text(config.get().lpBinaryPathName);
        assert!(command.to_lowercase().contains("svchost.exe"), "{command}");
        let status = service.status().expect("status");
        assert_eq!(status.dwCurrentState, raw::SERVICE_RUNNING);
    }
}
