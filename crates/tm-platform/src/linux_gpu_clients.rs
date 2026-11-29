//! Per-process GPU usage for the Linux backend: DRM client `fdinfo` parsing,
//! engine-time deltas, and the engine naming shared with NVML readings.
//!
//! Every open DRM file descriptor of a modern open driver (amdgpu, i915, xe,
//! nouveau, panfrost, msm, v3d, …) publishes its client's lifetime engine time
//! and memory in `/proc/<pid>/fdinfo/<fd>` — the documented `drm-usage-stats`
//! format that `nvtop`, `intel_gpu_top` and `gputop` read. Differencing the
//! engine time over a window gives each process' busy share per engine, which
//! is exactly the per-engine model Windows' GPU counters use.
//!
//! The proprietary NVIDIA driver publishes none of this; its processes come
//! from NVML instead and are normalized to the same engine names here.
//!
//! # Engine classes are not engine instances
//!
//! fdinfo reports one busy time per engine CLASS. When a driver exports a class
//! as several identical instances, that time is the SUM over them and
//! `drm-engine-capacity-<class>` says how many instances there are. Windows'
//! GPU counters report every instance on its own, and this app charts the
//! busiest one.
//!
//! So the two platforms agree on single-instance classes and deliberately
//! differ on multi-instance ones: Linux reports
//! `delta_busy / (interval * capacity)`, the class average, because the kernel
//! never says which instance the time came from or how many of them were busy.
//! Measuring the class against the wall clock alone would chart up to
//! `capacity * 100 %`, and clamping that to 100 % would claim every instance was
//! saturated whenever one was. This is a known, intentional difference rather
//! than parity: the average is what the summed counter supports, and inventing
//! a per-instance split would put a number on the chart that the kernel never
//! measured.
//!
//! Platform-neutral on purpose (text parsing and bookkeeping only) so its
//! tests run on every host.

use std::collections::{BTreeMap, HashMap};

/// One engine's lifetime counter as one fdinfo read reported it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineCounter {
    /// `drm-engine-<name>: <N> ns` — busy nanoseconds, possibly summed over
    /// `drm-engine-capacity-<name>` parallel instances.
    Nanoseconds { busy_ns: u64, capacity: u32 },
    /// `drm-cycles-<name>` / `drm-total-cycles-<name>` (xe): busy GPU cycles
    /// against total GPU cycles elapsed on that engine class.
    Cycles { busy: u64, total: u64 },
}

/// One DRM client (one open file description) as fdinfo describes it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DrmClient {
    pub driver: String,
    /// PCI slot (`0000:03:00.0`), the join key to the adapter.
    pub pdev: Option<String>,
    /// Unique per open file description: duplicated descriptors (and those
    /// inherited across fork) share it and must be counted once.
    pub client_id: Option<u64>,
    pub engines: BTreeMap<String, EngineCounter>,
    /// Device-local (VRAM) bytes resident for this client.
    pub vram_bytes: Option<u64>,
    /// System memory mapped for the GPU (GTT / system region) — Windows'
    /// "shared GPU memory".
    pub shared_bytes: Option<u64>,
}

impl DrmClient {
    /// Whether this client actually carries usage counters.
    ///
    /// `drm-driver:` alone only says the descriptor belongs to a DRM device.
    /// The kernel prints it — together with `drm-client-id` and `drm-pdev` —
    /// for every DRM file, while the engine and memory counters come from the
    /// DRIVER's own `show_fdinfo`. The proprietary NVIDIA driver implements
    /// none of them, so a `nvidia-drm` client is a DRM client that measures
    /// nothing: treating it as a measurement records a fabricated 0 % for
    /// every process that merely keeps a render node open.
    pub fn publishes_usage_stats(&self) -> bool {
        !self.engines.is_empty() || self.vram_bytes.is_some() || self.shared_bytes.is_some()
    }
}

