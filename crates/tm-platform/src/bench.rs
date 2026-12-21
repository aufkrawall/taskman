//! Cross-platform types and entry point for the disk speed benchmark.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BenchRowId {
    Seq1mQ8,
    Seq1mQ1,
    Rnd4kQ32,
    Rnd4kQ1,
}

impl BenchRowId {
    pub const ALL: [Self; 4] = [Self::Seq1mQ8, Self::Seq1mQ1, Self::Rnd4kQ32, Self::Rnd4kQ1];

    pub fn label(self) -> &'static str {
        match self {
            Self::Seq1mQ8 => "SEQ1M Q8T1",
            Self::Seq1mQ1 => "SEQ1M Q1T1",
            Self::Rnd4kQ32 => "RND4K Q32T1",
            Self::Rnd4kQ1 => "RND4K Q1T1",
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct BenchRowResult {
    pub read_mbps: Option<f64>,
    pub write_mbps: Option<f64>,
    pub read_iops: Option<f64>,
    pub write_iops: Option<f64>,
}

#[derive(Debug, Clone, Default)]
pub struct BenchProgress {
    pub running: bool,
    pub progress: f32,
    pub status: String,
    pub error: Option<String>,
    pub rows: [BenchRowResult; 4],
}

#[derive(Debug, Clone)]
pub struct BenchConfig {
    pub target_dir: PathBuf,
    pub size_mib: u32,
    pub passes: u32,
}

#[derive(Clone)]
pub struct DiskBenchControl {
    cancel: Arc<AtomicBool>,
    state: Arc<Mutex<BenchProgress>>,
}

impl DiskBenchControl {
    pub fn new(cancel: Arc<AtomicBool>, state: Arc<Mutex<BenchProgress>>) -> Self {
        Self { cancel, state }
    }

    pub fn poll(&self) -> BenchProgress {
        tm_core::sync::lock(&self.state).clone()
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn is_running(&self) -> bool {
        tm_core::sync::lock(&self.state).running
    }
}

pub fn start_disk_benchmark(config: BenchConfig) -> Result<DiskBenchControl, String> {
    #[cfg(target_os = "windows")]
    {
        crate::win::disk_bench::start(config)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = config;
        Err("Disk speed benchmark is currently implemented on Windows only.".into())
    }
}
