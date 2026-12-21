//! Driverless H2testw-style storage capacity & integrity verification.
//!
//! Writes deterministic, offset-tagged 512-byte sectors into 1 GiB chunk files
//! (`1.h2v`, `2.h2v`, …) inside a dedicated `<target>/taskman_verify/` folder,
//! flushes them to storage, and reads them back to detect corrupted, missing,
//! or address-wrapped sectors (common on counterfeit USB flash drives).
//!
//! On Windows, writes use `FILE_FLAG_WRITE_THROUGH` and reads use
//! `FILE_FLAG_NO_BUFFERING` so verification checks the actual device instead of
//! the OS page cache. Never modifies or deletes user files outside
//! `taskman_verify/`.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

const TEST_DIR_NAME: &str = "taskman_verify";
const SECTOR_SIZE: usize = 512;
const CHUNK_BUF_SIZE: usize = 1024 * 1024; // 1 MiB I/O buffer
const MAX_FILE_BYTES: u64 = 1024 * 1024 * 1024; // 1 GiB per chunk file
const FREE_SPACE_RESERVE: u64 = 64 * 1024 * 1024; // Leave 64 MiB free

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyMode {
    WriteAndVerify,
    VerifyOnly,
}

#[derive(Debug, Clone)]
pub struct VerifyConfig {
    pub target_dir: PathBuf,
    pub mode: VerifyMode,
    /// `None` = fill all available free space (minus reserve).
    pub limit_mib: Option<u64>,
    pub endless_verify: bool,
}

#[derive(Debug, Clone, Default)]
pub struct VerifyProgress {
    pub running: bool,
    pub progress: f32,
    pub status: String,
    pub error: Option<String>,
    pub total_target_bytes: u64,
    pub written_bytes: u64,
    pub verified_ok_bytes: u64,
    pub corrupted_bytes: u64,
    pub first_error_offset: Option<u64>,
    pub write_mbps: Option<f64>,
    pub read_mbps: Option<f64>,
    pub verify_passes: u32,
    pub has_test_files: bool,
}

#[derive(Clone)]
pub struct DiskVerifyControl {
    cancel: Arc<AtomicBool>,
    state: Arc<Mutex<VerifyProgress>>,
}

impl DiskVerifyControl {
    pub fn new(cancel: Arc<AtomicBool>, state: Arc<Mutex<VerifyProgress>>) -> Self {
        Self { cancel, state }
    }

    pub fn poll(&self) -> VerifyProgress {
        tm_core::sync::lock(&self.state).clone()
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub fn test_dir_for(target_dir: &Path) -> PathBuf {
    target_dir.join(TEST_DIR_NAME)
}

pub fn existing_test_bytes(target_dir: &Path) -> u64 {
    list_test_files(&test_dir_for(target_dir))
        .into_iter()
        .filter_map(|p| fs::metadata(p).ok().map(|m| m.len()))
        .sum()
}

pub fn delete_test_files(target_dir: &Path) -> Result<usize, String> {
    let dir = test_dir_for(target_dir);
    if !dir.exists() {
        return Ok(0);
    }
    let files = list_test_files(&dir);
    let mut removed = 0usize;
    for path in files {
        fs::remove_file(&path).map_err(|e| format!("Failed to remove {}: {e}", path.display()))?;
        removed += 1;
    }
    let _ = fs::remove_dir(&dir);
    Ok(removed)
}

pub fn available_free_bytes(target_dir: &Path) -> Option<u64> {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        use windows::core::PCWSTR;
        let wide: Vec<u16> = target_dir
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
    #[cfg(not(target_os = "windows"))]
    {
        let _ = target_dir;
        None
    }
}

pub fn start_disk_verify(config: VerifyConfig) -> Result<DiskVerifyControl, String> {
    let cancel = Arc::new(AtomicBool::new(false));
    let state = Arc::new(Mutex::new(VerifyProgress {
        running: true,
        status: "Preparing…".into(),
        has_test_files: existing_test_bytes(&config.target_dir) > 0,
        ..Default::default()
    }));

    let cancel_bg = cancel.clone();
    let state_bg = state.clone();

    std::thread::Builder::new()
        .name("tm-disk-verify".into())
        .spawn(move || run_verify(config, cancel_bg, state_bg))
        .map_err(|e| format!("Failed to spawn verify thread: {e}"))?;

    Ok(DiskVerifyControl::new(cancel, state))
}

fn list_test_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut numbered: Vec<(u64, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) != Some("h2v") {
                return None;
            }
            let num = p.file_stem()?.to_str()?.parse::<u64>().ok()?;
            Some((num, p))
        })
        .collect();
    numbered.sort_by_key(|(n, _)| *n);
    numbered.into_iter().map(|(_, p)| p).collect()
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Fill `buf` with deterministic, offset-tagged 512-byte sectors starting at
/// absolute byte offset `start_offset`.
fn fill_sectors(buf: &mut [u8], start_offset: u64) {
    debug_assert_eq!(buf.len() % SECTOR_SIZE, 0);
    let mut offset = start_offset;
    for sector in buf.as_chunks_mut::<SECTOR_SIZE>().0 {
        let sector_index = offset / SECTOR_SIZE as u64;
        sector[0..8].copy_from_slice(&sector_index.to_le_bytes());
        let mut seed = sector_index;
        for chunk in sector[8..].as_chunks_mut::<8>().0 {
            seed = splitmix64(seed);
            *chunk = seed.to_le_bytes();
        }
        offset += SECTOR_SIZE as u64;
    }
}

