//! Per-adapter network facts: byte counters ([`traffic`]), and hardware
//! description, negotiated link speed, oper status and unicast addresses
//! ([`adapters`]).
//!
//! Sources: `GetIfTable2` for the counters and `GetAdaptersAddresses` for the
//! rest. Both know an adapter by its friendly name, which joins them. None of
//! it is consent-gated.
//!
//! Wi-Fi connection details (SSID, signal strength) live in [`wifi_details`]
//! instead of this walk. Since the Windows 11 Wi-Fi/location privacy
//! changes they are precise-location data obtained through
//! `WlanQueryInterface`, which Windows gates behind a one-time location
//! consent prompt. Keeping that call out of the routine metadata walk is
//! what makes "never touch location without an explicit opt-in" auditable
//! at a glance: [`wifi_details`] is the only caller of the gated API.

use std::{
    collections::HashMap,
    net::{Ipv4Addr, Ipv6Addr},
};

use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS};
use windows::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
    GetAdaptersAddresses, GetIfTable2, IP_ADAPTER_ADDRESSES_LH, IP_ADAPTER_UNICAST_ADDRESS_LH,
    MIB_IF_ROW2, MIB_IF_TABLE2,
};
use windows::Win32::NetworkManagement::Ndis::{IfOperStatusUp, MediaConnectStateDisconnected};
use windows::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6,
};

use super::win32::buffer::{AlignedBuf, pod};

pod! {
    IP_ADAPTER_ADDRESSES_LH,
    IP_ADAPTER_UNICAST_ADDRESS_LH,
    SOCKADDR_IN,
    SOCKADDR_IN6,
}

#[derive(Debug, Clone, Default)]
pub struct AdapterInfo {
    /// Hardware/model description, e.g. "Intel(R) Wi-Fi 6 AX201 160MHz".
    pub desc: String,
    /// Negotiated link speed in bits/s (0 = unknown/down).
    pub link_bps: u64,
    pub oper_up: bool,
    /// Join key for [`WifiDetails::by_guid`]: the WLAN interface GUID in
    /// [`interface_guid_key`] form (lowercase, without braces).
    pub interface_guid: String,
    pub ipv4: Option<String>,
    pub ipv6: Option<String>,
}

/// Connection facts of one wireless interface.
#[derive(Debug, Clone)]
pub struct WifiInfo {
    pub ssid: String,
    pub signal_quality_pct: u32,
}

/// Result of one [`wifi_details`] collection.
#[derive(Debug, Clone, Default)]
pub struct WifiDetails {
    /// Per-interface facts keyed by [`AdapterInfo::interface_guid`].
    pub by_guid: HashMap<String, WifiInfo>,
    /// True when Windows refused the query with `ERROR_ACCESS_DENIED`:
    /// precise-location consent is missing or was declined. The FIRST
    /// refusal is what makes Windows show its one-time location permission
    /// prompt, so callers must never retry this eagerly.
    pub access_denied: bool,
}

/// Bytes one adapter has moved since it came up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterTraffic {
    /// Friendly name, the key of [`adapters`].
    pub name: String,
    pub received: u64,
    pub sent: u64,
}

/// The byte counters of every connected hardware adapter, sorted by name.
/// `None` if Windows refuses the table.
///
/// One `GetIfTable2` call. `sysinfo::Networks` reads the same table, but each of
/// its refreshes also walks the addresses of all adapters, and that was more than a
/// quarter of a sampling tick for something nobody read.
pub fn traffic() -> Option<Vec<AdapterTraffic>> {
    let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
    // SAFETY: on success `table` points to `NumEntries` rows until
    // `FreeMibTable`. The header declares an array of one row, so the pointer
    // is formed without a reference: one through `[MIB_IF_ROW2; 1]` would be
    // valid for that row only.
    unsafe {
        if GetIfTable2(&mut table) != ERROR_SUCCESS || table.is_null() {
            return None;
        }
        let first = (&raw const (*table).Table).cast::<MIB_IF_ROW2>();
        let rows = std::slice::from_raw_parts(first, (*table).NumEntries as usize);
        let out = hardware_traffic(rows);
        FreeMibTable(table.cast());
        Some(out)
    }
}

