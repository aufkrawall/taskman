//! Pure-Rust ELF64 `ET_CORE` process dump writer for Linux.
//!
//! Seizes all threads of the target process via `PTRACE_SEIZE` +
//! `PTRACE_INTERRUPT` inside an RAII guard so threads are always detached on
//! exit, captures `NT_PRSTATUS` / `NT_PRFPREG` / `NT_PRPSINFO` / `NT_AUXV` /
//! `NT_FILE` notes, and writes `PT_LOAD` segments via `process_vm_readv`
//! (with `/proc/<pid>/mem` fallback).

use std::fs::File;
use std::io::{Seek as _, SeekFrom, Write as _};
use std::os::unix::fs::{FileExt as _, MetadataExt as _};

use tm_core::error::{Result, TmError};
use tm_core::model::DumpType;

const ELF_MAGIC: [u8; 4] = [0x7F, b'E', b'L', b'F'];
const ELFCLASS64: u8 = 2;
const ELFDATA2LSB: u8 = 1;
const EV_CURRENT: u32 = 1;
const ET_CORE: u16 = 4;
const PT_LOAD: u32 = 1;
const PT_NOTE: u32 = 4;
const PF_X: u32 = 1;
const PF_W: u32 = 2;
const PF_R: u32 = 4;

const NT_PRSTATUS: u32 = 1;
const NT_PRFPREG: u32 = 2;
const NT_PRPSINFO: u32 = 3;
const NT_AUXV: u32 = 6;
const NT_FILE: u32 = 0x4649_4C45;

#[cfg(target_arch = "x86_64")]
const EM_HOST: u16 = 62;
#[cfg(target_arch = "aarch64")]
const EM_HOST: u16 = 183;
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const EM_HOST: u16 = 0;

#[cfg(target_arch = "x86_64")]
const REGSET_BYTES: usize = 27 * 8; // user_regs_struct (216 bytes)
#[cfg(target_arch = "aarch64")]
const REGSET_BYTES: usize = 34 * 8; // user_pt_regs (272 bytes)
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const REGSET_BYTES: usize = 0;

#[cfg(target_arch = "x86_64")]
const FPREGSET_BYTES: usize = 512; // user_fpregs_struct
#[cfg(target_arch = "aarch64")]
const FPREGSET_BYTES: usize = 528; // user_fpsimd_state
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const FPREGSET_BYTES: usize = 0;

const MINIMAL_STACK_HALF_WINDOW: u64 = 64 * 1024;
const CHUNK_SIZE: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VmaRegion {
    pub start: u64,
    pub end: u64,
    pub read: bool,
    pub write: bool,
    pub exec: bool,
    pub shared: bool,
    pub file_offset: u64,
    pub pathname: Option<String>,
}

/// Verify that `pid` is owned by `caller_uid` across all UID fields and is
/// marked dumpable (so the privileged broker never dumps root, SUID, or
/// `PR_SET_DUMPABLE=0` processes on behalf of an unprivileged caller).
pub(super) fn check_same_uid_dumpable(pid: u32, caller_uid: u32) -> Result<()> {
    let proc_meta = std::fs::metadata(format!("/proc/{pid}")).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            TmError::ProcessNotFound { pid }
        } else {
            TmError::platform("stat /proc/pid", error.to_string())
        }
    })?;
    if proc_meta.uid() != caller_uid {
        return Err(TmError::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("process {pid} is not owned by uid {caller_uid}"),
        )));
    }

    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            TmError::ProcessNotFound { pid }
        } else {
            TmError::platform("read /proc/pid/status", error.to_string())
        }
    })?;
    let uids = status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .map(|rest| {
            rest.split_whitespace()
                .filter_map(|part| part.parse::<u32>().ok())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if uids.len() < 4 || uids.iter().any(|&uid| uid != caller_uid) {
        return Err(TmError::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("process {pid} has differing real/effective/saved UIDs"),
        )));
    }

    // Non-dumpable (`PR_SET_DUMPABLE=0`) processes have `/proc/<pid>/mem`
    // owned by root:root even when the process itself runs as `caller_uid`.
    if caller_uid != 0 {
        let mem_meta = std::fs::metadata(format!("/proc/{pid}/mem")).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                TmError::ProcessNotFound { pid }
            } else {
                TmError::Io(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("/proc/{pid}/mem is inaccessible: {error}"),
                ))
            }
        })?;
        if mem_meta.uid() != caller_uid {
            return Err(TmError::Io(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("process {pid} is marked non-dumpable"),
            )));
        }
    }
    Ok(())
}

