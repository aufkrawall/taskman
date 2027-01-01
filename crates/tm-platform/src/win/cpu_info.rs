//! Static CPU facts: sockets, physical cores, caches, virtualization, base clock.
//! Sources: GetLogicalProcessorInformationEx (topology/caches), CPUID and SMBIOS.
//! Hybrid P/E-core topology comes from GetSystemCpuSetInformation, which
//! reports every logical processor's EfficiencyClass together with the CPU Set
//! ID that SetProcessDefaultCpuSets needs; the RelationProcessorCore
//! EfficiencyClass serves as the fallback when CPU sets cannot be enumerated.

#[derive(Debug, Clone, Default)]
pub struct CpuStatic {
    pub sockets: usize,
    pub physical_cores: usize,
    /// Total L1 cache (data + instruction) summed over every distinct
    /// cache instance on the machine, KB — what Task Manager labels L1.
    pub l1_kb_total: u64,
    pub l2_kb_total: u64,
    pub l3_kb_total: u64,
    pub base_mhz: f32,
    pub virtualization: String,
    /// Whether the logical processors span more than one EfficiencyClass
    /// (Intel 12th+ gen, AMD Zen 4+). False on a uniform CPU, where the
    /// P/E-core controls have nothing to choose between.
    pub is_hybrid: bool,
    /// Logical processors on Performance cores (the highest EfficiencyClass).
    pub p_core_count: usize,
    /// Logical processors on Efficiency cores (every class below the highest).
    pub e_core_count: usize,
    /// Affinity mask of the P-core logical processors in group 0. Usable only
    /// when it covers every P-core LP: `p_core_mask.count_ones() == p_core_count`.
    pub p_core_mask: u64,
    /// Affinity mask of the E-core logical processors in group 0; same
    /// completeness rule as [`Self::p_core_mask`].
    pub e_core_mask: u64,
    /// CPU Set IDs of the P-core logical processors, for
    /// SetProcessDefaultCpuSets. Empty when CPU sets could not be enumerated.
    pub p_core_cpu_sets: Vec<u32>,
    /// CPU Set IDs of the E-core logical processors.
    pub e_core_cpu_sets: Vec<u32>,
}

impl CpuStatic {
    pub fn probe() -> CpuStatic {
        let mut out = CpuStatic::default();

        // ---- topology + caches via GLPI ------------------------------------
        collect_topology(&mut out);

        // ---- hybrid P/E-core topology --------------------------------------
        if let Some(groups) = hybrid_core_groups() {
            out.is_hybrid = groups.is_hybrid;
            out.p_core_count = groups.p_core_count;
            out.e_core_count = groups.e_core_count;
            out.p_core_mask = groups.p_core_mask;
            out.e_core_mask = groups.e_core_mask;
            out.p_core_cpu_sets = groups.p_core_cpu_sets.clone();
            out.e_core_cpu_sets = groups.e_core_cpu_sets.clone();
        }

        out.virtualization = virtualization_state().into();

        // ---- cpuid extras ---------------------------------------------------
        #[cfg(target_arch = "x86_64")]
        {
            let cpuid = raw_cpuid::CpuId::new();
            if let Some(freq) = cpuid.get_processor_frequency_info() {
                out.base_mhz = freq.processor_base_frequency() as f32;
            }
            // CPUID leaf 0x16 is optional and modern CPU brand strings often
            // omit the old "@ 3.40GHz" suffix. Windows already exposes the
            // firmware SMBIOS table, whose Type-4 Current Speed field is the
            // processor speed reported at boot. It is a much better static
            // fallback than silently leaving Task Manager's Base speed blank.
            if out.base_mhz == 0.0 {
                out.base_mhz = smbios_base_mhz();
            }
            if out.base_mhz == 0.0
                && let Some(brand) = cpuid.get_processor_brand_string()
            {
                out.base_mhz = parse_base_from_brand(brand.as_str());
            }
        }

        // Non-x86 Windows still gets a firmware-provided nominal speed where
        // the machine supplies SMBIOS Type 4.
        #[cfg(not(target_arch = "x86_64"))]
        {
            out.base_mhz = smbios_base_mhz();
        }

        // A failed topology walk leaves `sockets` at 0, the model's
        // "unknown"; it used to be patched to 1 next to an unknown core count.
        out
    }
}

