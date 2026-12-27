//! Byte buffers that Win32 fills with structures, and checked reads from them.
//!
//! Many Win32 calls write a header, an array of structures and the strings
//! they point to into one caller-provided buffer. Reading that back has four
//! traps, and [`AlignedBuf`] closes all of them:
//!
//! * **Alignment.** `Vec<u8>` only promises alignment 1, so a reference to a
//!   structure inside it is undefined behaviour even when the allocator
//!   happens to return aligned memory.
//! * **Flexible arrays.** The headers declare `[T; 1]` where the API writes
//!   `n` entries. A pointer taken from that one-element field may not be used
//!   for the second entry; entries have to be read relative to the buffer.
//! * **Bounds.** A count or an offset in the data is a claim, not a fact.
//! * **Inner pointers.** They are mapped back to an offset into the buffer and
//!   refused when they lie outside of it, so a stale or corrupt pointer yields
//!   `None` instead of being followed.

use windows::core::{PSTR, PWSTR};

/// Plain data that Win32 may fill in: any bit pattern is a valid value.
///
/// # Safety
/// The type must consist of integers, floats, raw pointers, handles and arrays,
/// structs or unions of them. References, `bool`, `char`, Rust enums and
/// anything that owns a resource do not qualify.
pub unsafe trait Pod: Copy + 'static {}

