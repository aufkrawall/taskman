//! Human-readable formatting helpers. Pure where possible, heavily
//! unit-tested. Number/date presentation follows the OS locale detected at
//! startup ([`crate::locale`]) — e.g. decimal comma on German systems,
//! decimal point elsewhere. Unit words follow the UI language
//! ([`crate::i18n`]).

use crate::i18n;
use crate::locale::{self, DateOrder, LocaleFmt};

/// Format a float with the active locale's separators and grouping.
pub fn num_fixed(v: f64, decimals: usize) -> String {
    fixed_with(v, decimals, locale::get())
}

/// Locale-parameterized core of [`num_fixed`] (also unit-testable).
pub fn fixed_with(v: f64, decimals: usize, loc: LocaleFmt) -> String {
    let v = if v.is_finite() { v } else { 0.0 };
    let s = format!("{v:.decimals$}");
    let (int_part, dec_part) = match s.split_once('.') {
        Some((i, d)) => (i, Some(d)),
        None => (s.as_str(), None),
    };
    let neg = int_part.starts_with('-');
    let digits = if neg { &int_part[1..] } else { int_part };
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 4);
    if neg {
        out.push('-');
    }
    if let Some(g) = loc.grouping {
        for (i, c) in digits.chars().enumerate() {
            if i > 0 && (digits.len() - i) % 3 == 0 {
                out.push(g);
            }
            out.push(c);
        }
    } else {
        out.push_str(digits);
    }
    if let Some(d) = dec_part {
        out.push(loc.decimal);
        out.push_str(d);
    }
    out
}

/// Integer with group separators: 238044 → "238.044" (de) / "238,044" (en).
pub fn format_thousands(n: u64) -> String {
    num_fixed(n as f64, 0)
}

// ---------------------------------------------------------------- bytes

/// Format bytes with binary-ish mixed units like Task Manager ("13.6 GB", "512 KB").
pub fn format_bytes(bytes: u64) -> String {
    let b = bytes as f64;
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    const K: f64 = 1024.0;
    if b < K * K {
        fmt1(b / K, "KB")
    } else if b < K * K * K {
        fmt1(b / (K * K), "MB")
    } else if b < K * K * K * K {
        fmt1(b / (K * K * K), "GB")
    } else {
        fmt1(b / (K * K * K * K), "TB")
    }
}

/// Rate formatting: bytes/sec -> "1.2 MB/s"; zero prints "0 B/s".
pub fn format_rate(bps: f64) -> String {
    if !bps.is_finite() || bps <= 0.0 {
        return "0 B/s".into();
    }
    format!("{}/s", format_bytes(bps as u64))
}

/// MB/s style rates for disk/network columns when values are large.
pub fn format_rate_short(bps: f64) -> String {
    if !bps.is_finite() || bps <= 0.0 {
        return "0".into();
    }
    let mb = bps / (1024.0 * 1024.0);
    let kb = bps / 1024.0;
    if mb >= 1.0 {
        format!("{} MB/s", num_fixed(mb, 1))
    } else if kb >= 1.0 {
        format!("{} KB/s", num_fixed(kb.round(), 0))
    } else {
        format!("{bps:.0} B/s")
    }
}

fn fmt1(v: f64, unit: &str) -> String {
    if v >= 100.0 {
        format!("{} {unit}", num_fixed(v.round(), 0))
    } else {
        format!("{} {unit}", num_fixed(v, 1))
    }
}

/// Uptime in the Windows TM style `d:hh:mm:ss` (days are always shown,
/// matching "0:05:43:22" in the reference).
pub fn format_uptime(total_secs: u64) -> String {
    let d = total_secs / 86_400;
    let h = (total_secs % 86_400) / 3600;
    let m = (total_secs % 3600) / 60;
    let s = total_secs % 60;
    format!("{d}:{h:02}:{m:02}:{s:02}")
}

// ---------------------------------------------------------------- localized cell formats

/// Percent for table cells: integer above ~10 %, one decimal below
/// ("0,3 %" / "0.3 %"), plain "0 %" for zero.
pub fn format_pct_cell(pct: f32) -> String {
    if pct.abs() < 0.05 {
        return "0 %".into();
    }
    if pct.abs() >= 9.95 {
        format!("{} %", num_fixed((pct.round()) as f64, 0))
    } else {
        format!("{} %", num_fixed(pct as f64, 1))
    }
}

