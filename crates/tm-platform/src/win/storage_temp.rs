//! Driverless physical disk temperature, identity & S.M.A.R.T. health reader.
//!
//! Queries NVMe drives via `IOCTL_STORAGE_QUERY_PROPERTY`:
//! - `StorageDeviceProperty` (0): bus type / fallback model, serial, firmware
//!   (also used as a lightweight fingerprint to detect hot-swapped drives)
//! - `StorageAdapterProtocolSpecificProperty` (49), `NVMeDataTypeIdentify` (1):
//!   model, serial number, firmware revision, NVMe spec version
//! - `StorageAdapterProtocolSpecificProperty` (49), `NVMeDataTypeLogPage` (2),
//!   Health Information log page `0x02`: all 15 CrystalDiskInfo-style attributes
//!
//! Falls back to `StorageDeviceTemperatureProperty` (51) for SATA/AHCI/SCSI
//! drives that do not expose the NVMe health log.
//!
//! Opens `\\.\PhysicalDrive<n>` with `dwDesiredAccess = 0` first, falling back
//! to `GENERIC_READ` only on `ERROR_ACCESS_DENIED`.

use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tm_core::model::DiskSmartInfo;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED, GENERIC_READ,
    HANDLE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::core::PCWSTR;

const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
const STORAGE_DEVICE_PROPERTY: u32 = 0;
const STORAGE_ADAPTER_PROTOCOL_SPECIFIC_PROPERTY: u32 = 49;
const STORAGE_DEVICE_TEMPERATURE_PROPERTY: u32 = 51;
const PROPERTY_STANDARD_QUERY: u32 = 0;
const PROTOCOL_TYPE_NVME: u32 = 3;
const NVME_DATA_TYPE_IDENTIFY: u32 = 1;
const NVME_DATA_TYPE_LOG_PAGE: u32 = 2;
const NVME_IDENTIFY_CONTROLLER_CNS: u32 = 1;
const NVME_LOG_PAGE_HEALTH_INFO: u32 = 0x02;

/// How long to reuse a SMART/temperature reading (or non-fatal miss) per disk.
const REFRESH_INTERVAL: Duration = Duration::from_secs(5);
/// Backoff after `ERROR_ACCESS_DENIED` or `ERROR_NOT_SUPPORTED` so unelevated
/// or unsupported drives incur minimal overhead, while still expiring so a
/// newly swapped drive on the same disk number is picked up automatically.
const RETRY_BACKOFF: Duration = Duration::from_secs(60);