struct PtraceGuard {
    seized_tids: Vec<libc::pid_t>,
}

/// Rounds of listing and stopping threads before a target that keeps creating
/// new ones is given up on.
const MAX_SEIZE_ROUNDS: usize = 256;

impl PtraceGuard {
    /// Stop every thread of `pid`, including those created while the others
    /// were being stopped: one thread left running could still `exec` another
    /// program into the process that is about to be read.
    fn seize_all(pid: u32) -> Result<Self> {
        let mut guard = Self {
            seized_tids: Vec::new(),
        };
        let mut seen = std::collections::HashSet::new();
        for _ in 0..MAX_SEIZE_ROUNDS {
            let mut fresh = super::process_tids(pid);
            fresh.retain(|&tid| seen.insert(tid));
            if fresh.is_empty() {
                if guard.seized_tids.is_empty() {
                    return Err(TmError::platform(
                        "ptrace_seize",
                        "no live threads could be seized",
                    ));
                }
                return Ok(guard);
            }
            guard.seize(&fresh)?;
        }
        Err(TmError::platform(
            "ptrace_seize",
            "the process keeps creating threads",
        ))
    }

    fn seize(&mut self, tids: &[u32]) -> Result<()> {
        for &tid in tids {
            let Ok(tid_t) = libc::pid_t::try_from(tid) else {
                continue;
            };
            if let Err(err) = trace_control(TraceControl::Seize, tid_t) {
                if err.raw_os_error() == Some(libc::ESRCH) {
                    continue;
                }
                if matches!(err.raw_os_error(), Some(libc::EPERM | libc::EACCES)) {
                    return Err(TmError::Io(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        format!("ptrace_seize: {err}"),
                    )));
                }
                return Err(TmError::platform("ptrace_seize", err.to_string()));
            }
            self.seized_tids.push(tid_t);

            if let Err(err) = trace_control(TraceControl::Interrupt, tid_t)
                && err.raw_os_error() != Some(libc::ESRCH)
            {
                return Err(TmError::platform("ptrace_interrupt", err.to_string()));
            }
            while wait_for_tracee(tid_t, libc::__WALL)
                .is_err_and(|err| err.kind() == std::io::ErrorKind::Interrupted)
            {}
        }
        Ok(())
    }
}

impl Drop for PtraceGuard {
    fn drop(&mut self) {
        for &tid in &self.seized_tids {
            if trace_control(TraceControl::Detach, tid).is_err() {
                let _ = trace_control(TraceControl::Interrupt, tid);
                let _ = wait_for_tracee(tid, libc::__WALL | libc::WNOHANG);
                let _ = trace_control(TraceControl::Detach, tid);
            }
        }
    }
}

/// Limits for a dump that a more privileged process writes for a user.
pub(super) struct OnBehalfOf<'a> {
    /// The target must pass [`check_same_uid_dumpable`] for this user while all
    /// its threads are stopped. A check made earlier proves nothing, because PID
    /// and start time survive an `exec` of a setuid program.
    pub(super) uid: u32,
    /// Asked before every chunk. The target stays stopped until the dump ends,
    /// so somebody has to be able to end it.
    pub(super) keep_going: &'a dyn Fn() -> Result<()>,
}