/// Header-aggregate percent, always integer like TM ("37 %").
pub fn format_pct_hdr(pct: f32) -> String {
    format!("{} %", num_fixed(pct.round() as f64, 0))
}

/// Bytes as locale-formatted MB (process memory column): "2.918,9 MB".
pub fn format_mb(bytes: u64) -> String {
    if bytes == 0 {
        return "0 MB".into();
    }
    format!("{} MB", num_fixed(bytes as f64 / (1024.0 * 1024.0), 1))
}

/// Bytes with adaptive units, locale-formatted: "11,9 GB" / "11.9 GB".
pub fn format_bytes_loc(bytes: u64) -> String {
    let b = bytes as f64;
    const K: f64 = 1024.0;
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    if b < K * K {
        format!("{} KB", num_fixed(b / K, 1))
    } else if b < K * K * K {
        format!("{} MB", num_fixed(b / (K * K), 1))
    } else if b < K * K * K * K {
        format!("{} GB", num_fixed(b / (K * K * K), 1))
    } else {
        format!("{} TB", num_fixed(b / (K * K * K * K), 1))
    }
}

/// Disk rate, MB/s with one decimal like TM: "0,1 MB/s".
///
/// Real traffic below the smallest printable step says so rather than
/// rounding to a flat zero, the same way the neighbouring Network column
/// does: "0,0 MB/s" on a process steadily moving 30 KB/s is indistinguishable
/// from an idle one, and telling those two apart is the entire job of this
/// column.
pub fn format_rate_mb(bps: f64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    if !bps.is_finite() || bps <= 0.0 {
        return "0 MB/s".into();
    }
    let mb = bps / MB;
    if mb < 0.05 {
        return format!("<{} MB/s", num_fixed(0.1, 1));
    }
    format!("{} MB/s", num_fixed(mb, 1))
}

/// Negotiated adapter link speed, per UI language: "1,0 GBit/s" / "1.0 Gbps".
///
/// Takes BITS per second, which is what `TransmitLinkSpeed` and Linux's
/// `sysfs` `speed` both report and what `NetworkInfo::link_bps` documents.
/// The previous helper took bytes and multiplied by eight, so a 1 Gbit/s
/// adapter was reported as "8000 MBit/s".
///
/// Link speed is the one network number that stays in bits: the whole industry
/// quotes adapters that way. Measured throughput uses [`format_rate`].
pub fn format_link_speed(bits_per_s: f64) -> String {
    let unit = i18n::unit_mbit_per_s();
    if !bits_per_s.is_finite() || bits_per_s <= 0.0 {
        return format!("0 {unit}");
    }
    let mbit = bits_per_s / (1000.0 * 1000.0);
    if mbit >= 1000.0 {
        return format!(
            "{} {}",
            num_fixed(mbit / 1000.0, 1),
            i18n::unit_gbit_per_s()
        );
    }
    if mbit >= 100.0 {
        format!("{} {unit}", num_fixed(mbit, 0))
    } else {
        format!("{} {unit}", num_fixed(mbit, 1))
    }
}
/// Per-process network rate for the Processes / App History tables.
///
/// Native Task Manager fixes this column to Mbit/s, where realistic
/// per-process traffic — a few KB/s — always renders as "0,0" and the column
/// reads as broken. We show BYTES instead, with the same 1024-based KB/MB
/// units and one decimal as the neighbouring Disk column, so the two read
/// consistently and small rates stay legible.
pub fn format_process_net_rate(bps: f64) -> String {
    const K: f64 = 1024.0;
    if !bps.is_finite() || bps <= 0.0 {
        return "0 KB/s".into();
    }
    if bps >= K * K {
        return format!("{} MB/s", num_fixed(bps / (K * K), 1));
    }
    let kb = bps / K;
    if kb < 0.05 {
        // Some traffic, but below the smallest printable step: say so rather
        // than rounding a real measurement down to a flat zero.
        return format!("<{} KB/s", num_fixed(0.1, 1));
    }
    format!("{} KB/s", num_fixed(kb, 1))
}

