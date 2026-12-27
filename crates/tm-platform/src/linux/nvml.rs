//! Dynamic loader and cached enumeration for NVML, the NVIDIA management
//! library.
//!
//! `libnvidia-ml.so.1` is neither a build dependency nor present on every
//! machine, so it is opened at runtime (`dlopen`/`dlsym`, no crate, no link
//! flag) and the entry points are bound to the ABI shapes in
//! [`crate::linux_sensors`]. Loading happens once per process: a missing
//! library or a failed `nvmlInit_v2` is a permanent "not available", because
//! the sampler asks at 1 Hz and a retry every tick would be a storm instead of
//! a recovery.
//!
//! NVML reports per-adapter capability (a laptop dGPU has no fan, a vGPU no PCI
//! id), so every refused query — `NVML_ERROR_NOT_SUPPORTED` included — leaves
//! that field absent. Nothing here invents a value.

use crate::linux_sensors::{
    GpuSensors, NVML_CLOCK_GRAPHICS, NVML_CLOCK_MEM, NVML_ERROR_NO_PERMISSION,
    NVML_ERROR_NOT_SUPPORTED, NVML_SUCCESS, NVML_TEMPERATURE_GPU, NVML_TEMPERATURE_MEMORY,
    NvmlMemory, NvmlPciInfo, NvmlUtilization, nvml_bounded, nvml_clock_mhz,
    nvml_milliwatts_to_watts, nvml_percent, nvml_temperature_c, nvml_text,
};
use std::collections::{BTreeMap, HashMap};
use std::ffi::{CString, c_char, c_int, c_uint, c_ulonglong, c_void};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// `dlopen` mode from `<dlfcn.h>`, which `libc` does not expose for Linux.
/// Every Linux libc (glibc, musl) uses 2.
const RTLD_NOW: c_int = 0x2;
/// `NVML_DEVICE_NAME_V2_BUFFER_SIZE` and
/// `NVML_SYSTEM_DRIVER_VERSION_BUFFER_SIZE`.
const NAME_BUFFER: usize = 96;
const DRIVER_VERSION_BUFFER: usize = 80;
/// A host with more than a couple of GPUs is already exotic, and NVML itself
/// never reports more than a few dozen; the cap keeps a hostile library from
/// making the enumeration loop unbounded.
const MAX_DEVICES: u32 = 32;
/// One sampling tick asks once, and the answer describes every adapter, so a
/// tick never calls the driver once per card.
const CACHE_TTL: Duration = Duration::from_secs(1);
/// The driver's control device. It exists only while the kernel module is
/// loaded, and its mode decides whether an unprivileged token may use NVML at
/// all (Debian and Ubuntu ship it group `video` readable).
const CONTROL_DEVICE: &str = "/dev/nvidiactl";

/// Why `nvmlInit_v2` failed, kept so the fallback decision never re-probes the
/// driver. Set once, before `library()` can answer `None`.
static INIT_CODE: OnceLock<c_int> = OnceLock::new();

/// `nvmlInit_v2`, `nvmlShutdown`.
type Init = unsafe extern "C" fn() -> c_int;
/// `nvmlDeviceGetCount_v2`.
type DeviceCount = unsafe extern "C" fn(*mut c_uint) -> c_int;
/// `nvmlDeviceGetHandleByIndex_v2`.
type HandleByIndex = unsafe extern "C" fn(c_uint, *mut *mut c_void) -> c_int;
/// `nvmlDeviceGetName`.
type DeviceName = unsafe extern "C" fn(*mut c_void, *mut c_char, c_uint) -> c_int;
/// `nvmlSystemGetDriverVersion`.
type DriverVersion = unsafe extern "C" fn(*mut c_char, c_uint) -> c_int;
/// A query that takes a sensor or clock id: `nvmlDeviceGetTemperature`,
/// `nvmlDeviceGetClockInfo`.
type SelectedQuantity = unsafe extern "C" fn(*mut c_void, c_uint, *mut c_uint) -> c_int;
/// `nvmlDeviceGetGraphicsRunningProcesses_v3` / `…ComputeRunningProcesses_v3`.
type RunningProcesses =
    unsafe extern "C" fn(*mut c_void, *mut c_uint, *mut NvmlProcessInfo) -> c_int;
/// `nvmlDeviceGetProcessUtilization`.
type ProcessUtilization = unsafe extern "C" fn(
    *mut c_void,
    *mut NvmlProcessUtilizationSample,
    *mut c_uint,
    c_ulonglong,
) -> c_int;
/// `nvmlDeviceGetEncoderUtilization` / `…DecoderUtilization` (value, period).
type CodecUtilization = unsafe extern "C" fn(*mut c_void, *mut c_uint, *mut c_uint) -> c_int;

/// `nvmlProcessInfo_t` (= `nvmlProcessInfo_v2_t`, the `_v3` query's element):
/// `unsigned int pid; unsigned long long usedGpuMemory; unsigned int
/// gpuInstanceId; unsigned int computeInstanceId;` — 24 bytes.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct NvmlProcessInfo {
    pid: c_uint,
    used_gpu_memory: c_ulonglong,
    gpu_instance_id: c_uint,
    compute_instance_id: c_uint,
}

/// `nvmlProcessUtilizationSample_t`: pid, CPU timestamp (µs), then SM,
/// frame-buffer, encoder and decoder utilization in percent — 32 bytes.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct NvmlProcessUtilizationSample {
    pid: c_uint,
    /// When the driver took this sample, on its own CPU clock in *microseconds*
    /// since the Unix epoch — the same unit and clock as the
    /// `lastSeenTimeStamp` argument, which the driver compares against it.
    time_stamp: c_ulonglong,
    sm_util: c_uint,
    mem_util: c_uint,
    enc_util: c_uint,
    dec_util: c_uint,
}

// The element strides the driver writes; a mismatch would misread every entry
// after the first, so it is pinned at compile time.
const _: () = assert!(std::mem::size_of::<NvmlProcessInfo>() == 24);
const _: () = assert!(std::mem::size_of::<NvmlProcessUtilizationSample>() == 32);