/// Declare C structures as [`Pod`]. The macro is the reminder: a type goes
/// here only after its fields have been checked against the trait's rule.
macro_rules! pod {
    ($($(#[$attribute:meta])* $ty:ty),+ $(,)?) => {
        $(
            $(#[$attribute])*
            // SAFETY: a C structure of integers, raw pointers and handles.
            unsafe impl $crate::win::win32::Pod for $ty {}
        )+
    };
}
pub(crate) use pod;

pod! {
    u8,
    u16,
    u32,
    u64,
    i32,
    i64,
    usize,
    windows::core::BOOL,
    windows::Win32::Foundation::COLORREF,
    windows::Win32::Foundation::RECT,
    windows::Win32::Foundation::UNICODE_STRING,
}

/// A [`Pod`] value with every byte zero.
pub fn zeroed<T: Pod>() -> T {
    // SAFETY: zero is a bit pattern, and `Pod` allows all of them.
    unsafe { std::mem::zeroed() }
}

/// Copy a value from the start of `bytes`, whatever its alignment there.
pub fn read_unaligned<T: Pod>(bytes: &[u8]) -> Option<T> {
    (bytes.len() >= size_of::<T>())
        // SAFETY: the length was checked, the read needs no alignment, and
        // `Pod` allows every bit pattern.
        .then(|| unsafe { bytes.as_ptr().cast::<T>().read_unaligned() })
}

/// An 8-byte-aligned byte buffer with a logical byte length.
pub struct AlignedBuf {
    words: Vec<u64>,
    len: usize,
}

impl AlignedBuf {
    /// Zeroed buffer of `len` bytes.
    pub fn zeroed(len: usize) -> Self {
        Self {
            words: vec![0; len.div_ceil(std::mem::size_of::<u64>())],
            len,
        }
    }

    /// Resize to `len` bytes. Existing bytes are preserved up to `len` and
    /// new bytes are zeroed, matching `Vec::resize`.
    pub fn resize(&mut self, len: usize) {
        self.words
            .resize(len.div_ceil(std::mem::size_of::<u64>()), 0);
        self.len = len;
    }

    /// Logical byte length, not the rounded allocation size.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Base address, aligned for any structure used with this type.
    pub fn as_ptr(&self) -> *const u8 {
        self.words.as_ptr().cast()
    }

    /// Mutable base address, aligned for any structure used with this type.
    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        self.words.as_mut_ptr().cast()
    }

    /// The initialized bytes (exactly [`Self::len`]).
    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: `as_ptr` points at an allocation of at least `len` bytes
        // (the allocation is rounded up to whole words) and is non-null.
        unsafe { std::slice::from_raw_parts(self.as_ptr(), self.len) }
    }

    /// The initialized bytes mutably (exactly [`Self::len`]).
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: same allocation/length argument as `as_slice`, and `&mut
        // self` proves exclusive access.
        unsafe { std::slice::from_raw_parts_mut(self.as_mut_ptr(), self.len) }
    }

    /// The structure at byte `offset`, if it lies inside the buffer and is
    /// aligned there.
    pub fn record<T: Pod>(&self, offset: usize) -> Option<&T> {
        self.records(offset, 1)?.first()
    }

    /// `count` structures starting at byte `offset`, or `None` when they do
    /// not all fit.
    pub fn records<T: Pod>(&self, offset: usize, count: usize) -> Option<&[T]> {
        const { assert!(align_of::<T>() <= align_of::<u64>()) };
        let bytes = count.checked_mul(size_of::<T>())?;
        let end = offset.checked_add(bytes)?;
        if end > self.len || !offset.is_multiple_of(align_of::<T>()) {
            return None;
        }
        // SAFETY: `offset..end` lies inside the initialized buffer. The base
        // has `u64` alignment and `offset` is a multiple of `T`'s, so the
        // pointer is aligned. `Pod` allows every bit pattern, and the slice
        // borrows `self`, so nothing writes to the buffer while it is alive.
        Some(unsafe { std::slice::from_raw_parts(self.as_ptr().add(offset).cast::<T>(), count) })
    }

    /// How many structures of type `T` fit behind byte `offset`.
    pub fn capacity_for<T>(&self, offset: usize) -> usize {
        self.len.saturating_sub(offset) / size_of::<T>().max(1)
    }

    /// The offset of an address inside this buffer.
    fn offset_of(&self, address: usize) -> Option<usize> {
        let offset = address.checked_sub(self.as_ptr() as usize)?;
        (offset < self.len).then_some(offset)
    }

    /// The structure a pointer inside the buffer refers to.
    pub fn follow<T: Pod>(&self, pointer: *const T) -> Option<&T> {
        self.record(self.offset_of(pointer as usize)?)
    }

    /// The bytes from a pointer inside the buffer up to the buffer's end.
    pub fn tail(&self, pointer: *const u8) -> Option<&[u8]> {
        self.as_slice().get(self.offset_of(pointer as usize)?..)
    }

    /// The NUL-terminated UTF-16 string a pointer inside the buffer refers to.
    /// It ends at the end of the buffer at the latest.
    pub fn text(&self, pointer: PWSTR) -> Option<String> {
        let bytes = self.tail(pointer.0.cast())?;
        let units = wide_units(bytes).take_while(|unit| *unit != 0);
        Some(decode(units))
    }

    /// The UTF-16 string of `bytes` bytes a pointer inside the buffer refers
    /// to, as a `UNICODE_STRING` describes it.
    pub fn text_of(&self, pointer: PWSTR, bytes: usize) -> Option<String> {
        if !bytes.is_multiple_of(2) {
            return None;
        }
        Some(decode(wide_units(
            self.tail(pointer.0.cast())?.get(..bytes)?,
        )))
    }

    /// The NUL-terminated single-byte string a pointer inside the buffer
    /// refers to.
    pub fn ansi_text(&self, pointer: PSTR) -> Option<String> {
        let bytes = self.tail(pointer.0)?;
        let end = bytes.iter().position(|byte| *byte == 0);
        let text = &bytes[..end.unwrap_or(bytes.len())];
        Some(String::from_utf8_lossy(text).into_owned())
    }
}

fn wide_units(bytes: &[u8]) -> impl Iterator<Item = u16> {
    let (pairs, _) = bytes.as_chunks::<2>();
    pairs.iter().map(|pair| u16::from_ne_bytes(*pair))
}