#[repr(C)]
struct StoragePropertyQuery {
    property_id: u32,
    query_type: u32,
    additional_parameters: [u8; 1],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct StorageTemperatureInfo {
    index: u16,
    temperature: i16,
    over_threshold: i16,
    under_threshold: i16,
    over_threshold_changeable: u8,
    under_threshold_changeable: u8,
    event_generated: u8,
    reserved0: u8,
    reserved1: u32,
}

#[repr(C)]
struct StorageTemperatureDataDescriptorHeader {
    version: u32,
    size: u32,
    critical_temperature: i16,
    warning_temperature: i16,
    info_count: u16,
    reserved0: [u8; 2],
    reserved1: [u32; 2],
}

/// Lightweight fingerprint from `StorageDeviceProperty` used to detect when a
/// removable/external drive has been replaced at the same `PhysicalDrive<n>`.
#[derive(Clone, Default, PartialEq, Eq)]
struct DriveFingerprint {
    model: String,
    serial: String,
    firmware: String,
    bus_type: u8,
}

#[derive(Clone, Default)]
struct DriveIdentity {
    fingerprint: DriveFingerprint,
    model: String,
    serial: String,
    firmware: String,
    interface_name: String,
    standard: String,
}

/// Combined result returned to the sampler so `model` is always preserved even
/// when a drive exposes no temperature or health counters (e.g. SATA/USB).
#[derive(Clone, Default)]
pub struct DiskProbeResult {
    pub model: String,
    pub smart: Option<Box<DiskSmartInfo>>,
}

enum CacheEntry {
    Info {
        identity: Option<DriveIdentity>,
        value: DiskProbeResult,
        next_probe: Instant,
    },
    Unsupported {
        fingerprint: Option<DriveFingerprint>,
        model: String,
        next_probe: Instant,
    },
}

static CACHE: Mutex<Option<HashMap<u32, CacheEntry>>> = Mutex::new(None);

/// Query drive identity, temperature, and S.M.A.R.T. health attributes for
/// `\\.\PhysicalDrive<disk_number>`.
pub fn read_disk_smart(disk_number: u32) -> DiskProbeResult {
    let now = Instant::now();
    let (cached_identity, cached_fp) = {
        let guard = tm_core::sync::lock(&CACHE);
        if let Some(map) = guard.as_ref()
            && let Some(entry) = map.get(&disk_number)
        {
            match entry {
                CacheEntry::Unsupported {
                    model, next_probe, ..
                } if now < *next_probe => {
                    return DiskProbeResult {
                        model: model.clone(),
                        smart: None,
                    };
                }
                CacheEntry::Unsupported { fingerprint, .. } => (None, fingerprint.clone()),
                CacheEntry::Info {
                    value, next_probe, ..
                } if now < *next_probe => return value.clone(),
                CacheEntry::Info { identity, .. } => {
                    let fp = identity.as_ref().map(|id| id.fingerprint.clone());
                    (identity.clone(), fp)
                }
            }
        } else {
            (None, None)
        }
    };

    let entry = probe_disk_smart(disk_number, now, cached_identity, cached_fp);
    let result = match &entry {
        CacheEntry::Info { value, .. } => value.clone(),
        CacheEntry::Unsupported { model, .. } => DiskProbeResult {
            model: model.clone(),
            smart: None,
        },
    };

    let mut guard = tm_core::sync::lock(&CACHE);
    guard
        .get_or_insert_with(HashMap::new)
        .insert(disk_number, entry);
    result
}

fn open_drive(path_ptr: *const u16, desired_access: u32) -> Result<HANDLE, u32> {
    unsafe {
        CreateFileW(
            PCWSTR::from_raw(path_ptr),
            desired_access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .map_err(|err| err.code().0 as u32 & 0xFFFF)
}

fn probe_disk_smart(
    disk_number: u32,
    now: Instant,
    cached_identity: Option<DriveIdentity>,
    cached_fp: Option<DriveFingerprint>,
) -> CacheEntry {
    let path: Vec<u16> = format!(r"\\.\PhysicalDrive{disk_number}")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    let handle = match open_drive(path.as_ptr(), 0) {
        Ok(h) => h,
        Err(code) if code == ERROR_ACCESS_DENIED.0 => {
            match open_drive(path.as_ptr(), GENERIC_READ.0) {
                Ok(h) => h,
                Err(code2) => {
                    let backoff = if code2 == ERROR_ACCESS_DENIED.0 {
                        RETRY_BACKOFF
                    } else {
                        REFRESH_INTERVAL
                    };
                    return CacheEntry::Info {
                        identity: cached_identity,
                        value: DiskProbeResult::default(),
                        next_probe: now + backoff,
                    };
                }
            }
        }
        Err(_) => {
            return CacheEntry::Info {
                identity: cached_identity,
                value: DiskProbeResult::default(),
                next_probe: now + REFRESH_INTERVAL,
            };
        }
    };

    // Always check the cheap StorageDeviceProperty fingerprint so swapping a
    // USB/external drive on the same disk number invalidates stale cached
    // identity and resets any previous Unsupported backoff immediately.
    let current_fp = query_device_fingerprint(handle);
    let drive_changed = current_fp.is_some() && current_fp != cached_fp;
    let identity = if drive_changed {
        query_drive_identity(handle, current_fp.clone())
    } else {
        cached_identity.unwrap_or_else(|| query_drive_identity(handle, current_fp.clone()))
    };
    let model = identity.model.clone();

    // Prefer the full NVMe SMART/Health Information log (0x02).
    if let Ok(Some(mut smart)) = query_nvme_health_smart(handle) {
        let _ = unsafe { CloseHandle(handle) };
        apply_identity(&mut smart, &identity);
        return CacheEntry::Info {
            value: DiskProbeResult {
                model,
                smart: Some(Box::new(smart)),
            },
            identity: Some(identity),
            next_probe: now + REFRESH_INTERVAL,
        };
    }

    // Fallback for SATA/AHCI/SCSI drives: temperature + identity only.
    let std_res = query_standard_temperature(handle);
    let _ = unsafe { CloseHandle(handle) };
    match std_res {
        Ok(Some(t)) => {
            let mut smart = DiskSmartInfo {
                temperature_c: Some(t),
                ..Default::default()
            };
            apply_identity(&mut smart, &identity);
            CacheEntry::Info {
                value: DiskProbeResult {
                    model,
                    smart: Some(Box::new(smart)),
                },
                identity: Some(identity),
                next_probe: now + REFRESH_INTERVAL,
            }
        }
        Ok(None) => CacheEntry::Info {
            value: DiskProbeResult { model, smart: None },
            identity: Some(identity),
            next_probe: now + REFRESH_INTERVAL,
        },
        Err(code) if code == ERROR_INVALID_FUNCTION.0 || code == ERROR_NOT_SUPPORTED.0 => {
            CacheEntry::Unsupported {
                fingerprint: current_fp,
                model,
                next_probe: now + RETRY_BACKOFF,
            }
        }
        Err(_) => CacheEntry::Info {
            value: DiskProbeResult { model, smart: None },
            identity: Some(identity),
            next_probe: now + REFRESH_INTERVAL,
        },
    }
}

fn apply_identity(smart: &mut DiskSmartInfo, id: &DriveIdentity) {
    smart.model = id.model.clone();
    smart.serial = id.serial.clone();
    smart.firmware = id.firmware.clone();
    smart.interface_name = id.interface_name.clone();
    smart.standard = id.standard.clone();
}

fn bus_type_label(bus_type: u8) -> &'static str {
    match bus_type {
        1 => "SCSI",
        2 => "ATAPI",
        3 => "ATA",
        7 => "USB",
        8 => "RAID",
        10 => "SAS",
        11 => "SATA",
        17 => "NVM Express",
        _ => "",
    }
}

fn c_string_at(buf: &[u8], offset: u32) -> String {
    let off = offset as usize;
    if off == 0 || off >= buf.len() {
        return String::new();
    }
    let slice = &buf[off..];
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    String::from_utf8_lossy(&slice[..end]).trim().to_string()
}

fn query_device_fingerprint(handle: HANDLE) -> Option<DriveFingerprint> {
    let query = StoragePropertyQuery {
        property_id: STORAGE_DEVICE_PROPERTY,
        query_type: PROPERTY_STANDARD_QUERY,
        additional_parameters: [0],
    };
    let mut dev_buf = [0u8; 1024];
    let mut bytes_returned: u32 = 0;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some((&raw const query).cast::<c_void>()),
            size_of::<StoragePropertyQuery>() as u32,
            Some(dev_buf.as_mut_ptr().cast::<c_void>()),
            dev_buf.len() as u32,
            Some(&mut bytes_returned),
            None,
        )
    };
    if ok.is_err() || (bytes_returned as usize) < 32 {
        return None;
    }
    let desc = &dev_buf[..bytes_returned as usize];
    let vendor = c_string_at(
        desc,
        u32::from_ne_bytes([desc[12], desc[13], desc[14], desc[15]]),
    );
    let product = c_string_at(
        desc,
        u32::from_ne_bytes([desc[16], desc[17], desc[18], desc[19]]),
    );
    let firmware = c_string_at(
        desc,
        u32::from_ne_bytes([desc[20], desc[21], desc[22], desc[23]]),
    );
    let serial = c_string_at(
        desc,
        u32::from_ne_bytes([desc[24], desc[25], desc[26], desc[27]]),
    );
    let model = if vendor.is_empty() {
        product
    } else if product.is_empty() {
        vendor
    } else {
        format!("{vendor} {product}")
    };
    Some(DriveFingerprint {
        model,
        serial,
        firmware,
        bus_type: desc[28],
    })
}