/// Task Manager's "Virtualization" row: whether hardware virtualization is
/// usable, not merely whether the CPU implements it.
///
/// CPUID's VMX/SVM bits describe the silicon and stay set when the firmware
/// has the feature switched off, so they reported "Enabled" on exactly the
/// machines where it is not. `PF_VIRT_FIRMWARE_ENABLED` is the OS's answer to
/// the firmware question. A running hypervisor (Hyper-V, VBS) also counts:
/// the root partition then sees virtualized CPUID, but the feature is in use.
fn virtualization_state() -> &'static str {
    use crate::win::win32::api::IsProcessorFeaturePresent;
    use windows::Win32::System::Threading::PF_VIRT_FIRMWARE_ENABLED;

    let firmware_enabled = IsProcessorFeaturePresent(PF_VIRT_FIRMWARE_ENABLED).as_bool();
    #[cfg(target_arch = "x86_64")]
    let hypervisor = raw_cpuid::CpuId::new()
        .get_feature_info()
        .is_some_and(|fi| fi.has_hypervisor());
    #[cfg(not(target_arch = "x86_64"))]
    let hypervisor = false;
    if firmware_enabled || hypervisor {
        "Enabled"
    } else {
        "Disabled"
    }
}

/// Parse "@ 3.40GHz" from a brand string as a last-resort base-clock fallback.
/// x86_64 only: ARM64 has no CPUID brand string.
#[cfg(target_arch = "x86_64")]
fn parse_base_from_brand(brand: &str) -> f32 {
    let Some(idx) = brand.to_ascii_lowercase().find("ghz") else {
        return 0.0;
    };
    let lower = brand.to_ascii_lowercase();
    let start = lower[..idx]
        .char_indices()
        .rev()
        .find(|(_, c)| !(c.is_ascii_digit() || *c == '.' || *c == ' '))
        .map_or(0, |(i, _)| i + 1);
    lower[start..idx]
        .trim()
        .parse()
        .ok()
        .map_or(0.0, |g: f32| g * 1000.0)
}

/// Firmware fallback for CPUs that do not implement CPUID leaf 0x16.
///
/// SMBIOS Type 4 offsets are header-inclusive: Max Speed at 14h and Current
/// Speed at 16h. Per the SMBIOS spec Current Speed is the processor speed at
/// system boot. Prefer it because it corresponds most closely to the nominal
/// value Task Manager labels "Base speed"; Max Speed is only a fallback for
/// firmware that leaves Current Speed unset. Multiple populated sockets use
/// the largest non-zero nominal value.
fn smbios_base_mhz() -> f32 {
    super::memory_info::smbios_table().map_or(0.0, |table| base_mhz_from_smbios_table(&table))
}

fn base_mhz_from_smbios_table(table: &[u8]) -> f32 {
    let mut best_current = 0u16;
    let mut best_max = 0u16;
    let mut i = 0usize;
    while i + 4 <= table.len() {
        let ty = table[i];
        let len = table[i + 1] as usize;
        if len < 4 || i + len > table.len() {
            break;
        }
        if ty == 4 && len >= 0x18 {
            let max = u16::from_le_bytes([table[i + 0x14], table[i + 0x15]]);
            let current = u16::from_le_bytes([table[i + 0x16], table[i + 0x17]]);
            if current != 0 && current != u16::MAX {
                best_current = best_current.max(current);
            }
            if max != 0 && max != u16::MAX {
                best_max = best_max.max(max);
            }
        }

        // Skip the formatted section plus its double-NUL-terminated strings.
        let mut end = i + len;
        while end + 1 < table.len() && !(table[end] == 0 && table[end + 1] == 0) {
            end += 1;
        }
        if end + 1 >= table.len() {
            break;
        }
        i = end + 2;
    }
    // SMBIOS "Current Speed" reflects the configured clock; "Max Speed" is
    // only a fallback when current is absent/unknown (test parity).
    if best_current != 0 {
        best_current as f32
    } else {
        best_max as f32
    }
}