/// Frequency: "4,24 GHz" / "4.24 GHz"; em dash when unknown.
pub fn format_freq_ghz(mhz: f32) -> String {
    if mhz <= 0.0 {
        return "—".into();
    }
    format!("{} GHz", num_fixed(mhz as f64 / 1000.0, 2))
}

/// Details-tab memory in KiB with group separator: "238.044 K".
pub fn format_k(bytes: u64) -> String {
    format!("{} K", format_thousands(bytes / 1024))
}

/// Details-tab CPU: zero-padded two-digit integer like TM ("00", "07").
pub fn format_cpu_detail(pct: f32) -> String {
    let v = pct.round() as i64;
    if v < 100 {
        format!("{v:02}")
    } else {
        format!("{v}")
    }
}

/// Epoch seconds as a UTC calendar date in the locale's layout
/// ("25.07.2026", "7/25/2026", "2026-07-25"). No chrono dependency —
/// UTC-based civil-date math; the date is NOT shifted into the local time
/// zone, so near midnight it can name the neighbouring day.
pub fn format_date(epoch_s: i64) -> String {
    format_date_in(epoch_s, locale::get())
}

pub fn format_date_in(epoch_s: i64, loc: LocaleFmt) -> String {
    let days = epoch_s.div_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400;
    let sep = match loc.date_order {
        DateOrder::Dmy if loc.lang_tag.starts_with("de") => '.',
        DateOrder::Ymd => '-',
        _ => '/',
    };
    match loc.date_order {
        DateOrder::Dmy => format!("{d:02}{sep}{mo:02}{sep}{y}"),
        DateOrder::Mdy => format!("{mo}/{d}/{y}"),
        DateOrder::Ymd => format!("{y}{sep}{mo:02}{sep}{d:02}"),
    }
}

/// Seconds with one decimal in the active locale: 17.0 → "17,0" / "17.0".
pub fn format_seconds(secs: f64) -> String {
    num_fixed(secs, 1)
}

/// Short duration for process CPU time columns ("123:45:06" hours:min:sec).
pub fn format_cpu_time(seconds: f64) -> String {
    if !(seconds.is_finite()) || seconds < 0.0 {
        return "0:00:00".into();
    }
    let total = seconds.round() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    format!("{h}:{m:02}:{s:02}")
}

/// MHz frequency like TM: 4567 MHz shown GHz-aware.
pub fn format_freq_mhz(mhz: f32) -> String {
    if mhz <= 0.0 {
        return "".into();
    }
    format!("{} GHz", num_fixed(mhz as f64 / 1000.0, 2))
}

/// A stable, rounded y-axis maximum for a byte-rate chart peaking at `peak`.
///
/// Charting the raw peak means the scale — and with it every point of the
/// curve — moves on every tick, so two consecutive frames cannot be compared
/// and the top-right label flickers through values like "1.2 MB/s",
/// "947 KB/s", "2.3 MB/s". Rounding up to 1, 2 or 5 times a power of 1024
/// keeps the scale still while traffic stays in the same band, and the label
/// reads as a round number in the same 1024-based units as everything else.
///
/// The floor is 1 KB/s: a chart scaled to a handful of bytes turns idle noise
/// into a dramatic waveform.
pub fn nice_rate_max(peak: f64) -> f64 {
    const K: f64 = 1024.0;
    const FLOOR: f64 = K;
    if !peak.is_finite() || peak <= FLOOR {
        return FLOOR;
    }
    // The 1024-based unit just below the peak, so the answer lands on a whole
    // number of KB/s, MB/s or GB/s.
    let mut unit = FLOOR;
    while peak >= unit * K && unit < K * K * K * K {
        unit *= K;
    }
    for step in [1.0, 2.0, 5.0, 10.0, 20.0, 50.0, 100.0, 200.0, 500.0] {
        let candidate = step * unit;
        if candidate >= peak {
            return candidate;
        }
    }
    K * unit
}

#[cfg(test)]
mod net_rate_tests {
    use super::*;