fn query_drive_identity(handle: HANDLE, fingerprint: Option<DriveFingerprint>) -> DriveIdentity {
    let mut id = DriveIdentity::default();
    if let Some(fp) = fingerprint {
        id.model = fp.model.clone();
        id.serial = fp.serial.clone();
        id.firmware = fp.firmware.clone();
        id.interface_name = bus_type_label(fp.bus_type).to_string();
        id.fingerprint = fp;
    }

    // NVMe Identify Controller (49, Identify=1, CNS=1) gives exact NVMe
    // model, serial number, firmware revision, and specification version.
    const QUERY_HEADER_LEN: usize = 8;
    const PROTO_DATA_LEN: usize = 40;
    const IDENTIFY_LEN: usize = 4096;
    let mut id_buf = vec![0u8; QUERY_HEADER_LEN + PROTO_DATA_LEN + IDENTIFY_LEN];
    id_buf[0..4].copy_from_slice(&STORAGE_ADAPTER_PROTOCOL_SPECIFIC_PROPERTY.to_ne_bytes());
    id_buf[4..8].copy_from_slice(&PROPERTY_STANDARD_QUERY.to_ne_bytes());
    id_buf[8..12].copy_from_slice(&PROTOCOL_TYPE_NVME.to_ne_bytes());
    id_buf[12..16].copy_from_slice(&NVME_DATA_TYPE_IDENTIFY.to_ne_bytes());
    id_buf[16..20].copy_from_slice(&NVME_IDENTIFY_CONTROLLER_CNS.to_ne_bytes());
    id_buf[20..24].copy_from_slice(&0u32.to_ne_bytes());
    id_buf[24..28].copy_from_slice(&(PROTO_DATA_LEN as u32).to_ne_bytes());
    id_buf[28..32].copy_from_slice(&(IDENTIFY_LEN as u32).to_ne_bytes());

    let mut id_ret: u32 = 0;
    let id_ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(id_buf.as_ptr().cast::<c_void>()),
            id_buf.len() as u32,
            Some(id_buf.as_mut_ptr().cast::<c_void>()),
            id_buf.len() as u32,
            Some(&mut id_ret),
            None,
        )
    };
    let offset = QUERY_HEADER_LEN + PROTO_DATA_LEN;
    if id_ok.is_ok() && (id_ret as usize) >= offset + 84 {
        let data = &id_buf[offset..id_ret as usize];
        let sn = String::from_utf8_lossy(&data[4..24]).trim().to_string();
        let mn = String::from_utf8_lossy(&data[24..64]).trim().to_string();
        let fr = String::from_utf8_lossy(&data[64..72]).trim().to_string();
        if !sn.is_empty() {
            id.serial = sn;
        }
        if !mn.is_empty() {
            id.model = mn;
        }
        if !fr.is_empty() {
            id.firmware = fr;
        }
        if id.interface_name.is_empty() {
            id.interface_name = "NVM Express".to_string();
        }
        let ver = u32::from_le_bytes([data[80], data[81], data[82], data[83]]);
        let maj = (ver >> 16) & 0xFFFF;
        let min = (ver >> 8) & 0xFF;
        if maj > 0 {
            id.standard = format!("NVM Express {maj}.{min}");
        }
    }

    id
}

