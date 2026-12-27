//! TaskMan fork: header fields with codes that zbus doesn't know, which the D-Bus specification
//! asks to be ignored. See `TASKMAN-FORK.md`.

use zvariant::{
    Endian, Signature,
    serialized::{Data, Format},
};

use super::FieldCode;
use crate::{Error, Result};

/// No value may be in more containers than this.
const MAX_DEPTH: u8 = 64;

/// The parts of the `encoded` array of header fields that hold a known one each, or `None` if there
/// is no unknown one to leave out.
///
/// The value of an unknown field is skipped rather than decoded: decoding would fail for some that
/// a bus passes on, such as one that is nested deeper than zvariant allows here, or a file
/// descriptor that isn't there. That failure would end the connection.
pub(super) fn known_fields<'b, 'f>(encoded: &Data<'b, 'f>) -> Result<Option<Vec<Data<'b, 'f>>>> {
    let mut input = Input {
        bytes: encoded.bytes(),
        start: encoded.context().position(),
        pos: 0,
        endian: encoded.context().endian(),
    };
    let len = input.array_len(8)?;
    let end = input.pos.checked_add(len).ok_or(Error::InvalidField)?;
    input.bytes = input.bytes.get(..end).ok_or(Error::InvalidField)?;

    let mut known = vec![];
    let mut codes = 0u16;
    let mut unknown = false;
    while input.pos < end {
        input.padding(8)?;
        let start = input.pos;
        let code = input.byte()?;
        // The field is in an array, and is a structure itself.
        input.skip_variant(2)?;
        if code > FieldCode::UnixFDs as u8 {
            unknown = true;
            continue;
        }
        // Code 0 is left to the decoder, which refuses it.
        if codes & (1 << code) != 0 {
            return Err(Error::InvalidField);
        }
        codes |= 1 << code;
        known.push(encoded.slice(start..input.pos));
    }

    Ok(unknown.then_some(known))
}

struct Input<'i> {
    bytes: &'i [u8],
    /// Where `bytes` starts in the message, which alignment counts from.
    start: usize,
    pos: usize,
    endian: Endian,
}

impl<'i> Input<'i> {
    fn take(&mut self, len: usize) -> Result<&'i [u8]> {
        let end = self.pos.checked_add(len).ok_or(Error::InvalidField)?;
        let taken = self.bytes.get(self.pos..end).ok_or(Error::InvalidField)?;
        self.pos = end;

        Ok(taken)
    }

    fn byte(&mut self) -> Result<u8> {
        self.take(1).map(|bytes| bytes[0])
    }

    fn padding(&mut self, alignment: usize) -> Result<()> {
        let len = (self.start + self.pos).wrapping_neg() % alignment;
        match self.take(len)?.iter().all(|byte| *byte == 0) {
            true => Ok(()),
            false => Err(Error::InvalidField),
        }
    }

    fn len(&mut self) -> Result<usize> {
        self.padding(4)?;

        Ok(self.endian.read_u32(self.take(4)?) as usize)
    }

    /// The length of an array, which doesn't count the padding before its first element.
    fn array_len(&mut self, element_alignment: usize) -> Result<usize> {
        let len = self.len()?;
        self.padding(element_alignment)?;

        Ok(len)
    }

    /// Skip a variant in `depth` containers: the signature of its value, then the value.
    fn skip_variant(&mut self, depth: u8) -> Result<()> {
        let len = self.byte()?;
        let signature = self.take(len.into())?;
        if len == 0 || self.byte()? != 0 {
            return Err(Error::InvalidField);
        }
        let signature = Signature::from_bytes(signature).map_err(|_| Error::InvalidField)?;

        self.skip_value(&signature, depth + 1)
    }

    /// Skip a value in `depth` containers, reading only what tells where it ends.
    fn skip_value(&mut self, signature: &Signature, depth: u8) -> Result<()> {
        // This also bounds the recursion.
        if depth > MAX_DEPTH {
            return Err(Error::InvalidField);
        }
        let alignment = signature.alignment(Format::DBus);
        self.padding(alignment)?;

        let len = match signature {
            // These lengths don't count the 0 at the end.
            Signature::Str | Signature::ObjectPath => {
                self.len()?.checked_add(1).ok_or(Error::InvalidField)?
            }
            Signature::Signature => usize::from(self.byte()?) + 1,
            Signature::Variant => return self.skip_variant(depth),
            Signature::Array(element) => self.array_len(element.alignment(Format::DBus))?,
            Signature::Dict { .. } => self.array_len(8)?,
            Signature::Structure(fields) => {
                return fields
                    .iter()
                    .try_for_each(|field| self.skip_value(field, depth + 1));
            }
            // All others are as long as their alignment.
            _ => alignment,
        };

        self.take(len).map(drop)
    }
}

