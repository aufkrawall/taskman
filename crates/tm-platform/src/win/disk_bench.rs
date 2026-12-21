//! Driverless CrystalDiskMark-style disk speed benchmark for Windows.
//!
//! Runs 4 standard profiles (`SEQ1M Q8T1`, `SEQ1M Q1T1`, `RND4K Q32T1`,
//! `RND4K Q1T1`) against a temporary file opened with
//! `FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH` so measurements reflect
//! real storage throughput instead of the OS page cache. Uses Win32 overlapped
//! I/O for multi-queue tests (`Q8`, `Q32`). The temporary file is always
//! removed on completion, cancellation, or error.

use crate::bench::{BenchConfig, BenchProgress, BenchRowId, DiskBenchControl};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_TEMPORARY, FILE_FLAG_NO_BUFFERING, FILE_FLAG_OVERLAPPED,
    FILE_FLAG_WRITE_THROUGH, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDiskFreeSpaceExW, OPEN_ALWAYS,
    ReadFile, SetEndOfFile, SetFilePointerEx, WriteFile,
};
use windows::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForMultipleObjects};
use windows::core::PCWSTR;

const PAGE_ALIGN: usize = 4096;
const SEQ_BLOCK: usize = 1024 * 1024; // 1 MiB
const RND_BLOCK: usize = 4096; // 4 KiB
const RND_OPS_MAX: usize = 4096; // Keep RND4K runs snappy (~16 MiB total per pass)

struct AlignedBuf {
    raw: Vec<u8>,
    offset: usize,
    len: usize,
}

impl AlignedBuf {
    fn new(len: usize, fill_seed: u64) -> Self {
        let mut raw = vec![0u8; len + PAGE_ALIGN];
        let misalign = (raw.as_ptr() as usize) % PAGE_ALIGN;
        let offset = if misalign == 0 {
            0
        } else {
            PAGE_ALIGN - misalign
        };
        let slice = &mut raw[offset..offset + len];
        // Fill with pseudo-random bytes so SSD controllers with compression
        // cannot cheat on sequential/random write speeds.
        let mut rng = fill_seed.max(1);
        for chunk in slice.as_chunks_mut::<8>().0 {
            rng = xorshift64(rng);
            *chunk = rng.to_le_bytes();
        }
        Self { raw, offset, len }
    }

    fn as_ptr(&self) -> *const u8 {
        unsafe { self.raw.as_ptr().add(self.offset) }
    }

    fn as_mut_ptr(&mut self) -> *mut u8 {
        unsafe { self.raw.as_mut_ptr().add(self.offset) }
    }
}

fn xorshift64(mut x: u64) -> u64 {
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    x
}

fn random_block_offset(rng: &mut u64, file_size: u64, block_size: usize) -> u64 {
    *rng = xorshift64(*rng);
    let blocks = (file_size / block_size as u64).max(1);
    (*rng % blocks) * block_size as u64
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// Choose a writable directory for the benchmark file on `target_dir`.
///
/// Standard users sometimes cannot create files directly in the root of `C:\`;
/// when the root matches the system drive's temp dir volume, fall back to
/// `std::env::temp_dir()`.
fn pick_bench_dir(target_dir: &Path) -> PathBuf {
    let probe = target_dir.join(format!(".tm_bench_probe_{}", std::process::id()));
    if std::fs::File::create(&probe).is_ok() {
        let _ = std::fs::remove_file(&probe);
        return target_dir.to_path_buf();
    }
    let tmp = std::env::temp_dir();
    let target_s = target_dir.to_string_lossy().to_ascii_lowercase();
    let tmp_s = tmp.to_string_lossy().to_ascii_lowercase();
    if target_s.len() >= 2 && tmp_s.starts_with(&target_s[..2]) {
        return tmp;
    }
    target_dir.to_path_buf()
}

fn available_free_bytes(dir: &Path) -> Option<u64> {
    let wide: Vec<u16> = dir
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut free_caller = 0u64;
    let mut total = 0u64;
    let mut total_free = 0u64;
    unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR::from_raw(wide.as_ptr()),
            Some(&mut free_caller),
            Some(&mut total),
            Some(&mut total_free),
        )
    }
    .ok()?;
    Some(free_caller)
}