/// `NVML_ERROR_INSUFFICIENT_SIZE` / `NVML_ERROR_NOT_FOUND`.
const NVML_ERROR_INSUFFICIENT_SIZE: c_int = 7;
const NVML_ERROR_NOT_FOUND: c_int = 6;
/// `usedGpuMemory` when the driver cannot attribute memory (WDDM, some vGPU).
const NVML_VALUE_NOT_AVAILABLE: c_ulonglong = c_ulonglong::MAX;
/// More processes than this on one GPU is not a desktop; the bound keeps a
/// misbehaving driver from making the buffer unbounded.
const MAX_PROCESSES: c_uint = 4096;
/// Room for one window's per-process utilization samples, allocated before the
/// call.
///
/// `nvmlDeviceGetProcessUtilization` takes a caller-provided sample array and
/// answers `NVML_ERROR_INSUFFICIENT_SIZE` when it is too small; the null-buffer
/// size probe belongs to the running-process lists, not to this query. A
/// desktop adapter names a handful of GPU processes, so one call covers it; the
/// retry after an insufficient-size answer covers a busy server.
const PROCESS_SAMPLES: usize = 128;

/// A device handle the driver gave out. NVML is never shut down, so it never
/// goes stale.
#[derive(Clone, Copy)]
struct Device(*mut c_void);

/// An entry point that writes one `T` about a device. Only [`bind`] makes one,
/// for a function of exactly that kind.
struct Query<T>(unsafe extern "C" fn(*mut c_void, *mut T) -> c_int);

impl<T: Default> Query<T> {
    fn read(&self, device: Device, denied: &mut bool) -> Option<T> {
        field(denied, |out| {
            // SAFETY: the driver's own device handle and a writable `T`.
            unsafe { (self.0)(device.0, out) }
        })
    }
}

/// [`Query`] for one of several sensors or clocks.
struct SelectedQuery(SelectedQuantity);

impl SelectedQuery {
    fn read(&self, device: Device, which: c_uint, denied: &mut bool) -> Option<c_uint> {
        field(denied, |out| {
            // SAFETY: as for `Query`; the driver checks the id.
            unsafe { (self.0)(device.0, which, out) }
        })
    }
}

/// Every entry point this module queries.
///
/// The optional ones are `None` on a driver that does not publish them, which
/// keeps that field unavailable instead of failing the whole adapter.
struct Library {
    device_count: DeviceCount,
    handle_by_index: HandleByIndex,
    pci_info: Option<Query<NvmlPciInfo>>,
    name: Option<DeviceName>,
    driver_version: Option<DriverVersion>,
    utilization: Option<Query<NvmlUtilization>>,
    memory: Option<Query<NvmlMemory>>,
    temperature: Option<SelectedQuery>,
    fan_speed: Option<Query<c_uint>>,
    power_usage: Option<Query<c_uint>>,
    power_limit: Option<Query<c_uint>>,
    clock_info: Option<SelectedQuery>,
    pcie_link_generation: Option<Query<c_uint>>,
    pcie_link_width: Option<Query<c_uint>>,
    throttle_reasons: Option<Query<c_ulonglong>>,
    graphics_processes: Option<RunningProcesses>,
    compute_processes: Option<RunningProcesses>,
    process_utilization: Option<ProcessUtilization>,
    encoder_utilization: Option<CodecUtilization>,
    decoder_utilization: Option<CodecUtilization>,
}

impl Library {
    /// How many adapters there are, bounded.
    fn device_count(&self, denied: &mut bool) -> Option<u32> {
        field(denied, |out| {
            // SAFETY: writes one number.
            unsafe { (self.device_count)(out) }
        })
        .map(|count: c_uint| count.min(MAX_DEVICES))
    }

    /// The adapter at `index`, or the driver's reason for refusing it.
    fn device(&self, index: u32) -> Result<Device, c_int> {
        let mut handle: *mut c_void = std::ptr::null_mut();
        // SAFETY: writes one handle; the driver checks the index.
        let code = unsafe { (self.handle_by_index)(index, &mut handle) };
        if code == NVML_SUCCESS && !handle.is_null() {
            Ok(Device(handle))
        } else {
            Err(code)
        }
    }
}

/// One window's NVML answer for every adapter.
#[derive(Clone)]
pub(super) struct Sample {
    pub gpus: Vec<GpuSensors>,
    /// Whether the driver refused the queries themselves instead of answering
    /// or not supporting them; only a broker can supply those readings.
    pub denied: bool,
}

/// Whether NVML loaded and initialized.
///
/// A library that loads but cannot initialize cannot answer a single query, so
/// it reports unavailable — and, because loading is attempted exactly once,
/// that answer is permanent for the process.
pub(super) fn available() -> bool {
    library().is_some()
}

/// Every adapter NVML describes, from at most one enumeration per
/// [`CACHE_TTL`].
pub(super) fn sample() -> Sample {
    let mut guard = tm_core::sync::lock(cache());
    if let Some((cached, read_at)) = guard.as_ref()
        && read_at.elapsed() < CACHE_TTL
    {
        return cached.clone();
    }
    let fresh = enumerate();
    *guard = Some((fresh.clone(), Instant::now()));
    fresh
}

fn cache() -> &'static std::sync::Mutex<Option<(Sample, Instant)>> {
    static CACHE: OnceLock<std::sync::Mutex<Option<(Sample, Instant)>>> = OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(None))
}

/// The handle itself is dropped once the symbols are bound and the library
/// is never `dlclose`d: NVML keeps driver state that must not be torn down
/// underneath live device handles, and the mapping costs nothing for a
/// process that samples GPUs.
static LIBRARY: OnceLock<Option<Library>> = OnceLock::new();

/// Load NVML if nobody did yet, and wait for it.
fn library() -> Option<&'static Library> {
    LIBRARY.get_or_init(load).as_ref()
}

