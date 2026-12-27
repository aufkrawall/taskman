//! Static RAM hardware facts via SMBIOS (Type 16 Memory Array + Type 17
//! Memory Device), read once through `GetSystemFirmwareTable(RSMB)`.
//!
//! This is what the original Task Manager shows on its Memory page: speed
//! (MT/s), slots used, form factor — plus manufacturer/part number and the
//! hardware-reserved amount (installed RAM minus what Windows can address).

use windows::Win32::System::SystemInformation::RSMB;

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
pub(super) fn smbios_table() -> Option<Vec<u8>> {
    let mut raw = super::win32::info::firmware_table(RSMB, 0)?;
    let (header, _) = raw.split_first_chunk::<8>()?;
    let length = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    let end = length.saturating_add(8).min(raw.len());
    raw.truncate(end);
    raw.drain(..8);
    Some(raw)
}