super::win32::buffer::pod!(windows::Win32::System::SystemInformation::CACHE_RELATIONSHIP);
super::win32::buffer::pod!(
    windows::Win32::System::SystemInformation::SYSTEM_CPU_SET_INFORMATION,
    windows::Win32::System::SystemInformation::PROCESSOR_RELATIONSHIP
);

fn collect_topology(out: &mut CpuStatic) {
    use windows::Win32::System::SystemInformation::{
        CACHE_RELATIONSHIP, GetLogicalProcessorInformationEx, RelationAll, RelationCache,
        RelationProcessorCore, RelationProcessorPackage,
    };
    /// `Relationship` and `Size`, which every entry starts with.
    const HEADER: usize = 2 * size_of::<u32>();

    let mut len: u32 = 0;
    // SAFETY: without a buffer the call only reports the size it needs.
    let _ = unsafe { GetLogicalProcessorInformationEx(RelationAll, None, &mut len) };
    if len == 0 {
        return;
    }
    let mut buf = super::win32::AlignedBuf::zeroed(len as usize);
    // SAFETY: at most `len` bytes are written, and the buffer has them.
    let filled = unsafe {
        GetLogicalProcessorInformationEx(RelationAll, Some(buf.as_mut_ptr().cast()), &mut len)
    };
    if filled.is_err() {
        return;
    }

    // Walk the variable-length entries.
    let mut offset = 0usize;
    while let Some(&[relationship, size]) = buf.records::<u32>(offset, 2) {
        let relationship = relationship.cast_signed();
        if relationship == RelationProcessorPackage.0 {
            out.sockets += 1;
        } else if relationship == RelationProcessorCore.0 {
            out.physical_cores += 1;
        } else if relationship == RelationCache.0
            && let Some(cache) = buf.record::<CACHE_RELATIONSHIP>(offset + HEADER)
        {
            add_cache(out, cache.Level, u64::from(cache.CacheSize));
        }
        if (size as usize) < HEADER {
            break; // safety against malformed data
        }
        offset += size as usize;
    }
}

/// Fold one `RelationCache` record into the per-level totals.
///
/// Every record is one physical cache instance; its processor mask only says
/// which logical processors share it. The size is therefore counted once, in
/// full — dividing it by the sharers reported a 32 MB L3 shared by 16
/// threads as 2 MB, and halved every SMT core's L1/L2.
fn add_cache(out: &mut CpuStatic, level: u8, size_bytes: u64) {
    let kb = size_bytes / 1024;
    match level {
        1 => out.l1_kb_total += kb,
        2 => out.l2_kb_total += kb,
        3 => out.l3_kb_total += kb,
        _ => {}
    }
}

// --------------------------------------------------------- hybrid P/E cores

/// One logical processor's CPU Set facts, as `GetSystemCpuSetInformation`
/// reports them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CpuSetEntry {
    /// CPU Set ID — the handle `SetProcessDefaultCpuSets` takes.
    pub id: u32,
    pub group: u16,
    pub logical_processor_index: u8,
    pub efficiency_class: u8,
}

