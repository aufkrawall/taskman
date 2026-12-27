//! The server end of a named pipe, with a time limit for every transfer.
//!
//! A plain blocking read ends only when the client does something, and there is
//! no reliable way to end it from outside: `CancelSynchronousIo` can deadlock
//! with the thread it is meant to free. So the pipe is opened for overlapped
//! I/O, where the thread that started a transfer can take it back.

use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, RawHandle};
use std::time::Instant;

use windows::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, HANDLE, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::INFINITE;
use windows::core::{PCWSTR, Result};

use super::api::WaitForSingleObject;
use super::handle::{self, OwnedHandle, RawWin32};
use super::security::SecurityDescriptor;

/// One instance of a local byte pipe.
#[derive(Debug)]
pub struct ServerPipe {
    pipe: OwnedHandle,
    /// Signaled when the running transfer is done. There is never more than
    /// one: starting one takes `&mut self` or blocks until it is over.
    done: OwnedHandle,
    deadline: Option<Instant>,
}

impl ServerPipe {
    /// `first` fails if a pipe of this name exists already.
    pub fn create(
        name: &str,
        security: &SecurityDescriptor,
        first: bool,
        instances: u32,
        buffer: u32,
    ) -> Result<Self> {
        let done = handle::create_event(true, false)?;
        let name = super::wide(name);
        let attributes = security.attributes();
        let mut mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
        if first {
            mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        // SAFETY: `name` is NUL-terminated, and `attributes` carries its own
        // size and points to `security`, which outlives the call. A valid
        // result is a new handle.
        let pipe = unsafe {
            let pipe = CreateNamedPipeW(
                PCWSTR(name.as_ptr()),
                mode,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                instances,
                buffer,
                buffer,
                250,
                Some(&attributes),
            );
            if pipe.is_invalid() {
                return Err(windows::core::Error::from_thread());
            }
            handle::own(pipe)
        };
        Ok(Self {
            pipe,
            done,
            deadline: None,
        })
    }

    /// Wait for a client, without a time limit.
    pub fn connect(&mut self) -> Result<()> {
        // SAFETY: `transfer` keeps the structure alive until Windows is done.
        self.transfer(None, |pipe, overlapped| unsafe {
            ConnectNamedPipe(pipe, Some(overlapped))
        })
        .map(drop)
    }

    /// When reads and writes give up.
    pub fn set_deadline(&mut self, deadline: Instant) {
        self.deadline = Some(deadline);
    }

    /// Start a transfer and wait until it is over, one way or another. Windows
    /// writes to the buffers and the `OVERLAPPED` until then, so this must not
    /// return earlier.
    fn transfer(
        &self,
        deadline: Option<Instant>,
        start: impl FnOnce(HANDLE, *mut OVERLAPPED) -> Result<()>,
    ) -> Result<u32> {
        let mut overlapped = OVERLAPPED {
            hEvent: self.done.raw(),
            ..Default::default()
        };
        let overlapped = &raw mut overlapped;
        match start(self.pipe.raw(), overlapped) {
            Ok(()) => {}
            Err(error) if error.code() == ERROR_IO_PENDING.to_hresult() => {
                let milliseconds = deadline.map_or(INFINITE, |deadline| {
                    let left = deadline.saturating_duration_since(Instant::now());
                    // Rounded up, and never the value that means forever.
                    left.as_micros()
                        .div_ceil(1000)
                        .min(u128::from(INFINITE - 1)) as u32
                });
                if WaitForSingleObject(self.done.raw(), milliseconds) != WAIT_OBJECT_0 {
                    // SAFETY: `overlapped` belongs to the transfer started
                    // above on this handle. Failing means that it is over.
                    let _ = unsafe { CancelIoEx(self.pipe.raw(), Some(overlapped)) };
                }
            }
            Err(error) => return Err(error),
        }
        let mut transferred = 0u32;
        // SAFETY: as above. `true` waits for the end of the transfer, which is
        // near: it is done or has been cancelled.
        unsafe { GetOverlappedResult(self.pipe.raw(), overlapped, &mut transferred, true) }
            .map(|()| transferred)
    }
}

fn io_error(error: windows::core::Error) -> io::Error {
    if error.code() == ERROR_OPERATION_ABORTED.to_hresult() {
        return io::Error::new(
            io::ErrorKind::TimedOut,
            "the other end of the pipe is silent",
        );
    }
    // The low half of such an `HRESULT` is the Win32 error code.
    io::Error::from_raw_os_error(error.code().0 & 0xFFFF)
}

impl Read for ServerPipe {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        // SAFETY: the slice carries its own length, and `transfer` returns only
        // when Windows no longer uses it or the structure.
        let read = self.transfer(self.deadline, |pipe, overlapped| unsafe {
            ReadFile(pipe, Some(buffer), None, Some(overlapped))
        });
        match read {
            Ok(read) => Ok(read as usize),
            // The client closed its end.
            Err(error) if error.code() == ERROR_BROKEN_PIPE.to_hresult() => Ok(0),
            Err(error) => Err(io_error(error)),
        }
    }
}