/// Whether every other function here answers without waiting for the driver.
///
/// `nvmlInit` can take a second when it has to wake a GPU, so the first call
/// that finds NVML unloaded loads it on a thread and returns `false`. A caller
/// that can do without the readings for a tick asks this first.
pub(super) fn loaded_or_start() -> bool {
    if LIBRARY.get().is_some() {
        return true;
    }
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new()
            .name("tm-nvml-load".into())
            .spawn(|| {
                library();
            });
        if let Err(error) = spawned {
            tracing::warn!(%error, "no thread for loading NVML; loading it in place");
            library();
        }
    });
    LIBRARY.get().is_some()
}

/// Bind NVML once. `None` is permanent for this process.
fn load() -> Option<Library> {
    let handle = open_library()?;
    // Resolve the whole ABI before initializing: a missing entry point can then
    // never leave the driver initialized behind a library this module cannot
    // use.
    // SAFETY: `handle` is a live `dlopen` handle for libnvidia-ml, whose C ABI
    // the symbol names below follow.
    let (init, library): (Init, Library) = unsafe { bind(handle) }?;
    // SAFETY: `nvmlInit_v2` takes no arguments, and `init` is the non-null entry
    // point `dlsym` returned for the library that stays loaded.
    let code = unsafe { init() };
    if code != NVML_SUCCESS {
        INIT_CODE.set(code).ok();
        tracing::debug!(code, "nvmlInit_v2 failed; NVIDIA telemetry is unavailable");
        return None;
    }
    Some(library)
}

/// `libnvidia-ml.so.1`, then the development-package symlink some
/// distributions ship instead.
const LIBRARY_NAMES: [&str; 2] = ["libnvidia-ml.so.1", "libnvidia-ml.so"];

/// A live handle for the NVML image, or `None` when the host has none.
fn open_library() -> Option<*mut c_void> {
    for name in LIBRARY_NAMES {
        let Ok(symbol) = CString::new(name) else {
            continue;
        };
        // SAFETY: `symbol` is a NUL-terminated C string naming a shared object.
        // RTLD_NOW resolves its dependencies here, so a broken library fails now
        // instead of inside the first query, and the handle is kept for the
        // process's lifetime, so every pointer `dlsym` returns stays valid.
        let handle = unsafe { libc::dlopen(symbol.as_ptr(), RTLD_NOW | libc::RTLD_LOCAL) };
        if !handle.is_null() {
            return Some(handle);
        }
        tracing::debug!(library = name, "NVML library could not be opened");
    }
    // Once per process, and at warn: without this library NVIDIA telemetry can
    // never appear here, and a self-contained musl artifact (`crt-static`) has
    // no dynamic loader at all, so `dlopen` cannot succeed there however the
    // driver is installed. The loader's own reason distinguishes "no such file"
    // from "wrong ELF class", which look like an absent GPU everywhere else.
    tracing::warn!(
        reason = %loader_error(),
        static_libc = cfg!(target_feature = "crt-static"),
        "the NVIDIA management library could not be loaded; NVIDIA telemetry stays unavailable"
    );
    None
}

/// The dynamic loader's pending error text, consumed by reading it.
fn loader_error() -> String {
    // SAFETY: `dlerror` returns either null or a NUL-terminated message owned by
    // the loader and invalidated by its next call; it is copied here before
    // anything else runs.
    let raw = unsafe { libc::dlerror() };
    if raw.is_null() {
        return String::new();
    }
    // SAFETY: non-null and NUL-terminated per the `dlerror` contract.
    unsafe { std::ffi::CStr::from_ptr(raw) }
        .to_string_lossy()
        .into_owned()
}

/// Resolve every entry point of a loaded NVML image.
///
/// # Safety
///
/// `handle` must be a live `dlopen` handle for a library with the NVML C ABI,
/// and each name below must correspond to the prototype it is bound to.
unsafe fn bind(handle: *mut c_void) -> Option<(Init, Library)> {
    // SAFETY: the caller guarantees a live NVML image and the documented
    // prototypes; every bound type is an `unsafe extern "C" fn` of the NVML
    // header's signature for that name.
    unsafe {
        let init: Init = resolve(handle, "nvmlInit_v2")?;
        // The init/shutdown pair is part of the ABI probe, but `nvmlShutdown` is
        // deliberately never called: NVML stays initialized for the process's
        // whole life.
        let _shutdown: Init = resolve(handle, "nvmlShutdown")?;
        let library = Library {
            device_count: resolve(handle, "nvmlDeviceGetCount_v2")?,
            handle_by_index: resolve(handle, "nvmlDeviceGetHandleByIndex_v2")?,
            // v3 is the modern PCI-info layout; older drivers publish only the
            // legacy name, and both fill the same struct.
            pci_info: resolve(handle, "nvmlDeviceGetPciInfo_v3")
                .or_else(|| resolve(handle, "nvmlDeviceGetPciInfo"))
                .map(Query),
            name: resolve(handle, "nvmlDeviceGetName"),
            driver_version: resolve(handle, "nvmlSystemGetDriverVersion"),
            utilization: resolve(handle, "nvmlDeviceGetUtilizationRates").map(Query),
            memory: resolve(handle, "nvmlDeviceGetMemoryInfo").map(Query),
            temperature: resolve(handle, "nvmlDeviceGetTemperature").map(SelectedQuery),
            fan_speed: resolve(handle, "nvmlDeviceGetFanSpeed").map(Query),
            power_usage: resolve(handle, "nvmlDeviceGetPowerUsage").map(Query),
            power_limit: resolve(handle, "nvmlDeviceGetEnforcedPowerLimit").map(Query),
            clock_info: resolve(handle, "nvmlDeviceGetClockInfo").map(SelectedQuery),
            pcie_link_generation: resolve(handle, "nvmlDeviceGetCurrPcieLinkGeneration").map(Query),
            pcie_link_width: resolve(handle, "nvmlDeviceGetCurrPcieLinkWidth").map(Query),
            throttle_reasons: resolve(handle, "nvmlDeviceGetCurrentClocksThrottleReasons")
                .map(Query),
            graphics_processes: resolve(handle, "nvmlDeviceGetGraphicsRunningProcesses_v3"),
            compute_processes: resolve(handle, "nvmlDeviceGetComputeRunningProcesses_v3"),
            process_utilization: resolve(handle, "nvmlDeviceGetProcessUtilization"),
            encoder_utilization: resolve(handle, "nvmlDeviceGetEncoderUtilization"),
            decoder_utilization: resolve(handle, "nvmlDeviceGetDecoderUtilization"),
        };
        Some((init, library))
    }
}