/// Verify `buf` against the expected offset-tagged sector pattern, returning
/// `(ok_bytes, bad_bytes, first_bad_offset)`.
fn verify_sectors(buf: &[u8], start_offset: u64) -> (u64, u64, Option<u64>) {
    let mut ok = 0u64;
    let mut bad = 0u64;
    let mut first_bad: Option<u64> = None;
    let mut expected = [0u8; SECTOR_SIZE];
    let mut offset = start_offset;

    for sector in buf.chunks(SECTOR_SIZE) {
        if sector.len() < SECTOR_SIZE {
            break;
        }
        fill_sectors(&mut expected, offset);
        if sector == expected {
            ok += SECTOR_SIZE as u64;
        } else {
            bad += SECTOR_SIZE as u64;
            if first_bad.is_none() {
                first_bad = Some(offset);
            }
        }
        offset += SECTOR_SIZE as u64;
    }
    (ok, bad, first_bad)
}

fn open_write_file(path: &Path) -> Result<fs::File, String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_FLAG_WRITE_THROUGH;
        fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .custom_flags(FILE_FLAG_WRITE_THROUGH.0)
            .open(path)
            .map_err(|e| format!("Cannot create {}: {e}", path.display()))
    }
    #[cfg(not(target_os = "windows"))]
    {
        fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(path)
            .map_err(|e| format!("Cannot create {}: {e}", path.display()))
    }
}

fn open_read_file(path: &Path) -> Result<fs::File, String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_FLAG_NO_BUFFERING;
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_NO_BUFFERING.0)
            .open(path)
            .or_else(|_| fs::File::open(path))
            .map_err(|e| format!("Cannot open {}: {e}", path.display()))
    }
    #[cfg(not(target_os = "windows"))]
    {
        fs::File::open(path).map_err(|e| format!("Cannot open {}: {e}", path.display()))
    }
}

/// Page-aligned buffer (4096 B) so Windows `FILE_FLAG_NO_BUFFERING` succeeds.
fn aligned_buf(len: usize) -> (Vec<u8>, usize) {
    const ALIGN: usize = 4096;
    let raw = vec![0u8; len + ALIGN];
    let mis = (raw.as_ptr() as usize) % ALIGN;
    let off = if mis == 0 { 0 } else { ALIGN - mis };
    (raw, off)
}