/// Parse one `/proc/<pid>/fdinfo/<fd>` text. `None` unless it describes a
/// DRM client (`drm-driver:` present).
pub fn parse_fdinfo(text: &str) -> Option<DrmClient> {
    let mut client = DrmClient::default();
    let mut capacities: HashMap<String, u32> = HashMap::new();
    let mut cycles: HashMap<String, u64> = HashMap::new();
    let mut total_cycles: HashMap<String, u64> = HashMap::new();
    let mut found_driver = false;
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "drm-driver" => {
                client.driver = value.to_string();
                found_driver = true;
            }
            "drm-pdev" => client.pdev = Some(value.to_ascii_lowercase()),
            "drm-client-id" => client.client_id = value.parse().ok(),
            key => {
                if let Some(engine) = key.strip_prefix("drm-engine-capacity-") {
                    if let Ok(capacity) = value.parse::<u32>() {
                        capacities.insert(engine.to_string(), capacity.max(1));
                    }
                } else if let Some(engine) = key.strip_prefix("drm-engine-") {
                    if let Some(ns) = value.strip_suffix("ns").and_then(|n| n.trim().parse().ok()) {
                        client.engines.insert(
                            engine.to_string(),
                            EngineCounter::Nanoseconds {
                                busy_ns: ns,
                                capacity: 1,
                            },
                        );
                    }
                } else if let Some(engine) = key.strip_prefix("drm-total-cycles-") {
                    if let Ok(total) = value.parse() {
                        total_cycles.insert(engine.to_string(), total);
                    }
                } else if let Some(engine) = key.strip_prefix("drm-cycles-") {
                    if let Ok(busy) = value.parse() {
                        cycles.insert(engine.to_string(), busy);
                    }
                } else if let Some(region) = key
                    .strip_prefix("drm-resident-")
                    .or_else(|| key.strip_prefix("drm-memory-"))
                {
                    let Some(bytes) = parse_memory(value) else {
                        continue;
                    };
                    match memory_class(region) {
                        MemoryClass::Local => add(&mut client.vram_bytes, bytes),
                        MemoryClass::Shared => add(&mut client.shared_bytes, bytes),
                        MemoryClass::Other => {}
                    }
                }
            }
        }
    }
    if !found_driver {
        return None;
    }
    for (engine, capacity) in capacities {
        if let Some(EngineCounter::Nanoseconds { capacity: slot, .. }) =
            client.engines.get_mut(&engine)
        {
            *slot = capacity;
        }
    }
    for (engine, busy) in cycles {
        if let Some(total) = total_cycles.get(&engine) {
            client.engines.insert(
                engine,
                EngineCounter::Cycles {
                    busy,
                    total: *total,
                },
            );
        }
    }
    Some(client)
}

fn add(slot: &mut Option<u64>, bytes: u64) {
    *slot = Some(slot.unwrap_or(0).saturating_add(bytes));
}

enum MemoryClass {
    Local,
    Shared,
    Other,
}

/// Which Windows memory pool a DRM memory region corresponds to.
fn memory_class(region: &str) -> MemoryClass {
    match region {
        "vram" | "local0" | "local" | "vram0" => MemoryClass::Local,
        "gtt" | "system0" | "system" | "gart" => MemoryClass::Shared,
        // `drm-memory-cpu` (amdgpu) is CPU-visible-only memory, and unknown
        // regions are not guessed into either pool.
        _ => MemoryClass::Other,
    }
}

/// `<N> [KiB|MiB|GiB]` → bytes.
fn parse_memory(value: &str) -> Option<u64> {
    let mut parts = value.split_whitespace();
    let number: u64 = parts.next()?.parse().ok()?;
    let scale = match parts.next() {
        None => 1,
        Some("KiB") => 1024,
        Some("MiB") => 1024 * 1024,
        Some("GiB") => 1024 * 1024 * 1024,
        Some(_) => return None,
    };
    Some(number.saturating_mul(scale))
}