pub fn start(config: BenchConfig) -> Result<DiskBenchControl, String> {
    let dir = pick_bench_dir(&config.target_dir);
    let size_bytes = (config.size_mib as u64) * 1024 * 1024;
    let min_free = size_bytes.saturating_add(32 * 1024 * 1024);
    if let Some(free) = available_free_bytes(&dir)
        && free < min_free
    {
        return Err(format!(
            "Not enough free space on {} (need ~{} MiB, available {} MiB)",
            dir.display(),
            min_free / (1024 * 1024),
            free / (1024 * 1024)
        ));
    }

    let cancel = Arc::new(AtomicBool::new(false));
    let state = Arc::new(Mutex::new(BenchProgress {
        running: true,
        status: "Preparing test file…".into(),
        ..Default::default()
    }));

    let cancel_bg = cancel.clone();
    let state_bg = state.clone();
    let passes = config.passes.clamp(1, 5);

    std::thread::Builder::new()
        .name("tm-disk-bench".into())
        .spawn(move || run_benchmark(dir, size_bytes, passes, cancel_bg, state_bg))
        .map_err(|e| format!("Failed to spawn benchmark thread: {e}"))?;

    Ok(DiskBenchControl::new(cancel, state))
}

const INTERVAL_SECS: u32 = 5;