fn run_verify(config: VerifyConfig, cancel: Arc<AtomicBool>, state: Arc<Mutex<VerifyProgress>>) {
    let dir = test_dir_for(&config.target_dir);

    if config.mode == VerifyMode::WriteAndVerify {
        if let Err(e) = fs::create_dir_all(&dir) {
            set_error(&state, format!("Cannot create {}: {e}", dir.display()));
            return;
        }
        // Clear any previous test chunks before writing fresh ones.
        let _ = list_test_files(&dir)
            .into_iter()
            .try_for_each(fs::remove_file);

        let free = available_free_bytes(&config.target_dir).unwrap_or(0);
        let max_safe = free.saturating_sub(FREE_SPACE_RESERVE);
        let target_bytes = match config.limit_mib {
            Some(mib) => {
                mib.saturating_mul(1024 * 1024)
                    .min(if free > 0 { max_safe } else { u64::MAX })
            }
            None => max_safe,
        };
        let target_bytes = (target_bytes / SECTOR_SIZE as u64) * SECTOR_SIZE as u64;
        if target_bytes < SECTOR_SIZE as u64 {
            set_error(&state, "Not enough free space to run capacity test.".into());
            return;
        }

        {
            let mut g = tm_core::sync::lock(&state);
            g.total_target_bytes = target_bytes;
            g.has_test_files = true;
            g.status = "Writing test data…".into();
        }

        let (mut raw, off) = aligned_buf(CHUNK_BUF_SIZE);
        let buf = &mut raw[off..off + CHUNK_BUF_SIZE];
        let mut written = 0u64;
        let mut file_idx = 1u64;
        let write_started = Instant::now();

        while written < target_bytes {
            if cancel.load(Ordering::Relaxed) {
                set_cancelled(&state);
                return;
            }
            let file_path = dir.join(format!("{file_idx}.h2v"));
            let mut file = match open_write_file(&file_path) {
                Ok(f) => f,
                Err(e) => {
                    set_error(&state, e);
                    return;
                }
            };
            let mut file_written = 0u64;
            while file_written < MAX_FILE_BYTES && written < target_bytes {
                if cancel.load(Ordering::Relaxed) {
                    let _ = file.sync_all();
                    set_cancelled(&state);
                    return;
                }
                let rem = (target_bytes - written)
                    .min(MAX_FILE_BYTES - file_written)
                    .min(CHUNK_BUF_SIZE as u64) as usize;
                let rem_aligned = (rem / SECTOR_SIZE) * SECTOR_SIZE;
                if rem_aligned == 0 {
                    break;
                }
                fill_sectors(&mut buf[..rem_aligned], written);
                if let Err(e) = file.write_all(&buf[..rem_aligned]) {
                    set_error(&state, format!("Write error at offset {written}: {e}"));
                    return;
                }
                written += rem_aligned as u64;
                file_written += rem_aligned as u64;
                let secs = write_started.elapsed().as_secs_f64().max(1e-6);
                let mbps = (written as f64 / (1024.0 * 1024.0)) / secs;
                let mut g = tm_core::sync::lock(&state);
                g.written_bytes = written;
                g.write_mbps = Some(mbps);
                g.progress = 0.5 * (written as f32 / target_bytes as f32);
                g.status = format!(
                    "Writing… {:.1} / {:.1} MiB ({mbps:.1} MB/s)",
                    written as f64 / (1024.0 * 1024.0),
                    target_bytes as f64 / (1024.0 * 1024.0)
                );
            }
            if let Err(e) = file.sync_all() {
                set_error(&state, format!("Flush error: {e}"));
                return;
            }
            file_idx += 1;
        }
    }

    // Verify pass(es)
    let mut pass = 0u32;
    loop {
        pass += 1;
        let files = list_test_files(&dir);
        if files.is_empty() {
            set_error(&state, format!("No test files found in {}.", dir.display()));
            return;
        }
        let total_bytes: u64 = files
            .iter()
            .filter_map(|p| fs::metadata(p).ok().map(|m| m.len()))
            .sum();
        if total_bytes == 0 {
            set_error(&state, "Test files are empty.".into());
            return;
        }

        {
            let mut g = tm_core::sync::lock(&state);
            g.total_target_bytes = total_bytes;
            g.verified_ok_bytes = 0;
            g.corrupted_bytes = 0;
            g.first_error_offset = None;
            g.verify_passes = pass;
            g.has_test_files = true;
            g.status = format!("Verifying (pass {pass})…");
        }

        let (mut raw, off) = aligned_buf(CHUNK_BUF_SIZE);
        let buf = &mut raw[off..off + CHUNK_BUF_SIZE];
        let mut global_offset = 0u64;
        let mut ok_total = 0u64;
        let mut bad_total = 0u64;
        let mut first_bad: Option<u64> = None;
        let read_started = Instant::now();

        for path in &files {
            if cancel.load(Ordering::Relaxed) {
                set_cancelled(&state);
                return;
            }
            let mut file = match open_read_file(path) {
                Ok(f) => f,
                Err(e) => {
                    set_error(&state, e);
                    return;
                }
            };
            loop {
                if cancel.load(Ordering::Relaxed) {
                    set_cancelled(&state);
                    return;
                }
                let n = match file.read(buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) => {
                        set_error(&state, format!("Read error at offset {global_offset}: {e}"));
                        return;
                    }
                };
                let n_aligned = (n / SECTOR_SIZE) * SECTOR_SIZE;
                let (ok, bad, fb) = verify_sectors(&buf[..n_aligned], global_offset);
                ok_total += ok;
                bad_total += bad;
                if first_bad.is_none() {
                    first_bad = fb;
                }
                global_offset += n as u64;
                let secs = read_started.elapsed().as_secs_f64().max(1e-6);
                let mbps = (global_offset as f64 / (1024.0 * 1024.0)) / secs;
                let base_prog = if config.mode == VerifyMode::WriteAndVerify {
                    0.5
                } else {
                    0.0
                };
                let span = if config.mode == VerifyMode::WriteAndVerify {
                    0.5
                } else {
                    1.0
                };
                let mut g = tm_core::sync::lock(&state);
                g.verified_ok_bytes = ok_total;
                g.corrupted_bytes = bad_total;
                g.first_error_offset = first_bad;
                g.read_mbps = Some(mbps);
                g.progress = base_prog + span * (global_offset as f32 / total_bytes as f32);
                g.status = format!(
                    "Verifying (pass {pass})… {:.1} / {:.1} MiB ({mbps:.1} MB/s)",
                    global_offset as f64 / (1024.0 * 1024.0),
                    total_bytes as f64 / (1024.0 * 1024.0)
                );
            }
        }

        if !config.endless_verify || cancel.load(Ordering::Relaxed) {
            let mut g = tm_core::sync::lock(&state);
            g.running = false;
            g.progress = 1.0;
            g.status = if bad_total == 0 {
                format!(
                    "Test finished without errors ({:.1} MiB OK).",
                    ok_total as f64 / (1024.0 * 1024.0)
                )
            } else {
                format!(
                    "ERRORS DETECTED: {:.1} MiB corrupted, {:.1} MiB OK.",
                    bad_total as f64 / (1024.0 * 1024.0),
                    ok_total as f64 / (1024.0 * 1024.0)
                )
            };
            return;
        }
    }
}

