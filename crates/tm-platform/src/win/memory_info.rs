//! Static RAM hardware facts via SMBIOS (Type 16 Memory Array + Type 17
//! Memory Device), read once through `GetSystemFirmwareTable(RSMB)`.
//!
//! This is what the original Task Manager shows on its Memory page: speed
//! (MT/s), slots used, form factor — plus manufacturer/part number and the
//! hardware-reserved amount (installed RAM minus what Windows can address).

use windows::Win32::System::SystemInformation::{GetSystemFirmwareTable, RSMB};

pub use crate::smbios::{RamStatic, ram_static_from_table};

/// Probe once at startup; never changes while the machine runs.
pub fn probe() -> RamStatic {
    let Some(table) = smbios_table() else {
        return RamStatic::default();
    };
    ram_static_from_table(&table)
}

/// Fetch the raw SMBIOS entry table ("RSMB" firmware table provider).
/// Layout: UsedCallingMethod(1) VersionMajor(1) VersionMinor(1)
/// DmiRevision(1) Length(4) then the SMBIOS structure table.
fn smbios_table() -> Option<Vec<u8>> {
    unsafe {
        let size = GetSystemFirmwareTable(RSMB, 0, None);
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        let written = GetSystemFirmwareTable(RSMB, 0, Some(&mut buf)) as usize;
        if written < 8 {
            return None;
        }
        let table_len = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]) as usize;
        let end = (8 + table_len).min(written);
        Some(buf[8..end].to_vec())
    }
}