/// Resolve one `nvml…` entry point into the prototype its caller declared.
///
/// # Safety
///
/// `handle` must be a live `dlopen` handle, and `T` must be the
/// `unsafe extern "C" fn` type of that symbol's C signature: `dlsym` returns an
/// untyped address, so nothing checks the binding.
unsafe fn resolve<T: Copy>(handle: *mut c_void, name: &str) -> Option<T> {
    let symbol = CString::new(name).ok()?;
    // SAFETY: the caller guarantees `handle` is live, and `symbol` is a
    // NUL-terminated C string that outlives the call.
    let address = unsafe { libc::dlsym(handle, symbol.as_ptr()) };
    if address.is_null() {
        return None;
    }
    // SAFETY: the address is non-null and, per the caller's contract, points at
    // the function whose prototype `T` is; every `T` here is a function
    // pointer, i.e. exactly the pointer width `dlsym` returns.
    Some(unsafe { std::mem::transmute_copy(&address) })
}

/// Enumerate every adapter, once per call.
fn enumerate() -> Sample {
    let Some(library) = library() else {
        return Sample {
            gpus: Vec::new(),
            denied: load_denied(),
        };
    };
    let mut denied = false;
    let count = library.device_count(&mut denied).unwrap_or(0);
    let driver_version = library.driver_version.and_then(|get| {
        read_text::<DRIVER_VERSION_BUFFER>(&mut denied, |buffer, length| {
            // SAFETY: writes at most `length` bytes to `buffer`.
            unsafe { get(buffer, length) }
        })
    });
    let mut gpus = Vec::with_capacity(count as usize);
    for index in 0..count {
        if let Some(gpu) = read_device(library, index, driver_version.as_deref(), &mut denied) {
            gpus.push(gpu);
        }
    }
    Sample { gpus, denied }
}

/// Every queryable field of one adapter.
fn read_device(
    library: &Library,
    index: u32,
    driver_version: Option<&str>,
    denied: &mut bool,
) -> Option<GpuSensors> {
    let device = match library.device(index) {
        Ok(device) => device,
        // A device that fell off the bus, or a vGPU this token may not address,
        // is simply not in this snapshot.
        Err(code) => {
            note(denied, code);
            return None;
        }
    };
    let mut gpu = GpuSensors {
        index,
        driver_version: driver_version.map(str::to_string),
        ..GpuSensors::default()
    };
    let mut number = |query: &Option<Query<c_uint>>| query.as_ref()?.read(device, denied);
    gpu.fan_pct = number(&library.fan_speed).and_then(nvml_percent);
    gpu.power_w = number(&library.power_usage).and_then(nvml_milliwatts_to_watts);
    gpu.power_limit_w = number(&library.power_limit).and_then(nvml_milliwatts_to_watts);
    gpu.pcie_link_generation =
        number(&library.pcie_link_generation).and_then(|generation| nvml_bounded(generation, 16));
    gpu.pcie_link_width =
        number(&library.pcie_link_width).and_then(|width| nvml_bounded(width, 32));

    if let Some(query) = &library.pci_info {
        gpu.pci_slot = query.read(device, denied).and_then(|info| info.slot());
    }
    if let Some(get) = library.name {
        gpu.name = read_text::<NAME_BUFFER>(denied, |buffer, length| {
            // SAFETY: the driver's own handle, and it writes at most `length`
            // bytes to `buffer`.
            unsafe { get(device.0, buffer, length) }
        });
    }
    if let Some(query) = &library.utilization
        && let Some(usage) = query.read(device, denied)
    {
        gpu.utilization_pct = nvml_percent(usage.gpu);
        gpu.memory_utilization_pct = nvml_percent(usage.memory);
    }
    // A zero total means the driver has no memory sample, and `used` is only
    // meaningful against a real total.
    if let Some(query) = &library.memory
        && let Some(memory) = query.read(device, denied)
        && memory.total > 0
        && memory.used <= memory.total
    {
        gpu.memory_total_bytes = Some(memory.total);
        gpu.memory_used_bytes = Some(memory.used);
    }
    if let Some(query) = &library.temperature {
        let mut read = |sensor| query.read(device, sensor, denied);
        gpu.temperature_c = read(NVML_TEMPERATURE_GPU).and_then(nvml_temperature_c);
        gpu.memory_temperature_c = read(NVML_TEMPERATURE_MEMORY).and_then(nvml_temperature_c);
    }
    if let Some(query) = &library.clock_info {
        let mut read = |clock| query.read(device, clock, denied);
        gpu.graphics_clock_mhz = read(NVML_CLOCK_GRAPHICS).and_then(nvml_clock_mhz);
        gpu.memory_clock_mhz = read(NVML_CLOCK_MEM).and_then(nvml_clock_mhz);
    }
    if let Some(query) = &library.throttle_reasons {
        // `c_ulonglong` is exactly the `u64` the model carries, so the raw mask
        // needs no conversion.
        gpu.throttle_reasons = query.read(device, denied);
    }
    Some(gpu)
}

/// One driver query, or `None` when the driver did not answer it.
///
/// `NVML_ERROR_NOT_SUPPORTED` is an ordinary answer for an adapter without that
/// sensor; only `NVML_ERROR_NO_PERMISSION` means a broker could do better.
fn field<T: Default>(denied: &mut bool, call: impl FnOnce(&mut T) -> c_int) -> Option<T> {
    let mut value = T::default();
    let code = call(&mut value);
    if code == NVML_SUCCESS {
        return Some(value);
    }
    note(denied, code);
    None
}