/// Left free on the file system a privileged dump goes to.
const DUMP_SPACE_RESERVE: u64 = 64 * 1024 * 1024;

/// Refuse a dump the user could not have written without the service, which may
/// use the blocks a file system reserves for root.
fn check_space(out: &File, needed: u64) -> Result<()> {
    let space = rustix::fs::fstatvfs(out)
        .map_err(|error| TmError::platform("check free space", error.to_string()))?;
    let available = space.f_bavail.saturating_mul(space.f_frsize);
    if needed.saturating_add(DUMP_SPACE_RESERVE) > available {
        return Err(TmError::platform(
            "create dump",
            format!(
                "the dump needs {} MiB, but only {} MiB are free",
                needed.div_ceil(1024 * 1024),
                available / (1024 * 1024)
            ),
        ));
    }
    Ok(())
}

/// Write an ELF64 `ET_CORE` dump of `pid` to `out`.
pub(super) fn write_core_dump(
    pid: u32,
    expected_start_ticks: Option<i64>,
    on_behalf_of: Option<OnBehalfOf<'_>>,
    dump_type: DumpType,
    out: &mut File,
    progress: Option<&dyn Fn(u64, u64)>,
) -> Result<()> {
    if pid == std::process::id() {
        return Err(TmError::platform(
            "create dump",
            "cannot ptrace-dump TRusty Task Man itself",
        ));
    }
    if EM_HOST == 0 || REGSET_BYTES == 0 {
        return Err(TmError::Unsupported("core dump on this CPU architecture"));
    }

    super::verify_process_identity(pid, expected_start_ticks)?;
    let guard = PtraceGuard::seize_all(pid)?;
    super::verify_process_identity(pid, expected_start_ticks)?;

    let mut thread_regs = Vec::with_capacity(guard.seized_tids.len());
    let mut stack_pointers = Vec::with_capacity(guard.seized_tids.len());
    for &tid in &guard.seized_tids {
        let gprs = read_regset(tid, NT_PRSTATUS, REGSET_BYTES)?;
        if let Some(sp) = extract_stack_pointer(&gprs) {
            stack_pointers.push(sp);
        }
        let fprs = read_regset(tid, NT_PRFPREG, FPREGSET_BYTES).ok();
        thread_regs.push((tid as u32, gprs, fprs));
    }
    // Every register read above succeeded, so every thread is still stopped and
    // the process stays the program it is now. Nothing has been written yet.
    if let Some(user) = &on_behalf_of {
        check_same_uid_dumpable(pid, user.uid)?;
    }

    let maps_text = std::fs::read_to_string(format!("/proc/{pid}/maps"))
        .map_err(|error| TmError::platform("read /proc/pid/maps", error.to_string()))?;
    let all_vmas = parse_proc_maps(&maps_text);
    let selected_vmas = select_vmas_for_dump_type(&all_vmas, dump_type, &stack_pointers);

    let auxv = std::fs::read(format!("/proc/{pid}/auxv")).unwrap_or_default();
    let prpsinfo = build_prpsinfo(pid);

    let mut note_bytes = Vec::new();
    append_note(&mut note_bytes, b"CORE\0", NT_PRPSINFO, &prpsinfo);
    if !auxv.is_empty() {
        append_note(&mut note_bytes, b"CORE\0", NT_AUXV, &auxv);
    }
    if let Some(nt_file) = build_nt_file(&all_vmas) {
        append_note(&mut note_bytes, b"CORE\0", NT_FILE, &nt_file);
    }
    for (tid, gprs, fprs) in &thread_regs {
        let prstatus = build_prstatus(pid, *tid, gprs, fprs.is_some());
        append_note(&mut note_bytes, b"CORE\0", NT_PRSTATUS, &prstatus);
        if let Some(fprs) = fprs {
            append_note(&mut note_bytes, b"CORE\0", NT_PRFPREG, fprs);
        }
    }

    let phnum = 1usize + selected_vmas.len();
    let phnum_u16 = u16::try_from(phnum)
        .map_err(|_| TmError::platform("create dump", "too many memory segments for ELF64"))?;
    let ehdr_size = 64u64;
    let phdr_size = 56u64;
    let note_offset = ehdr_size + phnum as u64 * phdr_size;
    let note_size = note_bytes.len() as u64;
    let mut data_offset = align_up(note_offset + note_size, 4096);

    let total_bytes: u64 = selected_vmas.iter().map(|v| v.end - v.start).sum();
    if let Some(cb) = progress {
        cb(0, total_bytes);
    }

    out.seek(SeekFrom::Start(0))
        .map_err(|e| TmError::platform("seek dump file", e.to_string()))?;
    out.set_len(0)
        .map_err(|e| TmError::platform("truncate dump file", e.to_string()))?;
    if on_behalf_of.is_some() {
        check_space(out, data_offset.saturating_add(total_bytes))?;
    }

    let ehdr = build_elf64_ehdr(phnum_u16);
    out.write_all(&ehdr)
        .map_err(|e| TmError::platform("write ELF header", e.to_string()))?;

    let note_phdr = build_elf64_phdr(PT_NOTE, 0, note_offset, 0, note_size, 0, 4);
    out.write_all(&note_phdr)
        .map_err(|e| TmError::platform("write PT_NOTE header", e.to_string()))?;

    let mut seg_offsets = Vec::with_capacity(selected_vmas.len());
    for vma in &selected_vmas {
        let len = vma.end - vma.start;
        let flags = (if vma.read { PF_R } else { 0 })
            | (if vma.write { PF_W } else { 0 })
            | (if vma.exec { PF_X } else { 0 });
        let phdr = build_elf64_phdr(PT_LOAD, flags, data_offset, vma.start, len, len, 4096);
        out.write_all(&phdr)
            .map_err(|e| TmError::platform("write PT_LOAD header", e.to_string()))?;
        seg_offsets.push(data_offset);
        data_offset = data_offset
            .checked_add(len)
            .ok_or_else(|| TmError::platform("create dump", "dump file size overflow"))?;
    }

    out.write_all(&note_bytes)
        .map_err(|e| TmError::platform("write PT_NOTE payload", e.to_string()))?;

    let mem_file = File::open(format!("/proc/{pid}/mem")).ok();
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut written_total = 0u64;

    for (vma, &seg_off) in selected_vmas.iter().zip(&seg_offsets) {
        let current_pos = out
            .stream_position()
            .map_err(|e| TmError::platform("seek dump file", e.to_string()))?;
        if seg_off > current_pos {
            let pad = (seg_off - current_pos) as usize;
            let zeros = vec![0u8; pad];
            out.write_all(&zeros)
                .map_err(|e| TmError::platform("pad dump file", e.to_string()))?;
        }
        let mut addr = vma.start;
        while addr < vma.end {
            if let Some(user) = &on_behalf_of {
                (user.keep_going)()?;
            }
            let chunk_len = ((vma.end - addr) as usize).min(CHUNK_SIZE);
            let slice = &mut buf[..chunk_len];
            read_target_memory(pid, mem_file.as_ref(), addr, slice);
            out.write_all(slice)
                .map_err(|e| TmError::platform("write dump segment", e.to_string()))?;
            addr += chunk_len as u64;
            written_total += chunk_len as u64;
            if let Some(cb) = progress {
                cb(written_total, total_bytes);
            }
        }
    }

    out.flush()
        .map_err(|e| TmError::platform("flush dump file", e.to_string()))?;
    let _ = out.sync_data();
    drop(guard);
    Ok(())
}

