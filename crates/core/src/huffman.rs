use crate::bits::BitReader;

const MAX_BITS: usize = 15;
const FAST_BITS: u32 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DecodeError {
    OutOfData,
    InvalidCode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TableError {
    OverSubscribed,
    Incomplete,
}

impl TableError {
    pub fn describe(self) -> &'static str {
        match self {
            Self::OverSubscribed => "assigns more codes than fit (over-subscribed)",
            Self::Incomplete => "leaves some codes unassigned (incomplete)",
        }
    }
}

/// A canonical Huffman code, defined entirely by its code lengths.
pub(crate) struct Huffman {
    /// Indexed by the next `FAST_BITS` bits; `(symbol, length)`, or length 0
    /// when the code is longer than that or invalid.
    fast: Vec<(u16, u8)>,
    counts: [u16; MAX_BITS + 1],
    /// Symbols ordered by code.
    symbols: Vec<u16>,
}

impl Huffman {
    /// Accepts the same incomplete codes as zlib: none, except a table with a
    /// single one-bit code or no codes at all, if `allow_single` is set.
    pub fn new(lengths: &[u8], allow_single: bool) -> Result<Self, TableError> {
        let mut counts = [0u16; MAX_BITS + 1];
        for &len in lengths {
            counts[len as usize] += 1;
        }
        counts[0] = 0;

        let mut left = 1i32;
        for &count in &counts[1..] {
            left = left * 2 - i32::from(count);
            if left < 0 {
                return Err(TableError::OverSubscribed);
            }
        }
        let longest = counts.iter().rposition(|&c| c > 0).unwrap_or(0);
        if left > 0 && !(allow_single && longest <= 1) {
            return Err(TableError::Incomplete);
        }

        let mut offsets = [0u16; MAX_BITS + 2];
        for len in 1..=MAX_BITS {
            offsets[len + 1] = offsets[len] + counts[len];
        }
        let mut symbols = vec![0u16; offsets[MAX_BITS + 1] as usize];
        for (symbol, &len) in lengths.iter().enumerate() {
            if len > 0 {
                symbols[offsets[len as usize] as usize] = symbol as u16;
                offsets[len as usize] += 1;
            }
        }

        let mut table = Self { fast: vec![(0, 0); 1 << FAST_BITS], counts, symbols };
        for (symbol, code, len) in table.codes() {
            if u32::from(len) <= FAST_BITS {
                let first = (code.reverse_bits() >> (16 - u32::from(len))) as usize;
                for slot in table.fast[first..].iter_mut().step_by(1 << len) {
                    *slot = (symbol, len);
                }
            }
        }
        Ok(table)
    }

    /// All codes as `(symbol, code, length)`, most significant bit first.
    pub fn codes(&self) -> Vec<(u16, u16, u8)> {
        let mut out = Vec::with_capacity(self.symbols.len());
        let mut code = 0u16;
        let mut symbols = self.symbols.iter();
        for (len, &count) in self.counts.iter().enumerate().skip(1) {
            code <<= 1;
            for _ in 0..count {
                out.push((*symbols.next().expect("one symbol per code"), code, len as u8));
                code = code.wrapping_add(1);
            }
        }
        out
    }

    #[inline]
    pub fn decode(&self, reader: &mut BitReader) -> Result<u16, DecodeError> {
        let bits = reader.peek();
        let (symbol, len) = self.fast[(bits & ((1 << FAST_BITS) - 1)) as usize];
        if len > 0 {
            reader.skip(len.into()).map_err(|_| DecodeError::OutOfData)?;
            return Ok(symbol);
        }
        self.decode_slow(bits, reader)
    }

    fn decode_slow(&self, mut bits: u64, reader: &mut BitReader) -> Result<u16, DecodeError> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..=MAX_BITS {
            code |= (bits & 1) as i32;
            bits >>= 1;
            let count = i32::from(self.counts[len]);
            if code - count < first {
                reader.skip(len as u32).map_err(|_| DecodeError::OutOfData)?;
                return Ok(self.symbols[(index + (code - first)) as usize]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        if reader.remaining() < MAX_BITS as u64 {
            Err(DecodeError::OutOfData)
        } else {
            Err(DecodeError::InvalidCode)
        }
    }
}