/// Remember a permission refusal, so the brokered fallback can be asked for.
fn note(denied: &mut bool, code: c_int) {
    match code {
        // An answered query, and an adapter without that sensor, are both
        // ordinary: nothing to remember.
        NVML_SUCCESS | NVML_ERROR_NOT_SUPPORTED => {}
        NVML_ERROR_NO_PERMISSION => *denied = true,
        // Anything else is unusual enough to name: a GPU that fell off the bus,
        // a driver that lost the device.
        other => tracing::trace!(code = other, "NVML query failed"),
    }
}

/// Read one NUL-terminated driver string into a fixed-size buffer.
fn read_text<const N: usize>(
    denied: &mut bool,
    call: impl FnOnce(*mut c_char, c_uint) -> c_int,
) -> Option<String> {
    let mut buffer = [0u8; N];
    let code = call(buffer.as_mut_ptr().cast::<c_char>(), N as c_uint);
    if code != NVML_SUCCESS {
        note(denied, code);
        return None;
    }
    nvml_text(&buffer)
}

/// Whether loading failed because this token may not talk to the driver.
///
/// A permanent failure keeps its reason: `NO_PERMISSION` from `nvmlInit_v2`, or
/// a control device that exists but cannot be opened, is exactly what a root
/// broker can supply. A host without the NVIDIA kernel interface has nothing to
/// ask for, so it is not "denied" and no request is ever made.
fn load_denied() -> bool {
    static DENIED: OnceLock<bool> = OnceLock::new();
    *DENIED.get_or_init(|| {
        if INIT_CODE.get().copied() == Some(NVML_ERROR_NO_PERMISSION) {
            return true;
        }
        control_device_denied()
    })
}

/// Whether the control device exists but this token may not open it.
///
/// Opening `/dev/nvidiactl` without an ioctl does not change driver state; it is
/// a permission probe only. EACCES from the mode and EPERM from a device cgroup
/// both surface as `PermissionDenied`.
fn control_device_denied() -> bool {
    std::fs::File::open(CONTROL_DEVICE)
        .is_err_and(|error| error.kind() == std::io::ErrorKind::PermissionDenied)
}

/// One process's use of one NVIDIA adapter in the last window.
///
/// NVML measures three engines per process — SM (3D/compute), encoder and
/// decoder. It publishes no copy, video-processing or JPEG counter, so those
/// engines are absent from the adapter's list rather than present at 0: the GPU
/// page shows "not measured" where the driver has no counter.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ProcessUsage {
    /// Normalized PCI slot of the adapter (the DRM join key).
    pub pci_slot: String,
    pub pid: u32,
    /// SM (3D/compute), encoder and decoder utilization in percent, from a
    /// sample this driver published for this pid. `None` where it published
    /// none: a process known only from the running-process lists has its memory
    /// without any engine reading, which is not the same as a measured 0 %.
    pub sm_pct: Option<f32>,
    pub enc_pct: Option<f32>,
    pub dec_pct: Option<f32>,
    /// Framebuffer (VRAM) bytes the driver attributes to the process.
    pub vram_bytes: Option<u64>,
}

/// Adapter-wide codec engine load, for the GPU page's engine graphs.
///
/// The encoder and decoder counters are the adapter's own, asked once per
/// adapter; the adapter's 3D load comes from the utilization query.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct AdapterEngines {
    pub pci_slot: String,
    pub enc_pct: Option<f32>,
    pub dec_pct: Option<f32>,
}

/// Every process using an NVIDIA adapter, with its engine and VRAM use.
///
/// The window is NVML's own: one adapter's samples are the ones the driver
/// published after the newest timestamp its previous successful read observed,
/// on the driver's CPU clock in microseconds since the Unix epoch. The window
/// therefore follows the sampler's tick, and no epoch is counted twice.
///
/// `None` when NVML is not available, when the loaded library has no per-process
/// entry point, or when an adapter refused the per-process utilization query.
/// In all three the engine use of no process was measured this tick, and a row
/// carrying no sample would render as an idle process instead of an unmeasured
/// one. `Some(empty)` is a measured answer: no process uses the GPU.
pub(super) fn process_usage() -> Option<(Vec<ProcessUsage>, Vec<AdapterEngines>)> {
    let library = library()?;
    if library
        .graphics_processes
        .or(library.compute_processes)
        .is_none()
    {
        return unpublished("nvmlDeviceGetGraphicsRunningProcesses_v3");
    }
    // Per-process engine load is the whole point of this path: without the
    // query every GPU process would read as idle instead of unmeasured.
    let Some(utilization) = library.process_utilization else {
        return unpublished("nvmlDeviceGetProcessUtilization");
    };
    let mut denied = false;
    let count = library.device_count(&mut denied)?;
    let mut usage = Vec::new();
    let mut engines = Vec::new();
    for index in 0..count {
        let Ok(device) = library.device(index) else {
            continue;
        };
        let Some(slot) = library
            .pci_info
            .as_ref()
            .and_then(|query| query.read(device, &mut denied)?.slot())
        else {
            continue;
        };
        let slot = crate::linux_sensors::normalize_pci_slot(&slot);
        let mut by_pid: BTreeMap<u32, ProcessUsage> = BTreeMap::new();
        for query in [library.graphics_processes, library.compute_processes]
            .into_iter()
            .flatten()
        {
            for info in running_processes(query, device) {
                let entry = usage_entry(&mut by_pid, &slot, info.pid);
                if info.used_gpu_memory != NVML_VALUE_NOT_AVAILABLE {
                    // A process in both lists reports the same allocation
                    // twice; it is one allocation.
                    entry.vram_bytes =
                        Some(entry.vram_bytes.unwrap_or(0).max(info.used_gpu_memory));
                }
            }
        }
        // A refused window is not an idle adapter, so the answer for the whole
        // host becomes "not measured" rather than a zero per process.
        let samples = process_utilization(utilization, device, index)?;
        for (pid, pcts) in fold_samples(&samples) {
            let entry = usage_entry(&mut by_pid, &slot, pid);
            entry.sm_pct = pcts.sm;
            entry.enc_pct = pcts.enc;
            entry.dec_pct = pcts.dec;
        }
        usage.extend(by_pid.into_values());
        let codec = |get: Option<CodecUtilization>| {
            let get = get?;
            let mut value: c_uint = 0;
            let mut period: c_uint = 0;
            // SAFETY: two writable `unsigned int`s for a live handle.
            let code = unsafe { get(device.0, &mut value, &mut period) };
            (code == NVML_SUCCESS)
                .then(|| nvml_percent(value))
                .flatten()
        };
        engines.push(AdapterEngines {
            pci_slot: slot,
            enc_pct: codec(library.encoder_utilization),
            dec_pct: codec(library.decoder_utilization),
        });
    }
    Some((usage, engines))
}