fn cooldown_sleep(state: &Mutex<BenchProgress>, cancel: &AtomicBool, progress: f32) -> bool {
    for remaining in (1..=INTERVAL_SECS).rev() {
        update_status(state, format!("Interval time ({remaining} s)…"), progress);
        for _ in 0..10 {
            if cancel.load(Ordering::Relaxed) {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    true
}

fn run_benchmark(
    dir: PathBuf,
    size_bytes: u64,
    passes: u32,
    cancel: Arc<AtomicBool>,
    state: Arc<Mutex<BenchProgress>>,
) {
    let nonce = Instant::now().elapsed().as_nanos();
    let file_path = dir.join(format!(
        "taskman_bench_{}_{}.tmp",
        std::process::id(),
        nonce
    ));
    let _guard = TempFileGuard(file_path.clone());

    let wide: Vec<u16> = file_path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    let handle = match unsafe {
        CreateFileW(
            PCWSTR::from_raw(wide.as_ptr()),
            (GENERIC_READ | GENERIC_WRITE).0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_ALWAYS,
            FILE_ATTRIBUTE_TEMPORARY
                | FILE_FLAG_NO_BUFFERING
                | FILE_FLAG_WRITE_THROUGH
                | FILE_FLAG_OVERLAPPED,
            None,
        )
    } {
        Ok(h) => HandleGuard(h),
        Err(err) => {
            set_error(
                &state,
                format!("Cannot create benchmark file in {}: {err}", dir.display()),
            );
            return;
        }
    };

    // Pre-size the temporary file.
    if unsafe { SetFilePointerEx(handle.0, size_bytes as i64, None, Default::default()) }.is_err()
        || unsafe { SetEndOfFile(handle.0) }.is_err()
    {
        set_error(&state, "Failed to allocate benchmark test file".into());
        return;
    }

    let profiles: [(BenchRowId, usize, usize, bool); 4] = [
        (BenchRowId::Seq1mQ8, SEQ_BLOCK, 8, false),
        (BenchRowId::Seq1mQ1, SEQ_BLOCK, 1, false),
        (BenchRowId::Rnd4kQ32, RND_BLOCK, 32, true),
        (BenchRowId::Rnd4kQ1, RND_BLOCK, 1, true),
    ];

    let total_steps = (profiles.len() as u32) * 2 * passes;
    let mut done_steps = 0u32;

    // Pre-seed the file once sequentially before reading so NVMe SSDs do not
    // return zero-filled sparse pages on the first read test.
    if let Err(msg) = run_io_phase(handle.0, size_bytes, SEQ_BLOCK, 8, false, true, &cancel) {
        if cancel.load(Ordering::Relaxed) {
            set_cancelled(&state);
        } else {
            set_error(&state, msg);
        }
        return;
    }

    for (idx, (row_id, block_size, queue_depth, is_random)) in profiles.iter().enumerate() {
        let mut read_sum_mbps = 0.0f64;
        let mut read_sum_iops = 0.0f64;
        let mut read_ok = 0u32;
        let mut write_sum_mbps = 0.0f64;
        let mut write_sum_iops = 0.0f64;
        let mut write_ok = 0u32;

        // Read passes
        for p in 1..=passes {
            if cancel.load(Ordering::Relaxed) {
                set_cancelled(&state);
                return;
            }
            update_status(
                &state,
                format!("{} Read (pass {p}/{passes})", row_id.label()),
                done_steps as f32 / total_steps as f32,
            );
            match run_io_phase(
                handle.0,
                size_bytes,
                *block_size,
                *queue_depth,
                *is_random,
                false,
                &cancel,
            ) {
                Ok((mbps, iops)) => {
                    read_sum_mbps += mbps;
                    read_sum_iops += iops;
                    read_ok += 1;
                    let mut guard = tm_core::sync::lock(&state);
                    guard.rows[idx].read_mbps = Some(read_sum_mbps / read_ok as f64);
                    guard.rows[idx].read_iops = Some(read_sum_iops / read_ok as f64);
                }
                Err(_) if cancel.load(Ordering::Relaxed) => {
                    set_cancelled(&state);
                    return;
                }
                Err(msg) => {
                    set_error(&state, msg);
                    return;
                }
            }
            done_steps += 1;
        }

        if !cooldown_sleep(&state, &cancel, done_steps as f32 / total_steps as f32) {
            set_cancelled(&state);
            return;
        }

        // Write passes
        for p in 1..=passes {
            if cancel.load(Ordering::Relaxed) {
                set_cancelled(&state);
                return;
            }
            update_status(
                &state,
                format!("{} Write (pass {p}/{passes})", row_id.label()),
                done_steps as f32 / total_steps as f32,
            );
            match run_io_phase(
                handle.0,
                size_bytes,
                *block_size,
                *queue_depth,
                *is_random,
                true,
                &cancel,
            ) {
                Ok((mbps, iops)) => {
                    write_sum_mbps += mbps;
                    write_sum_iops += iops;
                    write_ok += 1;
                    let mut guard = tm_core::sync::lock(&state);
                    guard.rows[idx].write_mbps = Some(write_sum_mbps / write_ok as f64);
                    guard.rows[idx].write_iops = Some(write_sum_iops / write_ok as f64);
                }
                Err(_) if cancel.load(Ordering::Relaxed) => {
                    set_cancelled(&state);
                    return;
                }
                Err(msg) => {
                    set_error(&state, msg);
                    return;
                }
            }
            done_steps += 1;
        }

        if idx + 1 < profiles.len()
            && !cooldown_sleep(&state, &cancel, done_steps as f32 / total_steps as f32)
        {
            set_cancelled(&state);
            return;
        }
    }

    let mut guard = tm_core::sync::lock(&state);
    guard.running = false;
    guard.progress = 1.0;
    guard.status = "Completed".into();
}

struct IoSlot {
    ov: OVERLAPPED,
    event: HandleGuard,
    buf: AlignedBuf,
    in_flight: bool,
}

fn run_io_phase(
    handle: HANDLE,
    file_size: u64,
    block_size: usize,
    queue_depth: usize,
    is_random: bool,
    is_write: bool,
    cancel: &AtomicBool,
) -> Result<(f64, f64), String> {
    let total_ops = if is_random {
        ((file_size / block_size as u64) as usize).clamp(1, RND_OPS_MAX)
    } else {
        (file_size / block_size as u64).max(1) as usize
    };
    let qd = queue_depth.clamp(1, total_ops).min(64);

    let mut slots = Vec::with_capacity(qd);
    for i in 0..qd {
        let ev = unsafe { CreateEventW(None, true, false, None) }
            .map_err(|e| format!("CreateEventW failed: {e}"))?;
        slots.push(IoSlot {
            ov: OVERLAPPED::default(),
            event: HandleGuard(ev),
            buf: AlignedBuf::new(block_size, 0x9E37_79B9_7F4A_7C15 ^ (i as u64 + 1)),
            in_flight: false,
        });
    }

    let mut issued = 0usize;
    let mut completed = 0usize;
    let mut total_bytes = 0u64;
    let mut rng = 0xD1B5_4A32_D192_ED03u64 ^ file_size ^ (block_size as u64);
    let started = Instant::now();

    let submit = |slot: &mut IoSlot, offset: u64| -> Result<(), String> {
        unsafe {
            let _ = ResetEvent(slot.event.0);
        }
        slot.ov = OVERLAPPED::default();
        slot.ov.Anonymous.Anonymous.Offset = offset as u32;
        slot.ov.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
        slot.ov.hEvent = slot.event.0;

        let mut xfer = 0u32;
        let res = if is_write {
            let slice = unsafe { std::slice::from_raw_parts(slot.buf.as_ptr(), slot.buf.len) };
            unsafe { WriteFile(handle, Some(slice), Some(&mut xfer), Some(&mut slot.ov)) }
        } else {
            let slice =
                unsafe { std::slice::from_raw_parts_mut(slot.buf.as_mut_ptr(), slot.buf.len) };
            unsafe { ReadFile(handle, Some(slice), Some(&mut xfer), Some(&mut slot.ov)) }
        };

        if let Err(err) = res {
            let last = unsafe { GetLastError() };
            if last != ERROR_IO_PENDING {
                return Err(format!("Disk I/O failed: {err}"));
            }
        }
        slot.in_flight = true;
        Ok(())
    };

    // Prime initial queue
    for slot in &mut slots {
        if issued >= total_ops || cancel.load(Ordering::Relaxed) {
            break;
        }
        let offset = if is_random {
            random_block_offset(&mut rng, file_size, block_size)
        } else {
            (issued as u64) * block_size as u64
        };
        submit(slot, offset)?;
        issued += 1;
    }

    let mut handles: Vec<HANDLE> = Vec::with_capacity(qd);
    let mut slot_indices: Vec<usize> = Vec::with_capacity(qd);

    while completed < issued {
        handles.clear();
        slot_indices.clear();
        for (i, slot) in slots.iter().enumerate() {
            if slot.in_flight {
                handles.push(slot.event.0);
                slot_indices.push(i);
            }
        }
        if handles.is_empty() {
            break;
        }
        let wait = unsafe { WaitForMultipleObjects(&handles, false, 10_000) };
        let wait_idx = wait.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
        if wait_idx >= slot_indices.len() {
            return Err("Timed out waiting for disk I/O".into());
        }
        let si = slot_indices[wait_idx];
        let mut transferred = 0u32;
        let ok = unsafe { GetOverlappedResult(handle, &slots[si].ov, &mut transferred, false) };
        slots[si].in_flight = false;
        if let Err(err) = ok {
            return Err(format!("GetOverlappedResult failed: {err}"));
        }
        total_bytes += transferred as u64;
        completed += 1;

        if issued < total_ops && !cancel.load(Ordering::Relaxed) {
            let offset = if is_random {
                random_block_offset(&mut rng, file_size, block_size)
            } else {
                (issued as u64) * block_size as u64
            };
            submit(&mut slots[si], offset)?;
            issued += 1;
        }
    }

    if cancel.load(Ordering::Relaxed) {
        return Err("Cancelled".into());
    }

    let secs = started.elapsed().as_secs_f64().max(1e-6);
    Ok(calc_throughput_and_iops(total_bytes, completed, secs))
}

fn calc_throughput_and_iops(total_bytes: u64, ops: usize, secs: f64) -> (f64, f64) {
    let mbps = (total_bytes as f64 / (1024.0 * 1024.0)) / secs;
    let iops = ops as f64 / secs;
    (mbps, iops)
}

fn update_status(state: &Mutex<BenchProgress>, status: String, progress: f32) {
    let mut guard = tm_core::sync::lock(state);
    guard.status = status;
    guard.progress = progress.clamp(0.0, 1.0);
}

fn set_cancelled(state: &Mutex<BenchProgress>) {
    let mut guard = tm_core::sync::lock(state);
    guard.running = false;
    guard.status = "Cancelled".into();
}

fn set_error(state: &Mutex<BenchProgress>, msg: String) {
    let mut guard = tm_core::sync::lock(state);
    guard.running = false;
    guard.error = Some(msg);
    guard.status = "Error".into();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aligned_buf_is_page_aligned() {
        let buf = AlignedBuf::new(SEQ_BLOCK, 42);
        assert_eq!((buf.as_ptr() as usize) % PAGE_ALIGN, 0);
        assert_eq!(buf.len, SEQ_BLOCK);
    }

    #[test]
    fn random_offset_stays_within_file() {
        let file_size = 64 * 1024 * 1024;
        let mut rng = 12345u64;
        for _ in 0..1000 {
            let off = random_block_offset(&mut rng, file_size, RND_BLOCK);
            assert!(off < file_size);
            assert_eq!(off % RND_BLOCK as u64, 0);
        }
    }

    #[test]
    fn throughput_and_iops_math() {
        let (mbps, iops) = calc_throughput_and_iops(512 * 1024 * 1024, 512, 0.5);
        assert!((mbps - 1024.0).abs() < 0.01);
        assert!((iops - 1024.0).abs() < 0.01);
    }
}