#[cfg(test)]
mod tests {
    use zvariant::{LE, serialized::Context};

    use super::*;
    use crate::message::{Flags, Message};

    /// Each field starts at a multiple of 8, as does the body.
    fn message(flags: u8, fields: &[&[u8]]) -> Result<Message> {
        let mut encoded = vec![];
        for field in fields {
            encoded.resize(encoded.len().next_multiple_of(8), 0);
            encoded.extend_from_slice(field);
        }
        let mut bytes = vec![b'l', 1, flags, 1, 4, 0, 0, 0, 1, 0, 0, 0];
        bytes.extend((encoded.len() as u32).to_le_bytes());
        bytes.extend(encoded);
        bytes.resize(bytes.len().next_multiple_of(8), 0);
        bytes.extend(7u32.to_le_bytes());

        Message::from_raw_parts(Data::new(bytes, Context::new_dbus(LE, 0)), 0)
    }

    const PATH: &[u8] = &[1, 1, b'o', 0, 2, 0, 0, 0, b'/', b'a', 0];
    const MEMBER: &[u8] = &[3, 1, b's', 0, 4, 0, 0, 0, b'P', b'i', b'n', b'g', 0];
    const SIGNATURE: &[u8] = &[8, 1, b'g', 0, 1, b'u', 0];

    fn is_ignored(field: &[u8]) {
        let message = message(0, &[PATH, field, MEMBER, field, SIGNATURE])
            .unwrap_or_else(|error| panic!("{field:?}: {error}"));
        assert_eq!(message.header().path().unwrap(), "/a");
        assert_eq!(message.header().member().unwrap(), "Ping");
        assert_eq!(message.body().deserialize::<u32>().unwrap(), 7);
    }

    #[test]
    fn unknown_fields_are_ignored() {
        for field in [
            &[10, 1, b's', 0, 1, 0, 0, 0, b'x', 0][..],
            &[10, 1, b'y', 0, 7],
            &[255, 1, b'u', 0, 7, 0, 0, 0],
            &[10, 1, b'g', 0, 2, b'a', b'y', 0],
            &[10, 1, b't', 0, 0, 0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0],
            &[10, 2, b'a', b'y', 0, 0, 0, 0, 2, 0, 0, 0, 7, 7],
            // An empty array still has the padding before its first element.
            &[10, 2, b'a', b't', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            &[10, 4, b'(', b'y', b'u', b')', 0, 0, 7, 0, 0, 0, 7, 0, 0, 0],
            &[10, 1, b'v', 0, 1, b'y', 0, 7],
        ] {
            is_ignored(field);
        }
        // There is no file descriptor 7 with this message.
        #[cfg(unix)]
        is_ignored(&[10, 1, b'h', 0, 7, 0, 0, 0]);
    }

    #[test]
    fn deeply_nested_unknown_fields_are_ignored() {
        let mut structures = vec![10, 65];
        structures.extend([b'('; 32]);
        structures.push(b'y');
        structures.extend([b')'; 32]);
        structures.push(0);
        structures.resize(structures.len().next_multiple_of(8), 0);
        structures.push(7);
        is_ignored(&structures);

        let variants = |count: usize| {
            let mut field = vec![10];
            field.extend([1, b'v', 0].repeat(count - 1));
            field.extend([1, b'y', 0, 7]);
            field
        };
        is_ignored(&variants(62));
        assert!(message(0, &[PATH, &variants(63), MEMBER]).is_err());
    }

    #[test]
    fn malformed_fields_are_still_refused() {
        for field in [
            &[0, 1, b'y', 0, 7][..],
            &[10, 0, 0],
            &[10, 1, b'(', 0],
            &[10, 1, b'y', 1, 7],
            &[10, 1, b's', 0, 200, 0, 0, 0, b'x', 0],
            &[10, 1, b's', 0, 255, 255, 255, 255, b'x', 0],
        ] {
            assert!(message(0, &[PATH, MEMBER, field]).is_err(), "{field:?}");
        }
        let unknown = &[10, 1, b'y', 0, 7][..];
        assert!(message(0, &[PATH, MEMBER, unknown, MEMBER]).is_err());
        // A known field of the wrong type.
        assert!(message(0, &[PATH, unknown, &[3, 1, b'y', 0, 7]]).is_err());
    }

    #[test]
    fn unknown_flags_are_ignored() {
        let message = message(0x9, &[PATH, MEMBER]).unwrap();
        assert_eq!(message.primary_header().flags(), Flags::NoReplyExpected);
    }
}