    /// The Processes column must not read as a flat zero at the rates real
    /// processes actually move, which is what a fixed Mbit/s unit produced.
    #[test]
    fn process_net_rate_uses_byte_units_and_stays_readable() {
        // 1.6 KB/s — a typical background talker.
        let text = format_process_net_rate(1_600.0);
        assert!(text.ends_with("KB/s"), "{text}");
        assert!(text.contains("1,6") || text.contains("1.6"), "{text}");
        // At and above 1 MB/s the unit matches the Disk column.
        let text = format_process_net_rate(2.0 * 1024.0 * 1024.0);
        assert!(text.ends_with("MB/s") && text.starts_with('2'), "{text}");
        // Exactly zero is a measurement of no traffic, printed plainly.
        assert_eq!(format_process_net_rate(0.0), "0 KB/s");
        // A trickle must not be rounded away to a flat zero.
        assert!(format_process_net_rate(1.0).starts_with('<'));
        // Garbage in never panics or prints NaN.
        assert_eq!(format_process_net_rate(f64::NAN), "0 KB/s");
        assert_eq!(format_process_net_rate(-5.0), "0 KB/s");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        // Tests run before locale::init, so the en-US style default applies.
        assert_eq!(format_bytes(1024), "1.0 KB");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(300 * 1024), "300 KB");
        assert_eq!(format_bytes(1024 * 1024), "1.0 MB");
        assert_eq!(format_bytes(13 * 1024 * 1024 * 1024 + 600), "13.0 GB");
        assert_eq!(format_bytes(5 * 1024u64.pow(4)), "5.0 TB");
    }

    #[test]
    fn rates() {
        assert_eq!(format_rate(0.0), "0 B/s");
        assert_eq!(format_rate(-5.0), "0 B/s");
        assert_eq!(format_rate(f64::NAN), "0 B/s");
        assert_eq!(format_rate_short(0.0), "0");
        assert_eq!(format_rate_short(1500.0), "1 KB/s");
        assert_eq!(format_rate_short(2.5 * 1024.0 * 1024.0), "2.5 MB/s");
    }

    #[test]
    fn uptime_formats() {
        assert_eq!(format_uptime(0), "0:00:00:00");
        assert_eq!(format_uptime(3661), "0:01:01:01");
        assert_eq!(
            format_uptime((2 * 86400) + (4 * 3600) + (24 * 60) + 24),
            "2:04:24:24"
        );
    }

    #[test]
    fn german_number_layout() {
        let de = locale::DE_DE;
        assert_eq!(fixed_with(238_044.0, 0, de), "238.044");
        assert_eq!(fixed_with(1234.0, 0, de), "1.234");
        assert_eq!(fixed_with(999.0, 0, de), "999");
        assert_eq!(fixed_with(2918.9375, 1, de), "2.918,9");
        // format_mb follows the process locale (en-US default in tests).
        assert_eq!(format_mb(3_060_688_486), "2,918.9 MB");
    }

    #[test]
    fn english_number_layout() {
        let en = locale::EN_US;
        assert_eq!(fixed_with(238_044.0, 0, en), "238,044");
        assert_eq!(fixed_with(2918.9375, 1, en), "2,918.9");
        assert_eq!(fixed_with(0.3123, 1, en), "0.3");
        assert_eq!(fixed_with(17.04, 1, en), "17.0");
    }

    #[test]
    fn date_orders() {
        let epoch = 1_784_966_400; // 2026-07-25
        assert_eq!(format_date_in(epoch, locale::DE_DE), "25.07.2026");
        let us = locale::EN_US;
        assert_eq!(format_date_in(epoch, us), "7/25/2026");
        let iso = locale::LocaleFmt {
            date_order: locale::DateOrder::Ymd,
            ..us
        };
        assert_eq!(format_date_in(epoch, iso), "2026-07-25");
    }

    #[test]
    fn cpu_time_formats() {
        assert_eq!(format_cpu_time(0.0), "0:00:00");
        assert_eq!(format_cpu_time(59.4), "0:00:59");
        assert_eq!(format_cpu_time(61.0), "0:01:01");
        assert_eq!(format_cpu_time(3600.0 * 123.0 + 2706.0), "123:45:06");
        assert_eq!(format_cpu_time(-1.0), "0:00:00");
    }

    #[test]
    fn freq() {
        assert_eq!(
            format_freq_mhz(4560.0),
            format!("{} GHz", num_fixed(4.56, 2))
        );
        assert_eq!(
            format_freq_mhz(3400.0),
            format!("{} GHz", num_fixed(3.40, 2))
        );
        assert_eq!(format_freq_mhz(0.0), "");
    }

    /// A steady trickle must not render as an idle process. The Disk column
    /// exists to tell those apart.
    #[test]
    fn a_disk_rate_below_the_printable_step_is_not_a_zero() {
        const MB: f64 = 1024.0 * 1024.0;
        assert_eq!(format_rate_mb(0.0), "0 MB/s");
        assert_eq!(format_rate_mb(-1.0), "0 MB/s");
        assert_eq!(format_rate_mb(f64::NAN), "0 MB/s");
        // 205 KB/s — the case that started this — prints normally.
        assert_eq!(format_rate_mb(205.0 * 1024.0), "0.2 MB/s");
        // 30 KB/s used to print "0.0 MB/s".
        assert!(format_rate_mb(30.0 * 1024.0).starts_with('<'));
        assert_eq!(format_rate_mb(2.5 * MB), "2.5 MB/s");
    }

    /// A gigabit adapter is a gigabit adapter. The old helper took bytes and
    /// multiplied by eight, so the Performance page reported "8000 MBit/s".
    #[test]
    fn link_speed_reads_the_negotiated_rate_in_bits() {
        assert_eq!(format_link_speed(1_000_000_000.0), "1.0 Gbps");
        assert_eq!(format_link_speed(2_500_000_000.0), "2.5 Gbps");
        assert_eq!(format_link_speed(100_000_000.0), "100 Mbps");
        assert_eq!(format_link_speed(54_000_000.0), "54.0 Mbps");
        assert_eq!(format_link_speed(0.0), "0 Mbps");
        assert_eq!(format_link_speed(f64::NAN), "0 Mbps");
    }

    /// The chart scale must cover the data, stay put while traffic wanders
    /// inside a band, and print as a round number.
    #[test]
    fn rate_scale_is_round_stable_and_never_below_the_peak() {
        const K: f64 = 1024.0;
        // Idle and nonsense both land on the floor rather than magnifying noise.
        assert_eq!(nice_rate_max(0.0), K);
        assert_eq!(nice_rate_max(-5.0), K);
        assert_eq!(nice_rate_max(f64::NAN), K);
        assert_eq!(nice_rate_max(12.0), K);

        for peak in [1.5 * K, 3.0 * K, 900.0 * K, 2.2 * K * K, 700.0 * K * K] {
            let max = nice_rate_max(peak);
            assert!(max >= peak, "{max} < {peak}");
            // Round: a whole number of KB/s, MB/s or GB/s...
            let unit = [K, K * K, K * K * K, K * K * K * K]
                .into_iter()
                .rev()
                .find(|u| max >= *u)
                .unwrap();
            assert_eq!((max / unit).fract(), 0.0, "{max} is not a round scale");
            // ...and not wastefully far above the data.
            assert!(max <= peak * 2.5, "{max} dwarfs {peak}");
        }

        // Stability is the point: everything inside one band shares a scale.
        let band = nice_rate_max(1.1 * K * K);
        assert_eq!(nice_rate_max(1.9 * K * K), band);
        assert_eq!(nice_rate_max(1.05 * K * K), band);
    }

    #[test]
    fn taskbar_rate_respects_units_and_missing_values() {
        use crate::settings::TaskbarNetUnit;
        let loc = crate::locale::EN_US;
        assert_eq!(
            format_taskbar_rate_in(None, false, TaskbarNetUnit::Auto, loc),
            "—"
        );
        assert_eq!(
            format_taskbar_rate_in(Some(f64::NAN), false, TaskbarNetUnit::Auto, loc),
            "—"
        );
        assert_eq!(
            format_taskbar_rate_in(Some(f64::INFINITY), true, TaskbarNetUnit::Auto, loc),
            "—"
        );
        assert_eq!(
            format_taskbar_rate_in(Some(0.0), false, TaskbarNetUnit::FixedMB, loc),
            "0.00 MB/s"
        );
        assert_eq!(
            format_taskbar_rate_in(Some(1_572_864.0), false, TaskbarNetUnit::FixedMB, loc),
            "1.50 MB/s"
        );
        assert_eq!(
            format_taskbar_rate_in(Some(1_536.0), false, TaskbarNetUnit::FixedKB, loc),
            "1.5 KB/s"
        );
        assert_eq!(
            format_taskbar_rate_in(Some(512.0), false, TaskbarNetUnit::Auto, loc),
            "512 B/s"
        );
        assert_eq!(
            format_taskbar_rate_in(Some(125_000.0), true, TaskbarNetUnit::FixedMB, loc),
            "1.00 Mbps"
        );
        assert_eq!(
            format_taskbar_rate_in(Some(125_000.0), true, TaskbarNetUnit::Auto, loc),
            "1.00 Mbps"
        );
        assert_eq!(
            format_taskbar_rate_in(Some(500.0), true, TaskbarNetUnit::Auto, loc),
            "4.0 Kbps"
        );
    }

    #[test]
    fn taskbar_pct_handles_unavailable_and_clamping() {
        assert_eq!(format_taskbar_pct(None), "—");
        assert_eq!(format_taskbar_pct(Some(f32::NAN)), "—");
        assert_eq!(format_taskbar_pct(Some(3.4)), "3%");
        assert_eq!(format_taskbar_pct(Some(38.6)), "39%");
        assert_eq!(format_taskbar_pct(Some(105.0)), "100%");
    }

    #[test]
    fn taskbar_disk_space_is_compact_and_honest_about_missing_capacity() {
        let loc = crate::locale::EN_US;
        let gib = 1024u64.pow(3);
        assert_eq!(
            format_taskbar_disk_space_in(Some(118 * gib), Some(256 * gib), false, loc),
            "118 GB"
        );
        assert_eq!(
            format_taskbar_disk_space_in(Some(118 * gib), Some(256 * gib), true, loc),
            "118G"
        );
        assert_eq!(
            format_taskbar_disk_space_in(Some(42 * gib), Some(256 * gib), false, loc),
            "42 GB"
        );
        assert_eq!(
            format_taskbar_disk_space_in(Some(8 * gib), Some(256 * gib), true, loc),
            "8G"
        );
        assert_eq!(
            format_taskbar_disk_space_in(Some(8 * gib + gib / 2), Some(256 * gib), true, loc),
            "8.5G"
        );
        assert_eq!(
            format_taskbar_disk_space_in(None, Some(gib), false, loc),
            "—"
        );
        assert_eq!(
            format_taskbar_disk_space_in(Some(0), Some(0), false, loc),
            "—"
        );
        assert!(taskbar_disk_space_low(Some(gib), Some(10 * gib)));
        assert!(!taskbar_disk_space_low(Some(gib + 1), Some(10 * gib)));
        assert!(!taskbar_disk_space_low(None, None));
    }
}