/// Whether an absent per-process entry point was already named. The library
/// loads once, so the absence cannot resolve itself, while the sampler asks
/// every tick.
static UNPUBLISHED_QUERY: OnceLock<()> = OnceLock::new();

/// Report the per-process entry point this library does not publish, once, and
/// answer that the per-process channel stays unavailable.
fn unpublished(symbol: &'static str) -> Option<(Vec<ProcessUsage>, Vec<AdapterEngines>)> {
    if UNPUBLISHED_QUERY.set(()).is_ok() {
        tracing::warn!(
            symbol,
            "NVML has no per-process entry point; NVIDIA per-process engine use stays unavailable"
        );
    }
    None
}

/// The row for `pid` on this adapter, created unavailable on first sight.
///
/// A process can appear in the running-process lists, in the window's samples,
/// or in both; the shared row is where the memory a list reports and the engines
/// a sample reports meet. Every field starts unavailable, so nothing here is a
/// measurement until a source fills it.
fn usage_entry<'a>(
    by_pid: &'a mut BTreeMap<u32, ProcessUsage>,
    pci_slot: &str,
    pid: u32,
) -> &'a mut ProcessUsage {
    by_pid.entry(pid).or_insert_with(|| ProcessUsage {
        pci_slot: pci_slot.to_string(),
        pid,
        sm_pct: None,
        enc_pct: None,
        dec_pct: None,
        vram_bytes: None,
    })
}

/// One `…RunningProcesses_v3` query: size probe, then the list.
fn running_processes(query: RunningProcesses, device: Device) -> Vec<NvmlProcessInfo> {
    let mut count: c_uint = 0;
    // SAFETY: a null buffer with count 0 is the documented size probe.
    let code = unsafe { query(device.0, &mut count, std::ptr::null_mut()) };
    if code == NVML_SUCCESS || code != NVML_ERROR_INSUFFICIENT_SIZE {
        return Vec::new();
    }
    // Head room for processes that start between the probe and the read.
    let mut capacity = count.saturating_add(8).min(MAX_PROCESSES);
    let mut buffer = vec![NvmlProcessInfo::default(); capacity as usize];
    // SAFETY: `buffer` holds `capacity` elements of the driver's 24-byte
    // layout, and `capacity` tells the driver how many it may write.
    let code = unsafe { query(device.0, &mut capacity, buffer.as_mut_ptr()) };
    if code != NVML_SUCCESS {
        return Vec::new();
    }
    buffer.truncate((capacity as usize).min(buffer.len()));
    buffer
}

/// How one `nvmlDeviceGetProcessUtilization` answer reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Window {
    /// The driver wrote `count` samples into the caller's buffer.
    Samples(c_uint),
    /// No process ran on the adapter during the window: a measured idle window,
    /// with no timestamp to move the mark to.
    Idle,
    /// The caller's buffer held fewer samples than the driver has; `count` is
    /// the room it asks for.
    TooSmall(c_uint),
    /// The driver refused the query with `code`. Nothing in the answer is a
    /// measurement.
    Refused(c_int),
}

/// Classify one answer.
///
/// The distinction that matters is an answer from a refusal: an answered window
/// without samples, and `NVML_ERROR_NOT_FOUND` ("nothing ran on this adapter"),
/// are both measured idle adapters, while a refusal leaves the per-process
/// channel unmeasured and any row derived from it would read as an idle
/// process.
fn sample_window(code: c_int, count: c_uint) -> Window {
    match code {
        NVML_SUCCESS if count == 0 => Window::Idle,
        NVML_SUCCESS => Window::Samples(count),
        NVML_ERROR_NOT_FOUND => Window::Idle,
        NVML_ERROR_INSUFFICIENT_SIZE => Window::TooSmall(count),
        refused => Window::Refused(refused),
    }
}

/// The newest sample timestamp in one answer.
///
/// The driver returns the samples newer than `lastSeenTimeStamp`, so the newest
/// timestamp in the answer is where the next window starts; asking from an older
/// one reads an epoch twice, and from a newer one skips samples.
fn newest_timestamp(samples: &[NvmlProcessUtilizationSample]) -> Option<u64> {
    samples.iter().map(|sample| sample.time_stamp).max()
}

/// The mark after one window: it only moves forward, and only to a timestamp a
/// successful read observed.
///
/// A driver that re-answers an older window, or a clock corrected backwards,
/// must not rewind the mark: the epochs behind it would then be read again as
/// new load.
fn next_last_seen(previous: u64, observed: u64) -> u64 {
    previous.max(observed)
}

/// One process's busiest reading per engine across a window.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct EnginePcts {
    sm: Option<f32>,
    enc: Option<f32>,
    dec: Option<f32>,
}

/// Fold a window's samples per pid, keeping each engine's busiest value.
///
/// NVML returns one sample per epoch a process had activity in, so a process
/// that ran twice in the window appears twice and its reading is its busiest
/// epoch, not its last and not a sum. Each engine keeps its own maximum: a
/// decoder-heavy client is not busy in 3D because it decodes. A pid with no
/// sample in the window has no entry here at all, which is what keeps its
/// engines unavailable downstream instead of reading 0 %.
fn fold_samples(samples: &[NvmlProcessUtilizationSample]) -> BTreeMap<u32, EnginePcts> {
    let mut folded: BTreeMap<u32, EnginePcts> = BTreeMap::new();
    for sample in samples {
        let entry = folded.entry(sample.pid).or_default();
        entry.sm = busiest(entry.sm, sample.sm_util);
        entry.enc = busiest(entry.enc, sample.enc_util);
        entry.dec = busiest(entry.dec, sample.dec_util);
    }
    folded
}