/// The machine's hybrid core topology, grouped from the enumerated
/// EfficiencyClass values.
///
/// Class numbers are NEVER hardcoded: Intel 12th-14th gen reports E=0/P=1,
/// Meteor/Lunar Lake adds a third tier (LP-E=0, E=1, P=2), and AMD follows
/// its own numbering. The highest class present is the Performance tier;
/// every lower class counts as Efficiency.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct HybridCoreGroups {
    pub is_hybrid: bool,
    /// All logical processors of the Performance tier.
    pub p_core_count: usize,
    /// All logical processors of the Efficiency tiers.
    pub e_core_count: usize,
    /// Group-0 affinity bits of the Performance tier. Complete — and thus
    /// usable as a fallback affinity mask — exactly when
    /// `p_core_mask.count_ones() as usize == p_core_count`.
    pub p_core_mask: u64,
    /// Group-0 affinity bits of the Efficiency tiers; same completeness rule.
    pub e_core_mask: u64,
    /// CPU Set IDs of the Performance tier, for `SetProcessDefaultCpuSets`.
    pub p_core_cpu_sets: Vec<u32>,
    /// CPU Set IDs of the Efficiency tiers.
    pub e_core_cpu_sets: Vec<u32>,
}

/// The Performance tier of a set of EfficiencyClass values: the highest
/// class when at least two distinct classes exist, `None` for a uniform CPU
/// (nothing to choose between, so not hybrid).
pub(crate) fn performance_class(classes: impl IntoIterator<Item = u8>) -> Option<u8> {
    let mut distinct = std::collections::BTreeSet::new();
    let mut max = 0u8;
    for class in classes {
        distinct.insert(class);
        max = max.max(class);
    }
    (distinct.len() >= 2).then_some(max)
}

/// Group enumerated CPU sets into the P/E tiers. Logical processors outside
/// group 0 or past bit 63 still count toward `*_core_count` but contribute
/// no mask bit, so an incomplete mask is detectable at the use site.
pub(crate) fn group_cpu_sets(entries: &[CpuSetEntry]) -> HybridCoreGroups {
    let Some(p_class) = performance_class(entries.iter().map(|e| e.efficiency_class)) else {
        return HybridCoreGroups::default();
    };
    let mut groups = HybridCoreGroups {
        is_hybrid: true,
        ..HybridCoreGroups::default()
    };
    for entry in entries {
        let performance = entry.efficiency_class == p_class;
        let (count, mask, sets) = if performance {
            (
                &mut groups.p_core_count,
                &mut groups.p_core_mask,
                &mut groups.p_core_cpu_sets,
            )
        } else {
            (
                &mut groups.e_core_count,
                &mut groups.e_core_mask,
                &mut groups.e_core_cpu_sets,
            )
        };
        *count += 1;
        sets.push(entry.id);
        if entry.group == 0 && entry.logical_processor_index < 64 {
            *mask |= 1u64 << entry.logical_processor_index;
        }
    }
    groups
}

/// Group per-core facts from the `RelationProcessorCore` walk — the fallback
/// when CPU sets cannot be enumerated. Each core contributes
/// `(EfficiencyClass, lp_count, mask_bits)`: its logical-processor count and
/// the group-0 affinity bits that represent it (`0` when the core lives
/// outside group 0 or spans groups, so an incomplete mask stays detectable
/// at the use site). No CPU Set IDs this way — only the affinity-mask path
/// remains usable.
pub(crate) fn group_core_classes(cores: &[(u8, u32, u64)]) -> HybridCoreGroups {
    let Some(p_class) = performance_class(cores.iter().map(|&(class, _, _)| class)) else {
        return HybridCoreGroups::default();
    };
    let mut groups = HybridCoreGroups {
        is_hybrid: true,
        ..HybridCoreGroups::default()
    };
    for &(class, lp_count, mask_bits) in cores {
        let (count, group_mask) = if class == p_class {
            (&mut groups.p_core_count, &mut groups.p_core_mask)
        } else {
            (&mut groups.e_core_count, &mut groups.e_core_mask)
        };
        *count += lp_count as usize;
        *group_mask |= mask_bits;
    }
    groups
}

/// The machine's hybrid core groups, probed once per process. `None` when
/// the CPU is not hybrid or the topology could not be enumerated at all.
/// Both the sampler (via [`CpuStatic::probe`]) and the process operations
/// read this same cache, so the two never disagree.
pub(crate) fn hybrid_core_groups() -> Option<&'static HybridCoreGroups> {
    static GROUPS: std::sync::OnceLock<Option<HybridCoreGroups>> = std::sync::OnceLock::new();
    GROUPS
        .get_or_init(|| probe_hybrid_groups().filter(|groups| groups.is_hybrid))
        .as_ref()
}