/// The Windows engine type a driver's engine class corresponds to, so Linux
/// rows read "GPU 0 - 3D" like Windows and the engine graphs pick them up.
///
/// The keys are the drivers' own `drm-engine-<class>` names: i915 publishes its
/// `enum drm_i915_gem_engine_class` names, xe the short RCS/BCS/… ones, amdgpu
/// its `AMDGPU_HW_IP_*` aliases, and nouveau, panfrost/panthor, v3d and msm
/// their pipeline stages. Each name is mapped by the hardware behind it, since
/// that is what the chart and the "GPU 0 - …" label mean: the graphics pipeline
/// is `3D`, a decode block `VideoDecode`, an encoder `VideoEncode`, a
/// blitter/DMA queue `Copy`, a compute-only queue `Compute`, and
/// scaling/colour conversion `VideoProcessing`.
///
/// A class no arm covers keeps the driver's own name. Charting it as another
/// engine would credit hardware it never ran on, which is worse than an unusual
/// label the user can still read off the driver.
pub fn engine_type(driver_engine: &str) -> String {
    match driver_engine {
        // The graphics pipeline, one engine under many names: i915 `render`,
        // xe `rcs`, amdgpu `gfx`, nouveau `gr`. panfrost and panthor publish
        // its raster and tiling stages, v3d its binning and shading passes, and
        // panthor's only documented key is the driver name for the CSF queue
        // that runs that whole job stream.
        "render" | "rcs" | "gfx" | "gr" | "graphics" | "gpu" | "fragment" | "vertex-tiler"
        | "tiler" | "bin" | "csf" | "panthor" => "3D".into(),
        // Compute-only queues: xe `ccs`, amdgpu's KFD compute rings and v3d's
        // compute shader dispatch, which cannot run graphics work at all.
        "compute" | "ccs" | "csb" | "csd" => "Compute".into(),
        // Decode blocks: i915 `video`/xe `vcs`, amdgpu `dec` and its pre-VCN
        // UVD name, nouveau `dec`/`mpeg`, msm's video decoder.
        "video" | "vcs" | "dec" | "uvd" | "mpeg" | "nvdec" | "msvld" => "VideoDecode".into(),
        // VCN 4 and later decode and encode through one queue and fdinfo does
        // not split it: charted as the decoder, never guessed into the encoder.
        "vcn_unified" => "VideoDecode".into(),
        // Encode blocks: amdgpu `enc`/`enc_1` and its pre-VCN VCE name,
        // nouveau `enc`. i915 has no encode engine of its own.
        "enc" | "enc_1" | "vce" | "nvenc" | "vcn_enc" => "VideoEncode".into(),
        // JPEG rings stay their own type: a JPEG decode must not be added to
        // the video decoder's chart just because it shares the VCN block.
        "jpeg" | "vcn_jpeg" | "nvjpg" => "VideoJpeg".into(),
        // Blitter and DMA queues, and v3d's texture formatting unit, which
        // does the tiled/linear and format blits.
        "copy" | "bcs" | "dma" | "sdma" | "ce" | "tfu" => "Copy".into(),
        // Post-processing and scaling: i915 `video-enhance` (VEBox), amdgpu's
        // video processing engine, nouveau's video/image compositor, msm's
        // post-processing pipeline.
        "video-enhance" | "vecs" | "vic" | "vpe" | "msppp" => "VideoProcessing".into(),
        other => other.to_string(),
    }
}

/// Per-client engine-time deltas between consecutive reads.
///
/// Keyed by (pid, client id, engine), so a client that two processes share
/// through an inherited descriptor is still measured once per holder pid that
/// it was first seen under, and a new client contributes only from its
/// second read (its lifetime counter may predate the window).
#[derive(Debug, Default)]
pub struct EngineAccountant {
    previous: HashMap<(u32, u64, String), EngineCounter>,
}

