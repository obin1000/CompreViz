use crate::BitRange;

/// Reads bits least significant first, the way deflate stores them.
#[derive(Clone)]
pub(crate) struct BitReader<'a> {
    data: &'a [u8],
    pos: u64,
    end: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OutOfData;

impl<'a> BitReader<'a> {
    pub fn new(data: &'a [u8], pos: u64) -> Self {
        Self { data, pos, end: data.len() as u64 * 8 }
    }

    pub fn pos(&self) -> u64 {
        self.pos
    }

    pub fn remaining(&self) -> u64 {
        self.end - self.pos
    }

    /// The next bits, padded with zeros past the end. At least 57 are valid.
    #[inline]
    pub fn peek(&self) -> u64 {
        let byte = (self.pos / 8) as usize;
        let shift = (self.pos % 8) as u32;
        if let Some(chunk) = self.data.get(byte..byte + 8) {
            u64::from_le_bytes(chunk.try_into().expect("eight bytes")) >> shift
        } else {
            let mut buf = [0u8; 8];
            let tail = self.data.get(byte..).unwrap_or(&[]);
            buf[..tail.len()].copy_from_slice(tail);
            u64::from_le_bytes(buf) >> shift
        }
    }

    #[inline]
    pub fn skip(&mut self, count: u32) -> Result<(), OutOfData> {
        if u64::from(count) > self.remaining() {
            return Err(OutOfData);
        }
        self.pos += u64::from(count);
        Ok(())
    }

    /// Reads up to 32 bits.
    #[inline]
    pub fn read(&mut self, count: u32) -> Result<u32, OutOfData> {
        debug_assert!(count <= 32);
        let value = self.peek() & ((1u64 << count) - 1);
        self.skip(count)?;
        Ok(value as u32)
    }

    pub fn align_to_byte(&mut self) {
        self.pos = self.pos.next_multiple_of(8);
    }

    pub fn since(&self, start: u64) -> BitRange {
        BitRange::new(start, self.pos)
    }
}
