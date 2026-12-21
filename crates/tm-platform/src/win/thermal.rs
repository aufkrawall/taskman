//! Driverless ACPI thermal zone reader via PDH
//! (`\Thermal Zone Information(*)\Temperature`).
//!
//! Uses `PdhAddEnglishCounterW` so it works identically across localized
//! Windows installations without requiring WMI/COM or kernel drivers.
//! Many desktop BIOSes do not expose thermal zones to Windows; when the object
//! is absent, the reader backs off gracefully and returns `None`.

use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PdhAddEnglishCounterW,
    PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
};
use windows::core::PCWSTR;

const COUNTER_PATH: &str = r"\Thermal Zone Information(*)\Temperature";
const REFRESH_INTERVAL: Duration = Duration::from_secs(2);
const UNAVAILABLE_BACKOFF: Duration = Duration::from_secs(60);

struct ThermalState {
    query: Option<PDH_HQUERY>,
    counter: Option<PDH_HCOUNTER>,
    last_value: Option<f32>,
    next_probe: Instant,
}

// PDH handles are only accessed under `STATE`'s mutex.
unsafe impl Send for ThermalState {}

impl Drop for ThermalState {
    fn drop(&mut self) {
        if let Some(q) = self.query.take() {
            unsafe {
                let _ = PdhCloseQuery(q);
            }
        }
    }
}

static STATE: Mutex<Option<ThermalState>> = Mutex::new(None);

/// Read the warmest valid ACPI thermal zone temperature in °C.
///
/// Throttled to avoid unnecessary PDH work on every sampler tick. Returns
/// `None` when the firmware does not expose thermal zones via PDH.
pub fn read_acpi_temperature_c() -> Option<f32> {
    let now = Instant::now();
    let mut guard = tm_core::sync::lock(&STATE);
    let state = guard.get_or_insert_with(|| ThermalState {
        query: None,
        counter: None,
        last_value: None,
        next_probe: now,
    });

    if now < state.next_probe {
        return state.last_value;
    }

    if state.query.is_none() && !init_query(state) {
        state.last_value = None;
        state.next_probe = now + UNAVAILABLE_BACKOFF;
        return None;
    }

    let (Some(query), Some(counter)) = (state.query, state.counter) else {
        state.last_value = None;
        state.next_probe = now + UNAVAILABLE_BACKOFF;
        return None;
    };

    if unsafe { PdhCollectQueryData(query) } != 0 {
        state.last_value = None;
        state.next_probe = now + UNAVAILABLE_BACKOFF;
        return None;
    }

    let temp = read_max_zone_celsius(counter);
    state.last_value = temp;
    state.next_probe = now + REFRESH_INTERVAL;
    temp
}

fn init_query(state: &mut ThermalState) -> bool {
    let mut query = PDH_HQUERY::default();
    if unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) } != 0 {
        return false;
    }
    let path: Vec<u16> = COUNTER_PATH
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut counter = PDH_HCOUNTER::default();
    if unsafe { PdhAddEnglishCounterW(query, PCWSTR::from_raw(path.as_ptr()), 0, &mut counter) }
        != 0
    {
        unsafe {
            let _ = PdhCloseQuery(query);
        }
        return false;
    }
    state.query = Some(query);
    state.counter = Some(counter);
    true
}

fn read_max_zone_celsius(counter: PDH_HCOUNTER) -> Option<f32> {
    let mut buf_size: u32 = 0;
    let mut item_count: u32 = 0;
    let _ = unsafe {
        PdhGetFormattedCounterArrayW(
            counter,
            PDH_FMT_DOUBLE,
            &mut buf_size,
            &mut item_count,
            None,
        )
    };
    if buf_size == 0 || item_count == 0 {
        return None;
    }

    let align = std::mem::align_of::<PDH_FMT_COUNTERVALUE_ITEM_W>();
    let len = buf_size as usize;
    let mut raw = vec![0u8; len + align];
    let misalign = (raw.as_ptr() as usize) % align;
    let offset = if misalign == 0 { 0 } else { align - misalign };
    let items_ptr = unsafe {
        raw.as_mut_ptr()
            .add(offset)
            .cast::<PDH_FMT_COUNTERVALUE_ITEM_W>()
    };

    let status = unsafe {
        PdhGetFormattedCounterArrayW(
            counter,
            PDH_FMT_DOUBLE,
            &mut buf_size,
            &mut item_count,
            Some(items_ptr),
        )
    };
    if status != 0 {
        return None;
    }

    let items = unsafe { std::slice::from_raw_parts(items_ptr, item_count as usize) };
    let values = items.iter().filter_map(|item| {
        if item.FmtValue.CStatus != 0 {
            return None;
        }
        let val = unsafe { item.FmtValue.Anonymous.doubleValue };
        Some(val)
    });
    pick_max_celsius(values)
}

/// Convert a PDH thermal zone reading (Kelvin, or deci-Kelvin on some BIOSes)
/// to Celsius, rejecting sentinel/out-of-range values.
fn kelvin_to_celsius(raw: f64) -> Option<f32> {
    if !raw.is_finite() || raw <= 0.0 {
        return None;
    }
    let kelvin = if raw > 1000.0 { raw / 10.0 } else { raw };
    let c = kelvin - 273.15;
    (1.0..=125.0).contains(&c).then_some(c as f32)
}

fn pick_max_celsius(readings: impl IntoIterator<Item = f64>) -> Option<f32> {
    readings
        .into_iter()
        .filter_map(kelvin_to_celsius)
        .reduce(f32::max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_kelvin_and_decikelvin() {
        let c1 = kelvin_to_celsius(315.15).unwrap();
        assert!((c1 - 42.0).abs() < 0.01);
        let c2 = kelvin_to_celsius(3231.5).unwrap();
        assert!((c2 - 50.0).abs() < 0.01);
    }

    #[test]
    fn rejects_invalid_and_out_of_range_readings() {
        assert_eq!(kelvin_to_celsius(0.0), None);
        assert_eq!(kelvin_to_celsius(273.15), None);
        assert_eq!(kelvin_to_celsius(500.0), None);
        assert_eq!(kelvin_to_celsius(f64::NAN), None);
    }

    #[test]
    fn picks_warmest_valid_zone() {
        let max = pick_max_celsius([299.15, 331.15, 0.0, 500.0, 315.15]).unwrap();
        assert!((max - 58.0).abs() < 0.01);
    }
}