/// The busier of two readings of one engine.
///
/// A value no percent can carry (above 100) is a driver quirk rather than a
/// busier reading, so it never displaces a real sample.
fn busiest(current: Option<f32>, raw: c_uint) -> Option<f32> {
    let Some(value) = nvml_percent(raw) else {
        return current;
    };
    Some(current.map_or(value, |seen| seen.max(value)))
}

/// One adapter's per-process window mark.
#[derive(Debug, Default, Clone, Copy)]
struct WindowMark {
    /// The newest timestamp a successful read actually observed, in
    /// microseconds since the Unix epoch on the driver's CPU clock — the unit
    /// `nvmlDeviceGetProcessUtilization` compares `lastSeenTimeStamp` against.
    /// `0` asks for every sample the driver still holds, which is what the first
    /// read of a process does.
    last_seen: u64,
    /// The refusal last named in the log for this adapter, so a driver that
    /// refuses every tick is reported once per change instead of at the
    /// sampler's rate.
    refused: Option<c_int>,
}

/// The per-adapter marks, keyed by device index: NVML enumerates adapters in a
/// stable order for this process's lifetime, which is as long as the library
/// lives.
fn windows() -> &'static std::sync::Mutex<HashMap<u32, WindowMark>> {
    static WINDOWS: OnceLock<std::sync::Mutex<HashMap<u32, WindowMark>>> = OnceLock::new();
    WINDOWS.get_or_init(Default::default)
}

/// Name a refused window once per adapter and code, and remember it.
///
/// The query is asked at the sampler's rate and a refusing driver answers the
/// same way every tick, so one line per adapter change is the diagnostic and a
/// line per tick would bury it; repeats still reach `trace!`, where a per-call
/// code belongs.
fn note_refusal(index: u32, last_named: Option<c_int>, code: c_int) {
    if last_named != Some(code) {
        tracing::debug!(
            adapter = index,
            code,
            "nvmlDeviceGetProcessUtilization is refused; NVIDIA per-process use stays unavailable"
        );
    } else {
        tracing::trace!(
            adapter = index,
            code,
            "nvmlDeviceGetProcessUtilization is refused"
        );
    }
    let mut marks = tm_core::sync::lock(windows());
    marks.entry(index).or_default().refused = Some(code);
}