/// The table lists each adapter again for every filter driver stacked on it. These
/// copies share all of the interface GUID except its first field, so a GUID that
/// occurs more than once belongs to software. This is sysinfo's rule, kept so that
/// the same adapters appear as before.
fn hardware_traffic(rows: &[MIB_IF_ROW2]) -> Vec<AdapterTraffic> {
    let family = |row: &MIB_IF_ROW2| {
        let guid = row.InterfaceGuid;
        (guid.data2, guid.data3, guid.data4)
    };
    let connected: Vec<&MIB_IF_ROW2> = rows
        .iter()
        .filter(|row| {
            (row.TransmitLinkSpeed != 0 || row.ReceiveLinkSpeed != 0)
                && row.MediaConnectState != MediaConnectStateDisconnected
                && row.PhysicalAddressLength != 0
        })
        .collect();
    let mut members: HashMap<_, u32> = HashMap::new();
    for row in &connected {
        *members.entry(family(row)).or_default() += 1;
    }
    let mut out: Vec<AdapterTraffic> = connected
        .into_iter()
        .filter(|row| members[&family(row)] == 1)
        .map(|row| {
            let len = row.Alias.iter().position(|&c| c == 0);
            AdapterTraffic {
                name: String::from_utf16_lossy(&row.Alias[..len.unwrap_or(row.Alias.len())]),
                received: row.InOctets,
                sent: row.OutOctets,
            }
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// FriendlyName → adapter facts. One `GetAdaptersAddresses` call. The
/// sampler caches this metadata because address discovery does not belong
/// on every tick.
pub fn adapters() -> HashMap<String, AdapterInfo> {
    let Some(buf) = adapter_addresses() else {
        return HashMap::new();
    };

    let mut out = HashMap::new();
    let mut next = buf.record::<IP_ADAPTER_ADDRESSES_LH>(0);
    while let Some(adapter) = next {
        next = buf.follow(adapter.Next);
        let Some(name) = buf.text(adapter.FriendlyName) else {
            continue;
        };
        let desc = buf.text(adapter.Description).unwrap_or_default();
        let oper_up = adapter.OperStatus == IfOperStatusUp;
        let link_bps = link_speed_bps(adapter.TransmitLinkSpeed, adapter.ReceiveLinkSpeed);
        // `AdapterName` is the interface GUID ("{...}"), the identity WLAN
        // reports as `InterfaceGuid`; it is the join key for `wifi_details`.
        // (`NetworkGuid` names the connected network profile instead, so
        // joining on it never matched and the SSID and signal rows never
        // appeared.)
        let interface_guid = buf
            .ansi_text(adapter.AdapterName)
            .map(|guid| interface_guid_key(&guid))
            .unwrap_or_default();
        let (ipv4, ipv6) = preferred_unicast_addresses(&buf, adapter.FirstUnicastAddress);
        out.insert(
            name,
            AdapterInfo {
                desc,
                link_bps,
                oper_up,
                interface_guid,
                ipv4,
                ipv6,
            },
        );
    }
    out
}

/// NDIS reports an unknown link speed as all-ones (`NDIS_LINK_SPEED_UNKNOWN`).
/// Virtual adapters that are up but have no physical link (Wi-Fi Direct,
/// some VPN miniports) report exactly that.
const LINK_SPEED_UNKNOWN: u64 = u64::MAX;

/// Negotiated link speed in bits/s, 0 when unknown.
///
/// Prefers the transmit speed and falls back to receive for odd drivers. The
/// all-ones sentinel must not pass as a measurement: it rendered as an
/// 18-million-Tbit/s link and divided every utilization figure to zero.
fn link_speed_bps(transmit: u64, receive: u64) -> u64 {
    [transmit, receive]
        .into_iter()
        .find(|speed| *speed != 0 && *speed != LINK_SPEED_UNKNOWN)
        .unwrap_or(0)
}

/// Join key for an interface GUID: lowercase, without braces. Accepts both
/// the `AdapterName` form ("{6B29FC40-...}") and the debug form of a `GUID`.
fn interface_guid_key(guid: &str) -> String {
    guid.trim_matches(['{', '}']).to_ascii_lowercase()
}

/// SSID and signal quality per wireless interface, keyed by
/// [`AdapterInfo::interface_guid`].
///
/// PRIVACY — this is the ONLY function in the program that touches a
/// Windows location-gated API. Since the Windows 11 Wi-Fi/location privacy
/// changes, `WlanQueryInterface(wlan_intf_opcode_current_connection)`
/// requires precise-location consent: the first unconsented call triggers
/// the one-time system location permission prompt, and every call registers
/// in the "location in use" tray activity and recent-activity list. Callers
/// MUST gate this behind the user's explicit opt-in
/// (`TelemetryDemand::WIFI_DETAILS`, derived from `Settings.wifi_details`)
/// and throttle it — see `sampler::collect_wifi`. There is no consent-free
/// alternative: Windows withholds SSID and signal from every API, including
/// the WinRT `GetConnectedSsid`/`GetSignalBars` routes, without location
/// consent.
pub fn wifi_details() -> WifiDetails {
    use windows::Win32::NetworkManagement::WiFi::{
        WLAN_CONNECTION_ATTRIBUTES, WLAN_INTERFACE_INFO, WLAN_INTERFACE_INFO_LIST, WlanCloseHandle,
        WlanEnumInterfaces, WlanFreeMemory, WlanOpenHandle, WlanQueryInterface,
        wlan_intf_opcode_current_connection,
    };

    // SAFETY: every call gets live outputs. `list` and `data` are used only
    // after success, until each is freed once with `WlanFreeMemory`. The list
    // header declares an array of one entry, so the pointer to the entries is
    // formed without a reference to that array.
    unsafe {
        let mut handle = Default::default();
        let mut negotiated = 0u32;
        if WlanOpenHandle(2, None, &mut negotiated, &mut handle) != 0 {
            return WifiDetails::default();
        }
        let mut out = WifiDetails::default();
        let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        if WlanEnumInterfaces(handle, None, &mut list) == 0 && !list.is_null() {
            let first = (&raw const (*list).InterfaceInfo).cast::<WLAN_INTERFACE_INFO>();
            let items = std::slice::from_raw_parts(first, (*list).dwNumberOfItems as usize);
            for item in items {
                let mut size = 0u32;
                let mut data: *mut core::ffi::c_void = std::ptr::null_mut();
                let ret = WlanQueryInterface(
                    handle,
                    &item.InterfaceGuid,
                    wlan_intf_opcode_current_connection,
                    None,
                    &mut size,
                    &mut data,
                    None,
                );
                if ret == 0 && !data.is_null() {
                    let attrs = &*(data as *const WLAN_CONNECTION_ATTRIBUTES);
                    // wlan_interface_state_connected == 1
                    if attrs.isState.0 == 1 {
                        let ssid = &attrs.wlanAssociationAttributes.dot11Ssid;
                        if ssid.uSSIDLength > 0 {
                            let bytes = &ssid.ucSSID[..(ssid.uSSIDLength as usize).min(32)];
                            out.by_guid.insert(
                                interface_guid_key(&format!("{:?}", item.InterfaceGuid)),
                                WifiInfo {
                                    ssid: String::from_utf8_lossy(bytes).into_owned(),
                                    signal_quality_pct: attrs
                                        .wlanAssociationAttributes
                                        .wlanSignalQuality
                                        .min(100),
                                },
                            );
                        }
                    }
                    WlanFreeMemory(data);
                } else if ret == ERROR_ACCESS_DENIED.0 {
                    out.access_denied = true;
                }
            }
            WlanFreeMemory(list as *const _ as *mut _);
        }
        let _ = WlanCloseHandle(handle, None);
        out
    }
}

fn preferred_unicast_addresses(
    buf: &AlignedBuf,
    first: *const IP_ADAPTER_UNICAST_ADDRESS_LH,
) -> (Option<String>, Option<String>) {
    let mut ipv4 = None;
    let mut ipv4_fallback = None;
    let mut ipv6 = None;
    let mut ipv6_fallback = None;

    let mut next = buf.follow(first);
    while let Some(address) = next {
        next = buf.follow(address.Next.cast_const());
        let socket = address.Address.lpSockaddr.cast_const();
        let socket_len = usize::try_from(address.Address.iSockaddrLength).unwrap_or(0);
        // Both families start with the family number, so the IPv4 form (the
        // shorter one) can tell them apart.
        let Some(v4) = buf
            .follow(socket.cast::<SOCKADDR_IN>())
            .filter(|_| socket_len >= size_of::<SOCKADDR_IN>())
        else {
            continue;
        };
        if v4.sin_family == AF_INET {
            // SAFETY: every member of this union is four address bytes.
            let octets = unsafe { v4.sin_addr.S_un.S_un_b };
            let candidate = Ipv4Addr::new(octets.s_b1, octets.s_b2, octets.s_b3, octets.s_b4);
            if !candidate.is_unspecified() && !candidate.is_loopback() {
                if candidate.is_link_local() {
                    ipv4_fallback.get_or_insert(candidate);
                } else {
                    ipv4.get_or_insert(candidate);
                }
            }
        } else if v4.sin_family == AF_INET6
            && socket_len >= size_of::<SOCKADDR_IN6>()
            && let Some(v6) = buf.follow(socket.cast::<SOCKADDR_IN6>())
        {
            // SAFETY: every member of this union is sixteen address bytes.
            let candidate = Ipv6Addr::from(unsafe { v6.sin6_addr.u.Byte });
            if !candidate.is_unspecified() && !candidate.is_loopback() {
                if candidate.is_unicast_link_local() {
                    ipv6_fallback.get_or_insert(candidate);
                } else {
                    ipv6.get_or_insert(candidate);
                }
            }
        }
    }

    (
        ipv4.or(ipv4_fallback).map(|address| address.to_string()),
        ipv6.or(ipv6_fallback).map(|address| address.to_string()),
    )
}

/// One `GetAdaptersAddresses` call including unicast-address metadata.
fn adapter_addresses() -> Option<AlignedBuf> {
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size: u32 = 15 * 1024;
    loop {
        let mut buf = AlignedBuf::zeroed(size as usize);
        // SAFETY: `size` is the length of the buffer behind the pointer.
        let ret = unsafe {
            GetAdaptersAddresses(
                AF_UNSPEC.0 as u32,
                flags,
                None,
                Some(buf.as_mut_ptr() as *mut _),
                &mut size,
            )
        };
        if ret == ERROR_SUCCESS.0 {
            return Some(buf);
        }
        if ret != ERROR_BUFFER_OVERFLOW.0 || size == 0 {
            return None;
        }
        // Buffer too small: loop retries with the size reported above.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The WLAN interface GUID and the adapter's `AdapterName` must meet on
    /// one key, whatever braces and case either side uses.
    #[test]
    fn wlan_and_adapter_guids_share_a_key() {
        let guid = windows::core::GUID::from_u128(0x6b29fc40_ca47_1067_b31d_00dd010662da);
        assert_eq!(
            interface_guid_key(&format!("{guid:?}")),
            interface_guid_key("{6B29FC40-CA47-1067-B31D-00DD010662DA}")
        );
    }

    /// The same adapters with the same counters as `sysinfo::Networks`, which
    /// supplied them before.
    #[test]
    fn traffic_lists_the_adapters_sysinfo_lists() {
        let before = traffic().expect("GetIfTable2");
        let networks = sysinfo::Networks::new_with_refreshed_list().expect("sysinfo");
        let after = traffic().expect("GetIfTable2");
        let mut names: Vec<String> = networks
            .keys()
            .map(|name| name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        let ours = |list: &[AdapterTraffic]| -> Vec<String> {
            list.iter().map(|adapter| adapter.name.clone()).collect()
        };
        assert_eq!(ours(&before), names);
        assert_eq!(ours(&after), names);
        for (low, high) in before.iter().zip(&after) {
            let data = networks
                .iter()
                .find(|(name, _)| name.to_string_lossy() == low.name)
                .map(|(_, data)| data)
                .expect("listed");
            assert!((low.received..=high.received).contains(&data.total_received()));
            assert!((low.sent..=high.sent).contains(&data.total_transmitted()));
        }
    }

    #[test]
    fn adapters_repeated_by_filter_drivers_are_software() {
        let row = |data1: u32, tail: u16, name: &str, received: u64| {
            let mut row = MIB_IF_ROW2 {
                InterfaceGuid: windows::core::GUID::from_values(data1, tail, 0, [0; 8]),
                TransmitLinkSpeed: 1_000_000_000,
                PhysicalAddressLength: 6,
                InOctets: received,
                ..Default::default()
            };
            for (slot, unit) in row.Alias.iter_mut().zip(name.encode_utf16()) {
                *slot = unit;
            }
            row
        };
        let mut unplugged = row(5, 5, "Unplugged", 9);
        unplugged.MediaConnectState = MediaConnectStateDisconnected;
        let rows = [
            row(1, 1, "Wi-Fi", 7),
            row(2, 2, "Filter", 1),
            row(3, 2, "Filter-0000", 1),
            row(4, 4, "Ethernet", 3),
            unplugged,
        ];
        let listed: Vec<(String, u64)> = hardware_traffic(&rows)
            .into_iter()
            .map(|adapter| (adapter.name, adapter.received))
            .collect();
        assert_eq!(listed, [("Ethernet".into(), 3), ("Wi-Fi".into(), 7)]);
    }

    #[test]
    fn unknown_link_speed_is_not_a_measurement() {
        assert_eq!(link_speed_bps(LINK_SPEED_UNKNOWN, LINK_SPEED_UNKNOWN), 0);
        assert_eq!(link_speed_bps(0, 0), 0);
        assert_eq!(link_speed_bps(LINK_SPEED_UNKNOWN, 100_000_000), 100_000_000);
        assert_eq!(link_speed_bps(1_000_000_000, 100_000_000), 1_000_000_000);
        assert_eq!(link_speed_bps(0, 300_000_000), 300_000_000);
    }
}