/// The `ptrace` requests that only change whether a thread runs.
#[derive(Clone, Copy)]
enum TraceControl {
    Seize,
    Interrupt,
    Detach,
}

fn trace_control(request: TraceControl, tid: libc::pid_t) -> std::io::Result<()> {
    let request = match request {
        TraceControl::Seize => libc::PTRACE_SEIZE,
        TraceControl::Interrupt => libc::PTRACE_INTERRUPT,
        TraceControl::Detach => libc::PTRACE_DETACH,
    };
    let none = std::ptr::null_mut::<libc::c_void>();
    // SAFETY: these requests touch no memory, here or in the other process, and
    // take no address and no data.
    match unsafe { libc::ptrace(request, tid, none, none) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// `waitpid` for a traced thread, whose state is of no interest.
fn wait_for_tracee(tid: libc::pid_t, options: libc::c_int) -> std::io::Result<()> {
    let mut status: libc::c_int = 0;
    // SAFETY: writes one number.
    match unsafe { libc::waitpid(tid, &mut status, options) } {
        -1 => Err(std::io::Error::last_os_error()),
        _ => Ok(()),
    }
}

fn read_regset(tid: libc::pid_t, note_type: u32, expected_len: usize) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; expected_len];
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr().cast::<libc::c_void>(),
        iov_len: expected_len,
    };
    // SAFETY: the kernel writes at most `iov_len` bytes to `buf`, and the length
    // it wrote to `iov`. Both outlive the call.
    let rc = unsafe {
        libc::ptrace(
            libc::PTRACE_GETREGSET,
            tid,
            note_type as usize as *mut libc::c_void,
            (&raw mut iov).cast::<libc::c_void>(),
        )
    };
    if rc != 0 {
        return Err(TmError::platform(
            "ptrace_getregset",
            std::io::Error::last_os_error().to_string(),
        ));
    }
    buf.truncate(iov.iov_len.min(expected_len));
    Ok(buf)
}