/// Format a percentage for the compact taskbar widget (`3%`, `38%`, or `—` when unavailable).
pub fn format_taskbar_pct(pct: Option<f32>) -> String {
    match pct {
        Some(v) if v.is_finite() => format!("{}%", v.clamp(0.0, 100.0).round() as u32),
        _ => "—".into(),
    }
}

/// Format free space for the taskbar's disk metrics. Normal mode spells out
/// the unit; compact mode uses `K`/`M`/`G`/`T`.
pub fn format_taskbar_disk_space(
    free_bytes: Option<u64>,
    total_bytes: Option<u64>,
    compact: bool,
) -> String {
    format_taskbar_disk_space_in(free_bytes, total_bytes, compact, locale::get())
}

/// Locale-parameterized core of [`format_taskbar_disk_space`].
pub fn format_taskbar_disk_space_in(
    free_bytes: Option<u64>,
    total_bytes: Option<u64>,
    compact: bool,
    loc: LocaleFmt,
) -> String {
    let (Some(free), Some(total)) = (free_bytes, total_bytes) else {
        return "—".into();
    };
    if total == 0 {
        return "—".into();
    }
    if free < 1024 {
        return if compact {
            format!("{free}B")
        } else {
            format!("{free} B")
        };
    }

    const K: f64 = 1024.0;
    let bytes = free as f64;
    let (value, unit, short_unit) = if bytes < K * K {
        (bytes / K, "KB", "K")
    } else if bytes < K * K * K {
        (bytes / (K * K), "MB", "M")
    } else if bytes < K * K * K * K {
        (bytes / (K * K * K), "GB", "G")
    } else {
        (bytes / (K * K * K * K), "TB", "T")
    };
    let decimals = if value >= 10.0 { 0 } else { 1 };
    let mut number = fixed_with(value, decimals, loc);
    let trailing_zero = format!("{}0", loc.decimal);
    if decimals > 0 && number.ends_with(&trailing_zero) {
        number.truncate(number.len() - trailing_zero.len());
    }
    if compact {
        format!("{number}{short_unit}")
    } else {
        format!("{number} {unit}")
    }
}