fn query_standard_temperature(handle: HANDLE) -> Result<Option<f32>, u32> {
    let query = StoragePropertyQuery {
        property_id: STORAGE_DEVICE_TEMPERATURE_PROPERTY,
        query_type: PROPERTY_STANDARD_QUERY,
        additional_parameters: [0],
    };
    let mut buffer = [0u8; 512];
    let mut bytes_returned: u32 = 0;

    unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some((&raw const query).cast::<c_void>()),
            size_of::<StoragePropertyQuery>() as u32,
            Some(buffer.as_mut_ptr().cast::<c_void>()),
            buffer.len() as u32,
            Some(&mut bytes_returned),
            None,
        )
    }
    .map(|()| parse_temperature_descriptor(&buffer[..bytes_returned as usize]))
    .map_err(|err| err.code().0 as u32 & 0xFFFF)
}

fn query_nvme_health_smart(handle: HANDLE) -> Result<Option<DiskSmartInfo>, u32> {
    const QUERY_HEADER_LEN: usize = 8;
    const PROTO_DATA_LEN: usize = 40;
    const LOG_LEN: usize = 512;
    let mut buf = [0u8; QUERY_HEADER_LEN + PROTO_DATA_LEN + LOG_LEN];

    buf[0..4].copy_from_slice(&STORAGE_ADAPTER_PROTOCOL_SPECIFIC_PROPERTY.to_ne_bytes());
    buf[4..8].copy_from_slice(&PROPERTY_STANDARD_QUERY.to_ne_bytes());
    buf[8..12].copy_from_slice(&PROTOCOL_TYPE_NVME.to_ne_bytes());
    buf[12..16].copy_from_slice(&NVME_DATA_TYPE_LOG_PAGE.to_ne_bytes());
    buf[16..20].copy_from_slice(&NVME_LOG_PAGE_HEALTH_INFO.to_ne_bytes());
    buf[20..24].copy_from_slice(&0u32.to_ne_bytes());
    buf[24..28].copy_from_slice(&(PROTO_DATA_LEN as u32).to_ne_bytes());
    buf[28..32].copy_from_slice(&(LOG_LEN as u32).to_ne_bytes());

    let mut bytes_returned: u32 = 0;
    unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(buf.as_ptr().cast::<c_void>()),
            buf.len() as u32,
            Some(buf.as_mut_ptr().cast::<c_void>()),
            buf.len() as u32,
            Some(&mut bytes_returned),
            None,
        )
    }
    .map(|()| {
        let len = bytes_returned as usize;
        let offset = QUERY_HEADER_LEN + PROTO_DATA_LEN;
        if len >= offset + 192 {
            parse_nvme_health_log(&buf[offset..len])
        } else {
            None
        }
    })
    .map_err(|err| err.code().0 as u32 & 0xFFFF)
}