#[cfg(target_arch = "x86_64")]
fn extract_stack_pointer(gprs: &[u8]) -> Option<u64> {
    // `user_regs_struct.rsp` is at index 19 (offset 19 * 8 = 152).
    let off = 19 * 8;
    let bytes: [u8; 8] = gprs.get(off..off + 8)?.try_into().ok()?;
    Some(u64::from_le_bytes(bytes))
}

#[cfg(target_arch = "aarch64")]
fn extract_stack_pointer(gprs: &[u8]) -> Option<u64> {
    // `user_pt_regs.sp` is at index 31 (offset 31 * 8 = 248).
    let off = 31 * 8;
    let bytes: [u8; 8] = gprs.get(off..off + 8)?.try_into().ok()?;
    Some(u64::from_le_bytes(bytes))
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn extract_stack_pointer(_gprs: &[u8]) -> Option<u64> {
    None
}

fn read_target_memory(pid: u32, mem_file: Option<&File>, addr: u64, out: &mut [u8]) {
    let local_iov = libc::iovec {
        iov_base: out.as_mut_ptr().cast::<libc::c_void>(),
        iov_len: out.len(),
    };
    let remote_iov = libc::iovec {
        iov_base: addr as usize as *mut libc::c_void,
        iov_len: out.len(),
    };
    // SAFETY: writes at most `out.len()` bytes to `out`. The remote address is
    // only looked up in the other process.
    let n = unsafe {
        libc::process_vm_readv(
            pid as libc::pid_t,
            &raw const local_iov,
            1,
            &raw const remote_iov,
            1,
            0,
        )
    };
    if n == out.len() as isize {
        return;
    }
    out.fill(0);
    if let Some(mem) = mem_file {
        let _ = mem.read_at(out, addr);
    }
}

pub(crate) fn parse_proc_maps(text: &str) -> Vec<VmaRegion> {
    let mut regions = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(range) = parts.next() else {
            continue;
        };
        let Some(perms) = parts.next() else {
            continue;
        };
        let Some(off_hex) = parts.next() else {
            continue;
        };
        let _dev = parts.next();
        let _inode = parts.next();
        let Some((start_hex, end_hex)) = range.split_once('-') else {
            continue;
        };
        let Ok(start) = u64::from_str_radix(start_hex, 16) else {
            continue;
        };
        let Ok(end) = u64::from_str_radix(end_hex, 16) else {
            continue;
        };
        if end <= start {
            continue;
        }
        let file_offset = u64::from_str_radix(off_hex, 16).unwrap_or(0);
        let perm_bytes = perms.as_bytes();
        if perm_bytes.len() < 4 {
            continue;
        }
        let pathname = line
            .splitn(6, char::is_whitespace)
            .nth(5)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        regions.push(VmaRegion {
            start,
            end,
            read: perm_bytes[0] == b'r',
            write: perm_bytes[1] == b'w',
            exec: perm_bytes[2] == b'x',
            shared: perm_bytes[3] == b's',
            file_offset,
            pathname,
        });
    }
    regions
}

