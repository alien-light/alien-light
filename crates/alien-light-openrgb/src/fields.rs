use crate::error::{Error, Repr};

/// Reads the fields of a payload in order, checking that each one is there.
pub(crate) struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    pub(crate) fn new(payload: &'a [u8]) -> Self {
        Self(payload)
    }

    /// Reads past `count` bytes, and returns them.
    pub(crate) fn bytes(&mut self, count: usize) -> Result<&'a [u8], Error> {
        let (bytes, rest) = self.0.split_at_checked(count).ok_or(ENDS_EARLY)?;
        self.0 = rest;
        Ok(bytes)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        let (bytes, rest) = self.0.split_first_chunk().ok_or(ENDS_EARLY)?;
        self.0 = rest;
        Ok(*bytes)
    }

    pub(crate) fn u16(&mut self) -> Result<u16, Error> {
        self.array().map(u16::from_le_bytes)
    }

    pub(crate) fn u32(&mut self) -> Result<u32, Error> {
        self.array().map(u32::from_le_bytes)
    }

    pub(crate) fn i32(&mut self) -> Result<i32, Error> {
        self.array().map(i32::from_le_bytes)
    }

    /// Reads past `count` numbers of 4 bytes each.
    pub(crate) fn skip_u32s(&mut self, count: u32) -> Result<(), Error> {
        // A product too big for a `usize` is more than any payload holds.
        let count = usize::try_from(count).unwrap_or(usize::MAX);
        self.bytes(count.saturating_mul(4)).map(drop)
    }

    /// Reads a text, which ends at its first zero byte.
    pub(crate) fn text(&mut self) -> Result<String, Error> {
        let bytes = self.text_bytes()?;
        let text = bytes.split(|&byte| byte == 0).next().unwrap_or_default();
        Ok(String::from_utf8_lossy(text).into_owned())
    }

    /// Reads past a text without keeping it.
    pub(crate) fn skip_text(&mut self) -> Result<(), Error> {
        self.text_bytes().map(drop)
    }

    fn text_bytes(&mut self) -> Result<&'a [u8], Error> {
        let length = self.u16()?;
        self.bytes(length.into())
    }

    /// Checks that every byte has been read.
    pub(crate) fn finish(self) -> Result<(), Error> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(Repr::Damaged("it's longer than its contents").into())
        }
    }
}

const ENDS_EARLY: Repr = Repr::Damaged("it ends before its last field");