fn set_cancelled(state: &Mutex<VerifyProgress>) {
    let mut g = tm_core::sync::lock(state);
    g.running = false;
    g.status = "Cancelled".into();
}

fn set_error(state: &Mutex<VerifyProgress>, msg: String) {
    let mut g = tm_core::sync::lock(state);
    g.running = false;
    g.error = Some(msg);
    g.status = "Error".into();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sectors_are_deterministic_and_offset_unique() {
        let mut a = [0u8; SECTOR_SIZE * 2];
        let mut b = [0u8; SECTOR_SIZE * 2];
        fill_sectors(&mut a, 0);
        fill_sectors(&mut b, 0);
        assert_eq!(a, b);
        assert_ne!(&a[..SECTOR_SIZE], &a[SECTOR_SIZE..]);
    }

    #[test]
    fn verify_detects_clean_corrupt_and_wrapped_sectors() {
        let mut buf = [0u8; SECTOR_SIZE * 4];
        fill_sectors(&mut buf, 4096);
        assert_eq!(
            verify_sectors(&buf, 4096),
            (4 * SECTOR_SIZE as u64, 0, None)
        );

        // Corrupt sector 2
        buf[SECTOR_SIZE * 2 + 17] ^= 0xFF;
        assert_eq!(
            verify_sectors(&buf, 4096),
            (
                3 * SECTOR_SIZE as u64,
                SECTOR_SIZE as u64,
                Some(4096 + 1024)
            )
        );

        // Simulate address wrap (sector 0 repeated at offset 4096)
        let mut wrapped = [0u8; SECTOR_SIZE];
        fill_sectors(&mut wrapped, 0);
        assert_eq!(
            verify_sectors(&wrapped, 4096),
            (0, SECTOR_SIZE as u64, Some(4096))
        );
    }
}