/// Whether the selected volume has reached the taskbar's low-space warning
/// threshold (10% or less free). Missing capacity is not a warning.
pub fn taskbar_disk_space_low(free_bytes: Option<u64>, total_bytes: Option<u64>) -> bool {
    match (free_bytes, total_bytes) {
        (Some(free), Some(total)) if total > 0 => free as f64 / total as f64 <= 0.10,
        _ => false,
    }
}

/// Format a network rate (input in bytes/sec) for the taskbar monitor.
pub fn format_taskbar_rate(
    bps: Option<f64>,
    bits: bool,
    unit: crate::settings::TaskbarNetUnit,
) -> String {
    format_taskbar_rate_in(bps, bits, unit, locale::get())
}

/// Locale-parameterized core of [`format_taskbar_rate`].
pub fn format_taskbar_rate_in(
    bps: Option<f64>,
    bits: bool,
    unit: crate::settings::TaskbarNetUnit,
    loc: LocaleFmt,
) -> String {
    use crate::settings::TaskbarNetUnit;

    let Some(raw) = bps.filter(|v| v.is_finite()) else {
        return "—".into();
    };
    let bps = raw.max(0.0);

    if bits {
        let bit_s = bps * 8.0;
        const K: f64 = 1000.0;
        match unit {
            TaskbarNetUnit::FixedKB => {
                let v = bit_s / K;
                let dec = if v >= 1000.0 { 0 } else { 1 };
                format!("{} Kbps", fixed_with(v, dec, loc))
            }
            TaskbarNetUnit::FixedMB => {
                let v = bit_s / (K * K);
                let dec = if v >= 100.0 { 1 } else { 2 };
                format!("{} Mbps", fixed_with(v, dec, loc))
            }
            TaskbarNetUnit::Auto => {
                if bit_s < K {
                    format!("{:.0} bps", bit_s)
                } else if bit_s < K * K {
                    let v = bit_s / K;
                    let dec = if v >= 100.0 { 0 } else { 1 };
                    format!("{} Kbps", fixed_with(v, dec, loc))
                } else if bit_s < K * K * K {
                    let v = bit_s / (K * K);
                    let dec = if v >= 100.0 { 1 } else { 2 };
                    format!("{} Mbps", fixed_with(v, dec, loc))
                } else {
                    let v = bit_s / (K * K * K);
                    format!("{} Gbps", fixed_with(v, 2, loc))
                }
            }
        }
    } else {
        const K: f64 = 1024.0;
        match unit {
            TaskbarNetUnit::FixedKB => {
                let v = bps / K;
                let dec = if v >= 1000.0 { 0 } else { 1 };
                format!("{} KB/s", fixed_with(v, dec, loc))
            }
            TaskbarNetUnit::FixedMB => {
                let v = bps / (K * K);
                let dec = if v >= 100.0 { 1 } else { 2 };
                format!("{} MB/s", fixed_with(v, dec, loc))
            }
            TaskbarNetUnit::Auto => {
                if bps < K {
                    format!("{:.0} B/s", bps)
                } else if bps < K * K {
                    let v = bps / K;
                    let dec = if v >= 100.0 { 0 } else { 1 };
                    format!("{} KB/s", fixed_with(v, dec, loc))
                } else if bps < K * K * K {
                    let v = bps / (K * K);
                    let dec = if v >= 100.0 { 1 } else { 2 };
                    format!("{} MB/s", fixed_with(v, dec, loc))
                } else {
                    let v = bps / (K * K * K);
                    format!("{} GB/s", fixed_with(v, 2, loc))
                }
            }
        }
    }
}
