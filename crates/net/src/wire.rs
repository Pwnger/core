//! Parsing and building byte formats. Reading never panics and allocates nothing.

use crate::{Error, Result};

pub struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self(data)
    }

    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (head, tail) = self.0.split_at_checked(n).ok_or(Error::Format)?;
        self.0 = tail;
        Ok(head)
    }

    pub fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?.try_into().map_err(|_| Error::Format)
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(u8::from_be_bytes(self.array()?))
    }

    pub fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.array()?))
    }

    pub fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.array()?))
    }

    pub fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.array()?))
    }

    pub fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.0)
    }

    pub fn end(&self) -> Result<()> {
        if self.0.is_empty() { Ok(()) } else { Err(Error::Format) }
    }
}

/// Pads with zeros to exactly `size`.
pub fn pad(mut data: Vec<u8>, size: usize) -> Result<Vec<u8>> {
    if data.len() > size {
        return Err(Error::Limit);
    }
    data.resize(size, 0);
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncated_and_trailing_input_is_rejected() {
        let mut r = Reader::new(&[0, 5, 1]);
        assert_eq!(r.u16(), Ok(5));
        assert_eq!(r.u16(), Err(Error::Format));
        assert_eq!(r.u8(), Ok(1));
        assert_eq!(r.end(), Ok(()));
        assert_eq!(Reader::new(&[9]).end(), Err(Error::Format));
    }
}