impl EngineAccountant {
    /// Busy percent per (pid, pdev, engine type) for this window.
    ///
    /// `clients` is every client read this tick with its holder pid. A client
    /// without an id cannot be told apart from its duplicates and is skipped.
    ///
    /// Every engine a client publishes is reported once the window can measure
    /// it, including one whose counter did not move: a published idle engine is
    /// a measured 0 %, and the adapter list needs the entry to offer that engine
    /// in its charts. An engine this window cannot measure (a counter that
    /// restarted, or one republished in another unit) is absent instead of
    /// showing a fabricated number. Classes that mean the same Windows engine
    /// type are summed, and the sum is clamped to 100 %.
    pub fn window(
        &mut self,
        clients: &[(u32, DrmClient)],
        interval_s: f64,
    ) -> HashMap<(u32, String, String), f32> {
        let interval_ns = (interval_s.max(0.001) * 1e9) as u64;
        let mut next = HashMap::new();
        let mut out: HashMap<(u32, String, String), f32> = HashMap::new();
        for (pid, client) in clients {
            let Some(id) = client.client_id else {
                continue;
            };
            let pdev = client.pdev.clone().unwrap_or_default();
            for (engine, counter) in &client.engines {
                let key = (*pid, id, engine.clone());
                if next.contains_key(&key) {
                    continue;
                }
                let pct = self
                    .previous
                    .get(&key)
                    .and_then(|before| busy_pct(*before, *counter, interval_ns));
                next.insert(key, *counter);
                if let Some(pct) = pct {
                    let slot = out
                        .entry((*pid, pdev.clone(), engine_type(engine)))
                        .or_insert(0.0);
                    *slot = (*slot + pct).min(100.0);
                }
            }
        }
        self.previous = next;
        out
    }

    pub fn forget(&mut self) {
        self.previous.clear();
    }
}