fn decode(units: impl Iterator<Item = u16>) -> String {
    char::decode_utf16(units)
        .map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocation_is_pointer_aligned_and_length_tracks_the_logical_size() {
        let mut buf = AlignedBuf::zeroed(3);
        assert_eq!(buf.len(), 3);
        assert_eq!(buf.as_slice(), &[0, 0, 0]);
        assert_eq!(
            buf.as_ptr() as usize % std::mem::align_of::<usize>(),
            0,
            "the base address must satisfy structure alignment"
        );

        buf.resize(24);
        assert_eq!(buf.len(), 24);
        assert_eq!(buf.as_slice().len(), 24);
        assert!(buf.as_slice().iter().all(|byte| *byte == 0));
        assert_eq!(buf.as_ptr() as usize % std::mem::align_of::<u64>(), 0);

        // Shrinking keeps the same (aligned) allocation and re-exposes only
        // the logical length.
        buf.resize(5);
        assert_eq!(buf.as_slice().len(), 5);
        assert_eq!(buf.as_mut_slice().len(), 5);
    }
    #[test]
    fn records_outside_the_buffer_or_misaligned_are_refused() {
        let mut buf = AlignedBuf::zeroed(20);
        buf.as_mut_slice()[8..16].copy_from_slice(&7u64.to_ne_bytes());
        assert_eq!(buf.record::<u64>(8), Some(&7));
        assert_eq!(buf.record::<u64>(4), None, "misaligned");
        assert_eq!(buf.record::<u64>(16), None, "ends behind the buffer");
        assert_eq!(buf.records::<u32>(0, 5).map(<[u32]>::len), Some(5));
        assert_eq!(buf.records::<u32>(0, 6), None);
        assert_eq!(buf.records::<u64>(8, usize::MAX), None, "size overflows");
        assert_eq!(buf.record::<u64>(usize::MAX - 7), None, "end overflows");
        assert_eq!(buf.capacity_for::<u64>(4), 2);
        assert_eq!(buf.capacity_for::<u64>(40), 0);
    }

    #[test]
    fn pointers_are_followed_only_inside_the_buffer() {
        let mut buf = AlignedBuf::zeroed(16);
        let units: Vec<u8> = "ab".encode_utf16().flat_map(u16::to_ne_bytes).collect();
        buf.as_mut_slice()[3..7].copy_from_slice(&units);
        let base = buf.as_mut_ptr();
        // An odd address: UTF-16 text must not need alignment.
        let text = PWSTR(base.wrapping_add(3).cast());
        assert_eq!(buf.text(text).as_deref(), Some("ab"));
        assert_eq!(buf.text_of(text, 2).as_deref(), Some("a"));
        assert_eq!(buf.text_of(text, 3), None, "half a unit");
        assert_eq!(buf.text_of(text, 14), None, "ends behind the buffer");

        assert_eq!(buf.text(PWSTR::null()), None);
        assert_eq!(buf.text(PWSTR(base.wrapping_add(16).cast())), None);
        assert_eq!(buf.text(PWSTR(base.wrapping_sub(2).cast())), None);
        let other = 5u32;
        assert_eq!(buf.follow(&raw const other), None);
        assert_eq!(buf.follow(base.wrapping_add(12).cast::<u32>()), Some(&0));
    }

    /// Text without a terminator ends with the buffer instead of running on.
    #[test]
    fn unterminated_text_stops_at_the_end() {
        let mut buf = AlignedBuf::zeroed(5);
        buf.as_mut_slice().copy_from_slice(b"x\0y\0z");
        let base = buf.as_mut_ptr();
        assert_eq!(buf.text(PWSTR(base.cast())).as_deref(), Some("xy"));
        assert_eq!(
            buf.ansi_text(PSTR(base.wrapping_add(4))).as_deref(),
            Some("z")
        );
    }

    #[test]
    fn unaligned_values_are_copied_out_of_byte_slices() {
        let bytes = [0, 1, 0, 0, 0];
        assert_eq!(read_unaligned::<u32>(&bytes[1..]), Some(1));
        assert_eq!(read_unaligned::<u32>(&bytes[2..]), None);
    }
}