pub(crate) fn select_vmas_for_dump_type(
    all_vmas: &[VmaRegion],
    dump_type: DumpType,
    stack_pointers: &[u64],
) -> Vec<VmaRegion> {
    let mut out = Vec::new();
    for vma in all_vmas {
        if !vma.read {
            continue;
        }
        let path = vma.pathname.as_deref().unwrap_or("");
        if path == "[vsyscall]" || (path.starts_with("/dev/") && !path.starts_with("/dev/shm/")) {
            continue;
        }
        let is_stack_or_vdso = path == "[stack]"
            || path.starts_with("[stack:")
            || path == "[vdso]"
            || path == "[vvar]";
        match dump_type {
            DumpType::Minimal => {
                if is_stack_or_vdso {
                    out.push(vma.clone());
                    continue;
                }
                if !vma.shared
                    && vma.write
                    && let Some(&sp) = stack_pointers
                        .iter()
                        .find(|&&sp| sp >= vma.start && sp < vma.end)
                {
                    let win_start =
                        sp.saturating_sub(MINIMAL_STACK_HALF_WINDOW).max(vma.start) & !0xFFF;
                    let win_end = ((sp
                        .saturating_add(MINIMAL_STACK_HALF_WINDOW)
                        .saturating_add(0xFFF))
                        & !0xFFF)
                        .min(vma.end);
                    if win_end > win_start {
                        let mut clamped = vma.clone();
                        clamped.start = win_start;
                        clamped.end = win_end;
                        out.push(clamped);
                    }
                }
            }
            DumpType::Limited => {
                if is_stack_or_vdso || (!vma.shared && vma.write) {
                    out.push(vma.clone());
                }
            }
            DumpType::Normal => {
                if !vma.shared {
                    out.push(vma.clone());
                }
            }
            DumpType::Full => {
                out.push(vma.clone());
            }
        }
    }
    out
}

fn build_prpsinfo(pid: u32) -> [u8; 136] {
    let mut buf = [0u8; 136];
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    let comm = stat
        .find('(')
        .and_then(|o| stat.rfind(')').map(|c| &stat[o + 1..c]))
        .unwrap_or("process");
    let fname_bytes = comm.as_bytes();
    let fname_len = fname_bytes.len().min(15);
    buf[40..40 + fname_len].copy_from_slice(&fname_bytes[..fname_len]);

    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    let args: Vec<u8> = cmdline
        .iter()
        .map(|&b| if b == 0 { b' ' } else { b })
        .collect();
    let args_len = args.len().min(79);
    buf[56..56 + args_len].copy_from_slice(&args[..args_len]);
    buf[24..28].copy_from_slice(&(pid as i32).to_le_bytes());
    buf
}

fn build_prstatus(pid: u32, tid: u32, gprs: &[u8], fp_valid: bool) -> Vec<u8> {
    let header_len = 112usize;
    let total = header_len + REGSET_BYTES + 8;
    let mut buf = vec![0u8; total];
    buf[32..36].copy_from_slice(&(tid as i32).to_le_bytes());
    buf[36..40].copy_from_slice(&(pid as i32).to_le_bytes());
    let copy_len = gprs.len().min(REGSET_BYTES);
    buf[header_len..header_len + copy_len].copy_from_slice(&gprs[..copy_len]);
    if fp_valid {
        let fp_off = header_len + REGSET_BYTES;
        buf[fp_off..fp_off + 4].copy_from_slice(&1i32.to_le_bytes());
    }
    buf
}