fn probe_hybrid_groups() -> Option<HybridCoreGroups> {
    // Primary source: per-logical-processor CPU sets — they carry the
    // EfficiencyClass AND the IDs SetProcessDefaultCpuSets needs.
    if let Some(entries) = enumerate_cpu_sets() {
        return Some(group_cpu_sets(&entries));
    }
    // Fallback: per-core EfficiencyClass from the GLPI core walk.
    enumerate_core_classes().map(|cores| group_core_classes(&cores))
}

/// Enumerate the system CPU sets. `None` when the API is missing or fails.
fn enumerate_cpu_sets() -> Option<Vec<CpuSetEntry>> {
    use windows::Win32::System::SystemInformation::{
        CpuSetInformation, GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION,
    };

    let mut len: u32 = 0;
    // SAFETY: without a buffer the call only reports the size it needs.
    let _ = unsafe { GetSystemCpuSetInformation(None, 0, &mut len, None, None) };
    if len == 0 {
        return None;
    }
    let mut buf = super::win32::AlignedBuf::zeroed(len as usize);
    // SAFETY: at most `len` bytes are written, and the buffer has them.
    let filled = unsafe {
        GetSystemCpuSetInformation(Some(buf.as_mut_ptr().cast()), len, &mut len, None, None)
    };
    if !filled.as_bool() {
        return None;
    }

    // Walk the variable-length entries. Each starts with Size + Type; the
    // CpuSet union member is valid only for the CpuSetInformation type.
    // Bound the walk by the length the second call reported, not the
    // buffer's capacity: the kernel writes only `len` bytes. Clamp to the
    // buffer as defense in depth against a stale, larger report.
    let walk_len = (len as usize).min(buf.len());
    const HEADER: usize = 2 * size_of::<u32>();
    let mut entries = Vec::new();
    let mut offset = 0usize;
    while offset + HEADER <= walk_len {
        let Some(&[size, ty]) = buf.records::<u32>(offset, 2) else {
            break;
        };
        let size = size as usize;
        if size < HEADER || offset + size > walk_len {
            break; // safety against malformed data
        }
        if ty as i32 == CpuSetInformation.0 {
            // Read unaligned: entry sizes are not guaranteed to keep the
            // 8-byte alignment the struct's u64 field would need.
            if let Some(info) = super::win32::buffer::read_unaligned::<SYSTEM_CPU_SET_INFORMATION>(
                &buf.as_slice()[offset..offset + size],
            ) {
                // SAFETY: the union holds exactly one member (CpuSet), so
                // this read is always the active one; its fields are only
                // interpreted for the CpuSetInformation type checked above.
                let cpu_set = unsafe { info.Anonymous.CpuSet };
                entries.push(CpuSetEntry {
                    id: cpu_set.Id,
                    group: cpu_set.Group,
                    logical_processor_index: cpu_set.LogicalProcessorIndex,
                    efficiency_class: cpu_set.EfficiencyClass,
                });
            }
        }
        offset += size;
    }
    Some(entries)
}