/// Busy share of one engine class between two reads, or `None` when this window
/// cannot measure it.
fn busy_pct(before: EngineCounter, now: EngineCounter, interval_ns: u64) -> Option<f32> {
    match (before, now) {
        (
            EngineCounter::Nanoseconds {
                busy_ns: a,
                capacity: ca,
            },
            EngineCounter::Nanoseconds {
                busy_ns: b,
                capacity: cb,
            },
        ) => {
            // A smaller reading means the lifetime counter restarted (the
            // driver hands a new client the id of a closed one), not that the
            // class slept through the window: the busy time of this window is
            // unknown, and 0 % would report the class as idle.
            let busy = b.checked_sub(a)?;
            // The class offered `capacity` engines for the interval, so its
            // share is measured against that much engine time instead of the
            // wall clock. The wider of the two readings is used: a capacity
            // line that went away (i915 prints it only above one) or an instance
            // that was removed must not read the summed time of the remaining
            // instances as more than one engine's worth.
            let capacity = u64::from(cb.max(ca).max(1));
            let available = interval_ns.saturating_mul(capacity);
            // `window` floors the interval at a millisecond, so `available` is
            // never zero.
            Some((busy as f64 / available as f64 * 100.0).clamp(0.0, 100.0) as f32)
        }
        (
            EngineCounter::Cycles { busy: a, total: ta },
            EngineCounter::Cycles { busy: b, total: tb },
        ) => {
            let busy = b.checked_sub(a)?;
            let total = tb.checked_sub(ta)?;
            // `drm-total-cycles` is a GPU timestamp rather than a per-window
            // budget: if it did not advance there is no window to divide by, and
            // 0 % would claim an engine that was never measured.
            if total == 0 {
                return None;
            }
            Some((busy as f64 / total as f64 * 100.0).clamp(0.0, 100.0) as f32)
        }
        // The class is published in another unit than last time (an fdinfo
        // format change, or a client id reused by a process on another driver):
        // the two readings cannot be differenced.
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AMDGPU: &str = "pos:\t0\nflags:\t02100002\nmnt_id:\t26\nino:\t1137\n\
drm-driver:\tamdgpu\ndrm-client-id:\t17\ndrm-pdev:\t0000:03:00.0\n\
drm-memory-vram:\t102400 KiB\ndrm-memory-gtt:\t2048 KiB\ndrm-memory-cpu:\t0 KiB\n\
drm-engine-gfx:\t1000000000 ns\ndrm-engine-dec:\t5000 ns\n";

    /// A client of `driver` on one adapter whose engines are exactly these.
    fn drm_client(driver: &str, engines: &[(&str, EngineCounter)]) -> DrmClient {
        DrmClient {
            driver: driver.to_string(),
            pdev: Some("0000:00:02.0".into()),
            client_id: Some(5),
            engines: engines
                .iter()
                .map(|(engine, counter)| (engine.to_string(), *counter))
                .collect(),
            ..DrmClient::default()
        }
    }

    fn busy(busy_ns: u64, capacity: u32) -> EngineCounter {
        EngineCounter::Nanoseconds { busy_ns, capacity }
    }

    fn cycles(busy: u64, total: u64) -> EngineCounter {
        EngineCounter::Cycles { busy, total }
    }

    /// The [`EngineAccountant::window`] key of `windows_engine` on a client of
    /// [`drm_client`].
    fn chart_key(pid: u32, windows_engine: &str) -> (u32, String, String) {
        (pid, "0000:00:02.0".to_string(), windows_engine.to_string())
    }

    #[test]
    fn amdgpu_fdinfo_yields_engines_and_both_memory_pools() {
        let client = parse_fdinfo(AMDGPU).unwrap();
        assert_eq!(client.driver, "amdgpu");
        assert_eq!(client.pdev.as_deref(), Some("0000:03:00.0"));
        assert_eq!(client.client_id, Some(17));
        assert_eq!(client.vram_bytes, Some(102_400 * 1024));
        assert_eq!(client.shared_bytes, Some(2048 * 1024));
        assert_eq!(
            client.engines["gfx"],
            EngineCounter::Nanoseconds {
                busy_ns: 1_000_000_000,
                capacity: 1
            }
        );
    }

    #[test]
    fn i915_capacity_and_xe_cycles_are_understood() {
        let i915 = parse_fdinfo(
            "drm-driver: i915\ndrm-client-id: 3\ndrm-engine-video: 400 ns\n\
             drm-engine-capacity-video: 2\ndrm-resident-system0: 4 MiB\n",
        )
        .unwrap();
        assert_eq!(
            i915.engines["video"],
            EngineCounter::Nanoseconds {
                busy_ns: 400,
                capacity: 2
            }
        );
        assert_eq!(i915.shared_bytes, Some(4 * 1024 * 1024));

        let xe = parse_fdinfo(
            "drm-driver: xe\ndrm-client-id: 9\ndrm-cycles-rcs: 50\ndrm-total-cycles-rcs: 200\n\
             drm-resident-vram0: 1 GiB\n",
        )
        .unwrap();
        assert_eq!(
            xe.engines["rcs"],
            EngineCounter::Cycles {
                busy: 50,
                total: 200
            }
        );
        assert_eq!(xe.vram_bytes, Some(1024 * 1024 * 1024));
    }

    #[test]
    fn non_drm_descriptors_are_not_clients() {
        assert_eq!(parse_fdinfo("pos:\t0\nflags:\t02\nmnt_id:\t5\n"), None);
    }

    /// The kernel prints `drm-driver`, `drm-client-id` and `drm-pdev` for every
    /// DRM file; only the driver's own counters make it a measurement. The
    /// proprietary NVIDIA driver's client must not pass for one — that is what
    /// turned "keeps a render node open" into a fabricated 0 %.
    #[test]
    fn a_client_without_counters_is_not_a_measurement() {
        let nvidia = parse_fdinfo(
            "pos:\t0\nflags:\t02100002\nmnt_id:\t30\nino:\t252\n\
             drm-driver:\tnvidia-drm\ndrm-client-id:\t7\ndrm-pdev:\t0000:06:00.0\n",
        )
        .expect("a DRM client");
        assert!(!nvidia.publishes_usage_stats());

        let amdgpu = parse_fdinfo(AMDGPU).expect("a DRM client");
        assert!(amdgpu.publishes_usage_stats());

        // Memory without engine counters is still a measurement.
        let memory_only =
            parse_fdinfo("drm-driver:\tnouveau\ndrm-client-id:\t1\ndrm-memory-vram:\t4 MiB\n")
                .expect("a DRM client");
        assert!(memory_only.publishes_usage_stats());
    }

    #[test]
    fn engine_time_becomes_a_busy_share_per_window() {
        let client = |gfx_ns: u64, video_ns: u64| DrmClient {
            driver: "i915".into(),
            pdev: Some("0000:00:02.0".into()),
            client_id: Some(5),
            engines: [
                (
                    "render".to_string(),
                    EngineCounter::Nanoseconds {
                        busy_ns: gfx_ns,
                        capacity: 1,
                    },
                ),
                (
                    "video".to_string(),
                    EngineCounter::Nanoseconds {
                        busy_ns: video_ns,
                        capacity: 2,
                    },
                ),
            ]
            .into(),
            ..DrmClient::default()
        };
        let mut accountant = EngineAccountant::default();
        assert!(
            accountant.window(&[(7, client(0, 0))], 1.0).is_empty(),
            "a first read has no window"
        );
        // A duplicate descriptor of the same client is counted once.
        let shares = accountant.window(
            &[
                (7, client(250_000_000, 1_000_000_000)),
                (7, client(250_000_000, 1_000_000_000)),
            ],
            1.0,
        );
        let key = |engine: &str| (7, "0000:00:02.0".to_string(), engine.to_string());
        assert_eq!(shares[&key("3D")], 25.0);
        // 1 s of busy time over two video instances is half their capacity.
        assert_eq!(shares[&key("VideoDecode")], 50.0);
    }

    /// Every engine class a mainstream driver publishes, mapped to the Windows
    /// engine type that means the same hardware.
    #[test]
    fn driver_engine_classes_carry_their_windows_engine_type() {
        let cases: &[(&str, &str)] = &[
            // i915 (`enum drm_i915_gem_engine_class`) and xe's short names.
            ("render", "3D"),
            ("rcs", "3D"),
            ("copy", "Copy"),
            ("bcs", "Copy"),
            ("video", "VideoDecode"),
            ("vcs", "VideoDecode"),
            ("video-enhance", "VideoProcessing"),
            ("vecs", "VideoProcessing"),
            ("compute", "Compute"),
            ("ccs", "Compute"),
            // amdgpu's `AMDGPU_HW_IP_*` aliases, plus its pre-VCN IP names.
            ("gfx", "3D"),
            ("dec", "VideoDecode"),
            ("uvd", "VideoDecode"),
            ("enc", "VideoEncode"),
            ("enc_1", "VideoEncode"),
            ("vce", "VideoEncode"),
            ("vcn_unified", "VideoDecode"),
            ("jpeg", "VideoJpeg"),
            ("vcn_jpeg", "VideoJpeg"),
            ("dma", "Copy"),
            ("sdma", "Copy"),
            ("vpe", "VideoProcessing"),
            // nouveau.
            ("gr", "3D"),
            ("mpeg", "VideoDecode"),
            ("vic", "VideoProcessing"),
            // panfrost and panthor, whose documented key is the driver name.
            ("fragment", "3D"),
            ("vertex-tiler", "3D"),
            ("tiler", "3D"),
            ("bin", "3D"),
            ("csf", "3D"),
            ("panthor", "3D"),
            // v3d: the binning and shading passes are graphics, the compute
            // dispatch is compute, the texture formatting unit does the blits.
            ("csd", "Compute"),
            ("tfu", "Copy"),
            // msm.
            ("msvld", "VideoDecode"),
            ("msppp", "VideoProcessing"),
        ];
        for (driver_engine, windows_engine) in cases {
            assert_eq!(
                engine_type(driver_engine),
                *windows_engine,
                "{driver_engine}"
            );
        }
    }

    /// A class no arm covers keeps the driver's own name; folding it into
    /// another engine's chart would credit hardware it never ran on.
    #[test]
    fn an_unknown_engine_class_keeps_its_driver_name() {
        assert_eq!(engine_type("nv_foo"), "nv_foo");
        assert_eq!(engine_type(""), "");
    }

    /// `drm-engine-<class>` sums the busy time of the class' instances, so the
    /// share of a class is measured against `capacity` engines, not the clock.
    #[test]
    fn a_class_share_is_measured_against_its_capacity() {
        // (previous ns, now ns, capacity, interval s, share)
        let cases: &[(u64, u64, u32, f64, f32)] = &[
            // One instance busy half a second.
            (0, 500_000_000, 1, 1.0, 50.0),
            // Half of one instance of two.
            (0, 1_000_000_000, 2, 1.0, 50.0),
            // Both instances saturated: a second of wall clock holds two
            // seconds of engine time.
            (0, 2_000_000_000, 2, 1.0, 100.0),
            // More busy time than the nominal interval allows (a slow tick) is
            // clamped, never charted above 100 %.
            (0, 2_000_000_000, 1, 0.5, 100.0),
        ];
        for (before, now, capacity, interval_s, share) in cases {
            let mut accountant = EngineAccountant::default();
            let first = drm_client("i915", &[("video", busy(*before, *capacity))]);
            let first_shares = accountant.window(&[(7, first)], *interval_s);
            assert!(first_shares.is_empty(), "a first read has no window");
            let next = drm_client("i915", &[("video", busy(*now, *capacity))]);
            let shares = accountant.window(&[(7, next)], *interval_s);
            assert_eq!(
                shares[&chart_key(7, "VideoDecode")],
                *share,
                "{before} -> {now}"
            );
        }
    }

    /// xe publishes cycles instead of nanoseconds: the share is the busy cycles
    /// over the GPU timestamp that advanced with them, with no interval at all.
    #[test]
    fn xe_cycles_are_busy_cycles_over_the_advanced_timestamp() {
        // (previous, now, share; `None` when the window cannot be measured)
        let cases: &[(EngineCounter, EngineCounter, Option<f32>)] = &[
            (cycles(0, 0), cycles(5, 10), Some(50.0)),
            (cycles(10, 1_000), cycles(60, 2_000), Some(5.0)),
            // The timestamp did not advance: there is no window to divide by,
            // and 0 % would claim an engine that was never measured.
            (cycles(10, 1_000), cycles(20, 1_000), None),
            // Busy cycles outran the timestamp (the two are sampled at slightly
            // different moments): clamped, never charted above 100 %.
            (cycles(10, 1_000), cycles(1_010, 1_100), Some(100.0)),
        ];
        for (before, now, share) in cases {
            let mut accountant = EngineAccountant::default();
            let first = drm_client("xe", &[("rcs", *before)]);
            let first_shares = accountant.window(&[(7, first)], 1.0);
            assert!(first_shares.is_empty(), "a first read has no window");
            let next = drm_client("xe", &[("rcs", *now)]);
            let shares = accountant.window(&[(7, next)], 1.0);
            // `None` pins "no measurement": the engine stays absent, not 0 %.
            let measured = shares.get(&chart_key(7, "3D")).copied();
            assert_eq!(measured, *share, "{before:?} -> {now:?}");
        }
    }

    /// An engine the driver publishes but that did not run is a MEASURED 0 %.
    /// Dropping it would take the engine off the adapter's chart menu, where an
    /// idle encoder is exactly what the user is about to ask about.
    #[test]
    fn an_idle_engine_the_driver_publishes_stays_in_the_window() {
        let mut accountant = EngineAccountant::default();
        let first = drm_client("i915", &[("render", busy(0, 1)), ("enc", busy(0, 1))]);
        let first_shares = accountant.window(&[(9, first)], 1.0);
        assert!(first_shares.is_empty(), "a first read has no window");
        let next = drm_client(
            "i915",
            &[("render", busy(250_000_000, 1)), ("enc", busy(0, 1))],
        );
        let shares = accountant.window(&[(9, next)], 1.0);
        assert_eq!(shares[&chart_key(9, "3D")], 25.0);
        assert_eq!(shares[&chart_key(9, "VideoEncode")], 0.0);
    }

    /// What a class means can change between two reads: a capacity line appears
    /// or goes away, or a client id is handed to a new client. Neither may chart
    /// above 100 % nor turn into a fabricated 0.
    #[test]
    fn a_changed_capacity_or_a_restarted_counter_stays_bounded() {
        // Two instances collapse into one between the reads (i915 prints the
        // capacity line only above one). The summed busy time was measured
        // while both were there, so the class keeps its two-engine average
        // instead of reading 150 % of the one instance left.
        let mut accountant = EngineAccountant::default();
        let wide = drm_client("amdgpu", &[("gfx", busy(0, 2))]);
        accountant.window(&[(11, wide)], 1.0);
        let narrow = drm_client("amdgpu", &[("gfx", busy(1_500_000_000, 1))]);
        let shares = accountant.window(&[(11, narrow)], 1.0);
        assert_eq!(shares[&chart_key(11, "3D")], 75.0);

        // The same client id now holds a client whose counter restarted: the
        // window cannot be measured, and the next window learns the new
        // baseline instead of the reset poisoning it.
        let mut accountant = EngineAccountant::default();
        let old = drm_client("amdgpu", &[("gfx", busy(5_000_000_000, 1))]);
        accountant.window(&[(12, old)], 1.0);
        let restarted = drm_client("amdgpu", &[("gfx", busy(0, 1))]);
        let restarted_shares = accountant.window(&[(12, restarted)], 1.0);
        // A restart is not an idle window: nothing about it was measured.
        assert!(!restarted_shares.contains_key(&chart_key(12, "3D")));
        let recovered = drm_client("amdgpu", &[("gfx", busy(250_000_000, 1))]);
        let shares = accountant.window(&[(12, recovered)], 1.0);
        assert_eq!(shares[&chart_key(12, "3D")], 25.0);
    }

    /// Two classes can mean the same Windows engine type (amdgpu names its copy
    /// queues `dma` and `sdma`): their shares add up, and the sum is clamped
    /// instead of charting 150 %.
    #[test]
    fn engine_classes_of_one_type_sum_and_clamp() {
        let mut accountant = EngineAccountant::default();
        let first = drm_client("amdgpu", &[("dma", busy(0, 1)), ("sdma", busy(0, 1))]);
        assert!(accountant.window(&[(13, first)], 1.0).is_empty());
        // Each copy queue is 75 % busy, and both belong to the same chart.
        let next = drm_client(
            "amdgpu",
            &[
                ("dma", busy(750_000_000, 1)),
                ("sdma", busy(750_000_000, 1)),
            ],
        );
        let shares = accountant.window(&[(13, next)], 1.0);
        assert_eq!(shares[&chart_key(13, "Copy")], 100.0);
    }

    /// Key order is the driver's, so a capacity line may precede or follow the
    /// engine it belongs to.
    #[test]
    fn a_capacity_line_applies_whether_it_leads_or_trails_its_engine() {
        for text in [
            "drm-driver: i915\ndrm-engine-vecs: 400 ns\ndrm-engine-capacity-vecs: 3\n",
            "drm-driver: i915\ndrm-engine-capacity-vecs: 3\ndrm-engine-vecs: 400 ns\n",
        ] {
            let client = parse_fdinfo(text).expect("a DRM client");
            assert_eq!(client.engines["vecs"], busy(400, 3), "{text}");
        }
    }
}