fn build_nt_file(all_vmas: &[VmaRegion]) -> Option<Vec<u8>> {
    let backed: Vec<&VmaRegion> = all_vmas
        .iter()
        .filter(|v| v.pathname.as_deref().is_some_and(|p| p.starts_with('/')))
        .collect();
    if backed.is_empty() {
        return None;
    }
    let mut buf = Vec::with_capacity(16 + backed.len() * 48);
    buf.extend_from_slice(&(backed.len() as u64).to_le_bytes());
    buf.extend_from_slice(&4096u64.to_le_bytes());
    for v in &backed {
        buf.extend_from_slice(&v.start.to_le_bytes());
        buf.extend_from_slice(&v.end.to_le_bytes());
        buf.extend_from_slice(&(v.file_offset / 4096).to_le_bytes());
    }
    for v in &backed {
        if let Some(path) = v.pathname.as_deref() {
            buf.extend_from_slice(path.as_bytes());
        }
        buf.push(0);
    }
    Some(buf)
}

fn append_note(out: &mut Vec<u8>, name: &[u8], n_type: u32, desc: &[u8]) {
    out.extend_from_slice(&(name.len() as u32).to_le_bytes());
    out.extend_from_slice(&(desc.len() as u32).to_le_bytes());
    out.extend_from_slice(&n_type.to_le_bytes());
    out.extend_from_slice(name);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
    out.extend_from_slice(desc);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

fn build_elf64_ehdr(phnum: u16) -> [u8; 64] {
    let mut ehdr = [0u8; 64];
    ehdr[0..4].copy_from_slice(&ELF_MAGIC);
    ehdr[4] = ELFCLASS64;
    ehdr[5] = ELFDATA2LSB;
    ehdr[6] = EV_CURRENT as u8;
    ehdr[16..18].copy_from_slice(&ET_CORE.to_le_bytes());
    ehdr[18..20].copy_from_slice(&EM_HOST.to_le_bytes());
    ehdr[20..24].copy_from_slice(&EV_CURRENT.to_le_bytes());
    ehdr[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
    ehdr[52..54].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
    ehdr[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
    ehdr[56..58].copy_from_slice(&phnum.to_le_bytes()); // e_phnum
    ehdr
}

fn build_elf64_phdr(
    p_type: u32,
    p_flags: u32,
    p_offset: u64,
    p_vaddr: u64,
    p_filesz: u64,
    p_memsz: u64,
    p_align: u64,
) -> [u8; 56] {
    let mut phdr = [0u8; 56];
    phdr[0..4].copy_from_slice(&p_type.to_le_bytes());
    phdr[4..8].copy_from_slice(&p_flags.to_le_bytes());
    phdr[8..16].copy_from_slice(&p_offset.to_le_bytes());
    phdr[16..24].copy_from_slice(&p_vaddr.to_le_bytes());
    phdr[32..40].copy_from_slice(&p_filesz.to_le_bytes());
    phdr[40..48].copy_from_slice(&p_memsz.to_le_bytes());
    phdr[48..56].copy_from_slice(&p_align.to_le_bytes());
    phdr
}

fn align_up(value: u64, align: u64) -> u64 {
    (value + align - 1) & !(align - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_proc_maps_and_select_vmas_cover_all_dump_types() {
        let sample = "\
00400000-00401000 r-xp 00000000 08:01 123 /usr/bin/app\n\
00600000-00602000 rw-p 00001000 08:01 123 /usr/bin/app\n\
7f000000-7f010000 rw-s 00000000 00:05 999 /dev/shm/shared\n\
7fff0000-7fff4000 rw-p 00000000 00:00 0 [stack]\n\
7fff8000-7fff9000 r-xp 00000000 00:00 0 [vdso]\n\
ffffffffff600000-ffffffffff601000 --xp 00000000 00:00 0 [vsyscall]\n\
";
        let vmas = parse_proc_maps(sample);
        assert_eq!(vmas.len(), 6);

        let min = select_vmas_for_dump_type(&vmas, DumpType::Minimal, &[0x7fff_2000]);
        assert_eq!(min.len(), 2); // [stack] + [vdso]

        let lim = select_vmas_for_dump_type(&vmas, DumpType::Limited, &[0x7fff_2000]);
        assert_eq!(lim.len(), 3); // rw-p + [stack] + [vdso]

        let norm = select_vmas_for_dump_type(&vmas, DumpType::Normal, &[0x7fff_2000]);
        assert_eq!(norm.len(), 4); // all private readable

        let full = select_vmas_for_dump_type(&vmas, DumpType::Full, &[0x7fff_2000]);
        assert_eq!(full.len(), 5); // all readable incl rw-s, excl vsyscall
    }

    #[test]
    fn write_core_dump_produces_valid_elf64_for_live_child() {
        let Ok(mut child) = std::process::Command::new("/bin/sleep").arg("10").spawn() else {
            return;
        };
        let pid = child.id();
        let start_ticks = crate::linux::read_proc_start_ticks(pid).expect("child start ticks");
        let path = std::env::temp_dir().join(format!("tm-core-test-{pid}.core"));
        let mut file = File::create(&path).expect("create temp core file");

        let uid = std::fs::metadata(format!("/proc/{pid}"))
            .expect("child owner")
            .uid();
        // The broker's check has to hold for the stopped process, not only
        // before: a target that changed hands must leave the file empty.
        let refused = write_core_dump(
            pid,
            Some(start_ticks),
            Some(OnBehalfOf {
                uid: uid + 1,
                keep_going: &|| Ok(()),
            }),
            DumpType::Full,
            &mut file,
            None,
        );
        assert!(
            matches!(&refused, Err(TmError::Io(error))
                if error.kind() == std::io::ErrorKind::PermissionDenied),
            "{refused:?}"
        );
        assert_eq!(file.metadata().expect("core file").len(), 0);

        let stopped = write_core_dump(
            pid,
            Some(start_ticks),
            Some(OnBehalfOf {
                uid,
                keep_going: &|| Err(TmError::platform("create dump", "out of time")),
            }),
            DumpType::Full,
            &mut file,
            None,
        );
        assert!(
            stopped.is_err_and(|error| error.to_string().contains("out of time")),
            "the service has to be able to end a dump"
        );
        assert!(check_space(&file, 0).is_ok());
        assert!(check_space(&file, u64::MAX).is_err());

        write_core_dump(
            pid,
            Some(start_ticks),
            Some(OnBehalfOf {
                uid,
                keep_going: &|| Ok(()),
            }),
            DumpType::Minimal,
            &mut file,
            None,
        )
        .expect("write minimal core dump");

        let bytes = std::fs::read(&path).expect("read core dump");
        assert!(bytes.len() >= 64 + 56 * 2);
        assert_eq!(&bytes[0..4], &ELF_MAGIC);
        assert_eq!(bytes[4], ELFCLASS64);
        assert_eq!(bytes[5], ELFDATA2LSB);
        assert_eq!(u16::from_le_bytes([bytes[16], bytes[17]]), ET_CORE);
        assert_eq!(u16::from_le_bytes([bytes[18], bytes[19]]), EM_HOST);
        let phnum = u16::from_le_bytes([bytes[56], bytes[57]]);
        assert!(phnum >= 2);
        assert_eq!(
            u32::from_le_bytes(bytes[64..68].try_into().unwrap()),
            PT_NOTE
        );

        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_file(&path);
    }
}