/// The samples the driver published for one adapter since this adapter's
/// previous read.
///
/// `Some(empty)` is a measured idle window: `NVML_ERROR_NOT_FOUND` says no
/// process ran on the adapter since the mark, and an answered buffer with no
/// samples says the same. `None` is a window that is not a measurement at all
/// (the driver refused the query, or asked for more room than this module
/// allows), because reporting it as an empty sample set would make every process
/// on the adapter read as idle.
///
/// The mark advances only to a timestamp a successful read observed, never
/// backwards, and never on an empty or refused answer: the next window then
/// starts exactly where this one ended.
fn process_utilization(
    query: ProcessUtilization,
    device: Device,
    index: u32,
) -> Option<Vec<NvmlProcessUtilizationSample>> {
    let mark = tm_core::sync::lock(windows()).get(&index).copied();
    let since = mark.map_or(0, |mark| mark.last_seen);
    let refused = mark.and_then(|mark| mark.refused);
    let mut buffer = vec![NvmlProcessUtilizationSample::default(); PROCESS_SAMPLES];
    let mut count = PROCESS_SAMPLES as c_uint;
    // SAFETY: `buffer` is writable for the `count` samples the driver is told it
    // may write, each the 32-byte layout NVML defines.
    let code = unsafe { query(device.0, buffer.as_mut_ptr(), &mut count, since) };
    let mut window = sample_window(code, count);
    if let Window::TooSmall(wanted) = window {
        // The documented pattern for this query: give the driver the room it
        // asks for and ask the same window once more. The count is capped, so a
        // broken or hostile library cannot make one tick allocate without bound.
        let capacity = (wanted as usize).min(MAX_PROCESSES as usize);
        if capacity > buffer.len() {
            buffer = vec![NvmlProcessUtilizationSample::default(); capacity];
            count = capacity as c_uint;
            // SAFETY: as above, with the larger buffer; it is the same window,
            // so `since` is unchanged.
            let code = unsafe { query(device.0, buffer.as_mut_ptr(), &mut count, since) };
            window = sample_window(code, count);
        }
    }
    let samples = match window {
        Window::Samples(written) => {
            buffer.truncate((written as usize).min(buffer.len()));
            buffer
        }
        Window::Idle => Vec::new(),
        Window::TooSmall(wanted) => {
            tracing::trace!(
                adapter = index,
                wanted,
                "nvmlDeviceGetProcessUtilization did not fit its sample buffer"
            );
            note_refusal(index, refused, NVML_ERROR_INSUFFICIENT_SIZE);
            return None;
        }
        Window::Refused(code) => {
            note_refusal(index, refused, code);
            return None;
        }
    };
    let mut marks = tm_core::sync::lock(windows());
    let mark = marks.entry(index).or_default();
    if let Some(observed) = newest_timestamp(&samples) {
        mark.last_seen = next_last_seen(mark.last_seen, observed);
    }
    // An adapter that answers again is a fresh state: a later refusal is worth
    // naming once more.
    mark.refused = None;
    Some(samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One driver sample. `mem_util` is the framebuffer share, which this module
    /// does not publish per process, so tests leave it at zero.
    fn reading(
        pid: u32,
        time_stamp: u64,
        sm: u32,
        enc: u32,
        dec: u32,
    ) -> NvmlProcessUtilizationSample {
        NvmlProcessUtilizationSample {
            pid,
            time_stamp,
            sm_util: sm,
            mem_util: 0,
            enc_util: enc,
            dec_util: dec,
        }
    }

    /// The three engine readings of one pid, for comparing a fold's result.
    fn pcts(sm: Option<f32>, enc: Option<f32>, dec: Option<f32>) -> EnginePcts {
        EnginePcts { sm, enc, dec }
    }

    /// Loading runs on its own thread, and ends with an answer also on a host
    /// without NVML; otherwise the sampler would skip NVML forever.
    #[test]
    fn loading_in_the_background_settles() {
        let deadline = Instant::now() + std::time::Duration::from_secs(30);
        while !loaded_or_start() {
            assert!(Instant::now() < deadline, "NVML never finished loading");
            std::thread::yield_now();
        }
        assert_eq!(available(), LIBRARY.get().is_some_and(Option::is_some));
    }

    /// The next window starts after the newest sample of this one: asking from
    /// an older mark reads an epoch twice, and from a newer one skips samples.
    #[test]
    fn a_window_starts_after_the_newest_sample_it_saw() {
        let samples = [
            reading(7, 1_700_000_000_000_100, 10, 0, 0),
            reading(9, 1_700_000_000_000_400, 0, 20, 0),
            reading(7, 1_700_000_000_000_250, 40, 0, 0),
        ];
        assert_eq!(newest_timestamp(&samples), Some(1_700_000_000_000_400));
        // An answer without samples observed no timestamp at all, so there is
        // nothing to move the mark to.
        assert_eq!(newest_timestamp(&[]), None);
    }

    /// A process that ran in two epochs of one window reports its busiest epoch
    /// per engine; folding the engines into one number would make a decoder look
    /// busy in 3D, and a pid without a sample has no reading at all.
    #[test]
    fn one_process_keeps_its_busiest_reading_per_engine() {
        let folded = fold_samples(&[
            reading(7, 1, 10, 0, 60),
            reading(7, 2, 45, 25, 5),
            reading(9, 2, 0, 0, 0),
        ]);
        assert_eq!(
            folded.get(&7),
            Some(&pcts(Some(45.0), Some(25.0), Some(60.0)))
        );
        // A measured zero is a sample, not a missing one.
        assert_eq!(folded.get(&9), Some(&pcts(Some(0.0), Some(0.0), Some(0.0))));
        assert_eq!(folded.get(&11), None);
        assert_eq!(folded.len(), 2);
    }

    /// A value no percent can carry is a driver quirk, not a busier reading: it
    /// never displaces a sample the driver already published.
    #[test]
    fn an_impossible_reading_never_displaces_a_sample() {
        assert_eq!(busiest(None, 101), None);
        assert_eq!(busiest(Some(30.0), 101), Some(30.0));
        assert_eq!(busiest(Some(30.0), 55), Some(55.0));
        assert_eq!(busiest(Some(30.0), 0), Some(30.0));
        assert_eq!(busiest(None, 0), Some(0.0));
    }

    /// An answered window without samples is a measured idle window: nothing ran
    /// in it, so no process gains a reading and the mark has nowhere to go.
    #[test]
    fn an_answered_window_without_samples_is_a_measured_idle_window() {
        assert_eq!(sample_window(NVML_SUCCESS, 0), Window::Idle);
        assert!(fold_samples(&[]).is_empty());
        assert_eq!(newest_timestamp(&[]), None);
    }

    /// `NVML_ERROR_NOT_FOUND` says no process ran on the adapter, which is an
    /// idle window; a refusal leaves the channel unmeasured, and the two must
    /// not collapse into the same empty answer.
    #[test]
    fn a_not_found_window_is_idle_and_a_refusal_is_not() {
        assert_eq!(sample_window(NVML_ERROR_NOT_FOUND, 0), Window::Idle);
        assert_eq!(
            sample_window(NVML_ERROR_NO_PERMISSION, 0),
            Window::Refused(NVML_ERROR_NO_PERMISSION)
        );
        assert_eq!(
            sample_window(NVML_ERROR_NOT_SUPPORTED, 3),
            Window::Refused(NVML_ERROR_NOT_SUPPORTED)
        );
        assert_eq!(sample_window(NVML_SUCCESS, 4), Window::Samples(4));
    }

    /// The documented short-buffer answer is what triggers the retry, and it
    /// carries the room the driver asks for.
    #[test]
    fn a_short_buffer_asks_for_the_room_the_driver_needs() {
        assert_eq!(
            sample_window(NVML_ERROR_INSUFFICIENT_SIZE, 300),
            Window::TooSmall(300)
        );
        assert_eq!(
            sample_window(NVML_ERROR_INSUFFICIENT_SIZE, 0),
            Window::TooSmall(0)
        );
    }

    /// The mark only moves to a timestamp a successful read observed, and only
    /// forward: a driver that re-answers an older window must not make its
    /// epochs new load again.
    #[test]
    fn the_window_mark_only_moves_forward() {
        assert_eq!(
            WindowMark::default().last_seen,
            0,
            "the first read asks for every sample the driver holds"
        );
        assert_eq!(
            next_last_seen(0, 1_700_000_000_000_000),
            1_700_000_000_000_000
        );
        assert_eq!(
            next_last_seen(1_700_000_000_000_400, 1_700_000_000_000_100),
            1_700_000_000_000_400
        );
        assert_eq!(
            next_last_seen(1_700_000_000_000_400, 1_700_000_000_000_400),
            1_700_000_000_000_400
        );
    }

    /// A process known only from the running-process lists has memory but no
    /// engine reading: NVML published no sample for it, which must stay
    /// unavailable instead of becoming 0 %.
    #[test]
    fn a_process_without_a_sample_keeps_every_engine_unavailable() {
        let mut rows = BTreeMap::new();
        let row = usage_entry(&mut rows, "0000:01:00.0", 4242);
        assert_eq!(row.pid, 4242);
        assert_eq!(row.pci_slot, "0000:01:00.0");
        assert_eq!((row.sm_pct, row.enc_pct, row.dec_pct), (None, None, None));
        assert_eq!(row.vram_bytes, None);
    }
}