/// Read the lower 64 bits of a 128-bit little-endian NVMe health counter.
fn read_le_u128_sat_u64(log: &[u8], offset: usize) -> Option<u64> {
    let bytes: [u8; 16] = log.get(offset..offset + 16)?.try_into().ok()?;
    let val = u128::from_le_bytes(bytes);
    Some(u64::try_from(val).unwrap_or(u64::MAX))
}

/// Parse an NVMe SMART/Health Information log page (0x02, 512 bytes).
fn parse_nvme_health_log(log: &[u8]) -> Option<DiskSmartInfo> {
    if log.len() < 192 {
        return None;
    }
    let critical_warning = log[0];
    let temp_k = u16::from_le_bytes([log[1], log[2]]);
    let temperature_k = (temp_k > 0).then_some(temp_k);
    let temperature_c = temperature_k
        .map(|k| k as i32 - 273)
        .filter(|c| (-20..=120).contains(c))
        .map(|c| c as f32);

    let available_spare_pct = (log[3] <= 100).then_some(log[3]);
    let available_spare_threshold_pct = (log[4] <= 100).then_some(log[4]);
    let percentage_used = Some(log[5]);
    let health_pct = Some(100u8.saturating_sub(log[5]));

    // NVMe spec: 1 data unit = 1000 * 512-byte sectors = 512,000 bytes.
    const DATA_UNIT_BYTES: u64 = 512_000;
    let data_units_read = read_le_u128_sat_u64(log, 32);
    let data_units_written = read_le_u128_sat_u64(log, 48);
    let total_host_read_bytes = data_units_read.map(|u| u.saturating_mul(DATA_UNIT_BYTES));
    let total_host_written_bytes = data_units_written.map(|u| u.saturating_mul(DATA_UNIT_BYTES));
    let host_read_commands = read_le_u128_sat_u64(log, 64);
    let host_write_commands = read_le_u128_sat_u64(log, 80);
    let controller_busy_minutes = read_le_u128_sat_u64(log, 96);
    let power_cycles = read_le_u128_sat_u64(log, 112);
    let power_on_hours = read_le_u128_sat_u64(log, 128);
    let unsafe_shutdowns = read_le_u128_sat_u64(log, 144);
    let media_errors = read_le_u128_sat_u64(log, 160);
    let error_log_entries = read_le_u128_sat_u64(log, 176);

    Some(DiskSmartInfo {
        health_pct,
        critical_warning,
        available_spare_pct,
        available_spare_threshold_pct,
        percentage_used,
        temperature_c,
        temperature_k,
        data_units_read,
        data_units_written,
        total_host_read_bytes,
        total_host_written_bytes,
        host_read_commands,
        host_write_commands,
        controller_busy_minutes,
        power_cycles,
        power_on_hours,
        unsafe_shutdowns,
        media_errors,
        error_log_entries,
        ..Default::default()
    })
}