/// Enumerate per-core `(EfficiencyClass, lp_count, mask_bits)` facts via
/// `GetLogicalProcessorInformationEx(RelationProcessorCore)`. `None` when
/// the walk fails. Only a core whose single group is group 0 contributes
/// mask bits; every core contributes its first group's LP count so an
/// incomplete mask stays detectable at the use site.
fn enumerate_core_classes() -> Option<Vec<(u8, u32, u64)>> {
    use windows::Win32::System::SystemInformation::{
        GetLogicalProcessorInformationEx, PROCESSOR_RELATIONSHIP, RelationProcessorCore,
    };

    let mut len: u32 = 0;
    // SAFETY: without a buffer the call only reports the size it needs.
    let _ = unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut len) };
    if len == 0 {
        return None;
    }
    let mut buf = super::win32::AlignedBuf::zeroed(len as usize);
    // SAFETY: at most `len` bytes are written, and the buffer has them.
    let filled = unsafe {
        GetLogicalProcessorInformationEx(
            RelationProcessorCore,
            Some(buf.as_mut_ptr().cast()),
            &mut len,
        )
    };
    if filled.is_err() {
        return None;
    }

    // Bound the walk by the length the second call reported, not the
    // buffer's capacity: the kernel writes only `len` bytes. Clamp to the
    // buffer as defense in depth against a stale, larger report.
    let walk_len = (len as usize).min(buf.len());
    const HEADER: usize = 2 * size_of::<u32>();
    let mut cores = Vec::new();
    let mut offset = 0usize;
    while offset + HEADER <= walk_len {
        let Some(&[_, size]) = buf.records::<u32>(offset, 2) else {
            break;
        };
        let size = size as usize;
        if size < HEADER || offset + size > walk_len {
            break; // safety against malformed data
        }
        // Read unaligned for the same reason as the CPU set walk.
        if let Some(core) = super::win32::buffer::read_unaligned::<PROCESSOR_RELATIONSHIP>(
            &buf.as_slice()[offset + HEADER..offset + size],
        ) {
            let first_group = core.GroupMask[0];
            let lp_count = first_group.Mask.count_ones();
            let mask_bits = if core.GroupCount == 1 && first_group.Group == 0 {
                first_group.Mask as u64
            } else {
                0
            };
            cores.push((core.EfficiencyClass, lp_count, mask_bits));
        }
        offset += size;
    }
    Some(cores)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ryzen 7 5700X: 8 SMT cores, each with 32 KB L1d + 32 KB L1i + 512 KB
    /// L2 shared by its two threads, and one 32 MB L3 shared by all 16.
    /// Task Manager shows 512 KB / 4.0 MB / 32.0 MB.
    #[test]
    fn shared_caches_count_once_at_full_size() {
        let mut out = CpuStatic::default();
        for _core in 0..8 {
            add_cache(&mut out, 1, 32 * 1024);
            add_cache(&mut out, 1, 32 * 1024);
            add_cache(&mut out, 2, 512 * 1024);
        }
        add_cache(&mut out, 3, 32 * 1024 * 1024);
        assert_eq!(out.l1_kb_total, 512);
        assert_eq!(out.l2_kb_total, 4096);
        assert_eq!(out.l3_kb_total, 32 * 1024);
    }

    /// Live: the kernel topology walk yields caches, and the virtualization
    /// row is always one of the two states the UI translates.
    #[test]
    fn live_topology_reports_caches_and_a_virtualization_state() {
        let mut out = CpuStatic::default();
        collect_topology(&mut out);
        assert!(out.physical_cores > 0);
        assert!(out.l1_kb_total > 0 && out.l2_kb_total > 0);
        assert!(matches!(virtualization_state(), "Enabled" | "Disabled"));
    }

    #[test]
    fn smbios_type4_current_speed_is_preferred() {
        let mut rec = vec![0u8; 0x18];
        rec[0] = 4;
        rec[1] = 0x18;
        rec[0x14..0x16].copy_from_slice(&5200u16.to_le_bytes());
        rec[0x16..0x18].copy_from_slice(&3400u16.to_le_bytes());
        rec.extend_from_slice(&[0, 0]);
        assert_eq!(base_mhz_from_smbios_table(&rec), 3400.0);
    }

    #[test]
    fn smbios_type4_falls_back_to_max_speed() {
        let mut rec = vec![0u8; 0x18];
        rec[0] = 4;
        rec[1] = 0x18;
        rec[0x14..0x16].copy_from_slice(&4200u16.to_le_bytes());
        rec.extend_from_slice(&[0, 0]);
        assert_eq!(base_mhz_from_smbios_table(&rec), 4200.0);
    }

    // ------------------------------------------------- hybrid core grouping

    /// Simulated CPU set entries: `id`, group, LP index, EfficiencyClass.
    fn cpu_set(id: u32, group: u16, lp: u8, class: u8) -> CpuSetEntry {
        CpuSetEntry {
            id,
            group,
            logical_processor_index: lp,
            efficiency_class: class,
        }
    }

    #[test]
    fn uniform_cpu_is_not_hybrid() {
        // One distinct EfficiencyClass, whatever its number: no choice to offer.
        let entries: Vec<_> = (0..8).map(|lp| cpu_set(lp, 0, lp as u8, 0)).collect();
        assert_eq!(
            performance_class(entries.iter().map(|e| e.efficiency_class)),
            None
        );
        assert_eq!(group_cpu_sets(&entries), HybridCoreGroups::default());
        assert!(!group_cpu_sets(&entries).is_hybrid);
    }

    #[test]
    fn empty_enumeration_is_not_hybrid() {
        assert_eq!(performance_class(std::iter::empty()), None);
        assert_eq!(group_cpu_sets(&[]), HybridCoreGroups::default());
    }

    /// Intel 12th-14th gen: E-cores report class 0, P-cores class 1. The
    /// grouping must follow the ENUMERATED classes, never a hardcoded
    /// 0=P/1=E assumption.
    #[test]
    fn intel_alder_lake_classes_group_by_highest() {
        // 8 P-cores with SMT (16 LPs, class 1) + 8 E-cores (8 LPs, class 0).
        let mut entries = Vec::new();
        for lp in 0..16u8 {
            entries.push(cpu_set(100 + lp as u32, 0, lp, 1));
        }
        for lp in 16..24u8 {
            entries.push(cpu_set(100 + lp as u32, 0, lp, 0));
        }
        let groups = group_cpu_sets(&entries);
        assert!(groups.is_hybrid);
        assert_eq!(groups.p_core_count, 16);
        assert_eq!(groups.e_core_count, 8);
        assert_eq!(groups.p_core_mask, 0xFFFF);
        assert_eq!(groups.e_core_mask, 0xFF_0000);
        assert_eq!(groups.p_core_cpu_sets, (100..116).collect::<Vec<_>>());
        assert_eq!(groups.e_core_cpu_sets, (116..124).collect::<Vec<_>>());
        // Masks are complete: the affinity fallback may use them.
        assert_eq!(
            groups.p_core_mask.count_ones() as usize,
            groups.p_core_count
        );
        assert_eq!(
            groups.e_core_mask.count_ones() as usize,
            groups.e_core_count
        );
    }

    /// Meteor/Lunar Lake carry THREE classes (LP-E=0, E=1, P=2). Every class
    /// below the highest counts as Efficiency — a hardcoded two-class split
    /// would strand the LP-E cores.
    #[test]
    fn three_tier_classes_fold_lower_tiers_into_efficiency() {
        let entries = vec![
            cpu_set(1, 0, 0, 2),
            cpu_set(2, 0, 1, 2),
            cpu_set(3, 0, 2, 1),
            cpu_set(4, 0, 3, 1),
            cpu_set(5, 0, 4, 0),
            cpu_set(6, 0, 5, 0),
        ];
        assert_eq!(
            performance_class(entries.iter().map(|e| e.efficiency_class)),
            Some(2)
        );
        let groups = group_cpu_sets(&entries);
        assert!(groups.is_hybrid);
        assert_eq!(groups.p_core_count, 2);
        assert_eq!(groups.e_core_count, 4);
        assert_eq!(groups.p_core_cpu_sets, vec![1, 2]);
        assert_eq!(groups.e_core_cpu_sets, vec![3, 4, 5, 6]);
        assert_eq!(groups.p_core_mask, 0b11);
        assert_eq!(groups.e_core_mask, 0b111100);
    }

    /// Inverted numbering (P=0, E=1) must group identically: the highest
    /// class is always Performance, whatever the silicon chose to number it.
    #[test]
    fn inverted_class_numbering_still_groups_by_highest() {
        let entries = vec![
            cpu_set(1, 0, 0, 0),
            cpu_set(2, 0, 1, 0),
            cpu_set(3, 0, 2, 1),
            cpu_set(4, 0, 3, 1),
        ];
        let groups = group_cpu_sets(&entries);
        assert!(groups.is_hybrid);
        assert_eq!(groups.p_core_cpu_sets, vec![3, 4]);
        assert_eq!(groups.e_core_cpu_sets, vec![1, 2]);
    }

    /// Logical processors outside group 0 (or past bit 63) count toward the
    /// totals but leave the mask incomplete, so the affinity fallback refuses
    /// them instead of silently dropping cores.
    #[test]
    fn processors_outside_group_zero_leave_the_mask_incomplete() {
        let entries = vec![
            cpu_set(1, 0, 0, 1),
            cpu_set(2, 0, 1, 1),
            cpu_set(3, 1, 0, 1), // group 1: no u64 mask bit exists
            cpu_set(4, 0, 2, 0),
            cpu_set(5, 0, 3, 0),
        ];
        let groups = group_cpu_sets(&entries);
        assert!(groups.is_hybrid);
        assert_eq!(groups.p_core_count, 3);
        assert_eq!(groups.p_core_mask, 0b11);
        assert_ne!(
            groups.p_core_mask.count_ones() as usize,
            groups.p_core_count,
            "an incomplete mask must be detectable"
        );
        assert_eq!(
            groups.e_core_mask.count_ones() as usize,
            groups.e_core_count
        );
    }

    #[test]
    fn core_class_fallback_groups_the_same_way() {
        // (class, lp_count, mask_bits) as the RelationProcessorCore walk yields.
        let cores = vec![(1u8, 4u32, 0b1111u64), (0u8, 2u32, 0b110000u64)];
        let groups = group_core_classes(&cores);
        assert!(groups.is_hybrid);
        assert_eq!(groups.p_core_count, 4);
        assert_eq!(groups.e_core_count, 2);
        assert_eq!(groups.p_core_mask, 0b1111);
        assert_eq!(groups.e_core_mask, 0b110000);
        assert!(groups.p_core_cpu_sets.is_empty());
        assert!(groups.e_core_cpu_sets.is_empty());

        // A core outside group 0 counts its LPs but contributes no bits.
        let cores = vec![(1u8, 4u32, 0b1111u64), (0u8, 2u32, 0u64)];
        let groups = group_core_classes(&cores);
        assert_eq!(groups.e_core_count, 2);
        assert_eq!(groups.e_core_mask, 0);
        assert_ne!(
            groups.e_core_mask.count_ones() as usize,
            groups.e_core_count
        );

        // Uniform classes: not hybrid.
        assert_eq!(
            group_core_classes(&[(0u8, 8u32, 0xFFu64)]),
            HybridCoreGroups::default()
        );
    }

    /// Live: on a hybrid machine the probe finds both tiers with complete
    /// group-0 masks; on a uniform machine it reports none. Ignored because
    /// the outcome depends on the host CPU.
    #[test]
    #[ignore = "needs a hybrid (or uniform) host CPU to say anything"]
    fn live_hybrid_probe_matches_the_host() {
        let Some(groups) = hybrid_core_groups() else {
            // Uniform CPU (or enumeration failed): CpuStatic must agree.
            assert!(!CpuStatic::probe().is_hybrid);
            return;
        };
        assert!(groups.is_hybrid);
        assert!(groups.p_core_count > 0 && groups.e_core_count > 0);
        assert!(!groups.p_core_cpu_sets.is_empty());
        assert!(!groups.e_core_cpu_sets.is_empty());
        let static_ = CpuStatic::probe();
        assert!(static_.is_hybrid);
        assert_eq!(static_.p_core_count, groups.p_core_count);
        assert_eq!(static_.e_core_count, groups.e_core_count);
    }
}