impl Write for ServerPipe {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        // SAFETY: as in `read`; the bytes are only read.
        self.transfer(self.deadline, |pipe, overlapped| unsafe {
            WriteFile(pipe, Some(bytes), None, Some(overlapped))
        })
        .map(|written| written as usize)
        .map_err(io_error)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl AsRawHandle for ServerPipe {
    fn as_raw_handle(&self) -> RawHandle {
        self.pipe.as_raw_handle()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn pair(test: &str, buffer: u32) -> (ServerPipe, std::fs::File) {
        let name = format!(r"\\.\pipe\Taskman.test.{test}.{}", std::process::id());
        let everyone = SecurityDescriptor::from_sddl("D:(A;;GA;;;WD)").expect("descriptor");
        let mut server = ServerPipe::create(&name, &everyone, true, 1, buffer).expect("pipe");
        assert!(
            ServerPipe::create(&name, &everyone, true, 1, buffer).is_err(),
            "the name is taken"
        );
        let client = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&name)
            .expect("client");
        // The client is there already, which Windows reports as an error.
        let connected = server.connect();
        assert!(connected.is_err_and(|error| {
            error.code() == windows::Win32::Foundation::ERROR_PIPE_CONNECTED.to_hresult()
        }));
        (server, client)
    }

    #[test]
    fn a_silent_client_cannot_hold_a_thread() {
        let (mut server, mut client) = pair("silent", 4096);
        let mut buffer = [0u8; 4];
        client.write_all(b"ab").expect("half a request");
        // Often, because what this replaces failed only once in a while.
        for _ in 0..50 {
            server.set_deadline(Instant::now() + Duration::from_millis(2));
            let error = server.read_exact(&mut buffer).expect_err("only half");
            assert_eq!(error.kind(), io::ErrorKind::TimedOut, "{error}");
        }

        // The pipe still works, in both directions.
        server.set_deadline(Instant::now() + Duration::from_secs(20));
        client.write_all(b"late").expect("send");
        server.read_exact(&mut buffer).expect("receive");
        assert_eq!(&buffer, b"late");
        server.write_all(b"ok").expect("answer");
        let mut answer = [0u8; 2];
        client.read_exact(&mut answer).expect("answer");
        assert_eq!(&answer, b"ok");

        drop(client);
        assert_eq!(server.read(&mut buffer).expect("closed"), 0);
        assert!(server.write_all(b"x").is_err());
    }

    #[test]
    fn a_client_that_never_reads_cannot_hold_a_thread_either() {
        let (mut server, _client) = pair("unread", 1024);
        server.set_deadline(Instant::now() + Duration::from_millis(20));
        let error = server
            .write_all(&[0; 256 * 1024])
            .expect_err("nobody reads");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut, "{error}");
    }
}