/// Extract the first sane temperature reading (°C) from a raw
/// `STORAGE_TEMPERATURE_DATA_DESCRIPTOR` buffer.
fn parse_temperature_descriptor(bytes: &[u8]) -> Option<f32> {
    let header_size = size_of::<StorageTemperatureDataDescriptorHeader>();
    let info_size = size_of::<StorageTemperatureInfo>();
    if bytes.len() < header_size + info_size {
        return None;
    }
    let info_count = u16::from_ne_bytes([bytes[12], bytes[13]]) as usize;
    let max_entries = (bytes.len() - header_size) / info_size;
    let count = info_count.min(max_entries);

    for i in 0..count {
        let offset = header_size + i * info_size;
        let temp_i16 = i16::from_ne_bytes([bytes[offset + 2], bytes[offset + 3]]);
        if (-20..=120).contains(&temp_i16) && temp_i16 != 0 {
            return Some(temp_i16 as f32);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_descriptor(temps: &[i16]) -> Vec<u8> {
        let header_size = size_of::<StorageTemperatureDataDescriptorHeader>();
        let info_size = size_of::<StorageTemperatureInfo>();
        let mut buf = vec![0u8; header_size + temps.len() * info_size];
        buf[12..14].copy_from_slice(&(temps.len() as u16).to_ne_bytes());
        for (i, &temp) in temps.iter().enumerate() {
            let offset = header_size + i * info_size;
            buf[offset + 2..offset + 4].copy_from_slice(&temp.to_ne_bytes());
        }
        buf
    }

    #[test]
    fn parses_valid_temperature_descriptor() {
        let buf = build_descriptor(&[42, 45]);
        assert_eq!(parse_temperature_descriptor(&buf), Some(42.0));
    }

    #[test]
    fn skips_zero_and_sentinel_temperatures() {
        let buf = build_descriptor(&[0, 300, -100, 38]);
        assert_eq!(parse_temperature_descriptor(&buf), Some(38.0));
    }

    #[test]
    fn rejects_truncated_descriptor() {
        assert_eq!(parse_temperature_descriptor(&[0u8; 16]), None);
    }

    #[test]
    fn parses_full_nvme_health_log_with_all_15_attrs() {
        let mut log = [0u8; 512];
        log[0] = 0x00;
        log[1..3].copy_from_slice(&0x013Eu16.to_le_bytes()); // 318 K = 45 C
        log[3] = 0x64;
        log[4] = 0x0A;
        log[5] = 0x06;
        log[32..48].copy_from_slice(&(0x4A0_72D0u128).to_le_bytes());
        log[48..64].copy_from_slice(&(0x3ED_65D82u128).to_le_bytes());
        log[64..80].copy_from_slice(&(0x2514_CA73u128).to_le_bytes());
        log[80..96].copy_from_slice(&(0x18D3_729Au128).to_le_bytes());
        log[96..112].copy_from_slice(&(0x118Eu128).to_le_bytes());
        log[112..128].copy_from_slice(&(0x307Du128).to_le_bytes());
        log[128..144].copy_from_slice(&(0x3BF6u128).to_le_bytes());
        log[144..160].copy_from_slice(&(0x56u128).to_le_bytes());
        log[160..176].copy_from_slice(&0u128.to_le_bytes());
        log[176..192].copy_from_slice(&(0x586Fu128).to_le_bytes());

        let smart = parse_nvme_health_log(&log).unwrap();
        assert_eq!(smart.health_pct, Some(94));
        assert_eq!(smart.temperature_k, Some(318));
        assert_eq!(smart.temperature_c, Some(45.0));
        assert_eq!(smart.host_read_commands, Some(0x2514_CA73));
        assert_eq!(smart.host_write_commands, Some(0x18D3_729A));
        assert_eq!(smart.controller_busy_minutes, Some(0x118E));
        assert_eq!(smart.power_on_hours, Some(15350));
        assert_eq!(smart.nvme_attributes().len(), 15);
        assert!(parse_nvme_health_log(&[0u8; 64]).is_none());
    }
}
