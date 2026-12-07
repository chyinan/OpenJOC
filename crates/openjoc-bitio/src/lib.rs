// pattern: Functional Core

//! Checked, MSB-first bitstream reading for `OpenJOC` parsers.

use core::fmt;

/// Structured failures returned while reading a bounded bit slice.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BitError {
    /// The requested integer width cannot be represented by `u64`.
    InvalidWidth { width: u8 },
    /// The input does not contain the complete requested field.
    EndOfInput { requested: usize, remaining: usize },
    /// Input length or cursor arithmetic exceeded the platform `usize` range.
    LengthOverflow,
}

impl fmt::Display for BitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidWidth { width } => {
                write!(formatter, "invalid bit width {width}; expected 0..=64")
            }
            Self::EndOfInput {
                requested,
                remaining,
            } => write!(
                formatter,
                "truncated bitstream: requested {requested} bits with {remaining} remaining"
            ),
            Self::LengthOverflow => formatter.write_str("bitstream length arithmetic overflow"),
        }
    }
}

impl std::error::Error for BitError {}

/// Minimal interface shared by the normative `OpenJOC` syntax parsers.
pub trait BitRead {
    /// Reads one bit in MSB-first order.
    ///
    /// # Errors
    ///
    /// Returns [`BitError`] when no complete bit remains or length arithmetic failed.
    fn read_bit(&mut self) -> Result<bool, BitError>;

    /// Reads up to 64 bits in MSB-first order into the low bits of a `u64`.
    ///
    /// # Errors
    ///
    /// Returns [`BitError`] for widths above 64, truncated input, or arithmetic failure.
    fn read_bits(&mut self, n: u8) -> Result<u64, BitError>;

    /// Returns the exact number of unread bits, or zero after length overflow.
    fn bits_remaining(&self) -> usize;

    /// Advances to the next byte boundary without reading beyond the input.
    ///
    /// # Errors
    ///
    /// Returns [`BitError`] if the remaining partial byte is truncated or its
    /// cursor arithmetic cannot be represented.
    fn byte_align(&mut self) -> Result<(), BitError>;
}

/// A non-owning, bounded MSB-first bit reader.
#[derive(Clone, Debug)]
pub struct BitReader<'a> {
    bytes: &'a [u8],
    bit_position: usize,
    bit_len: Option<usize>,
}

impl<'a> BitReader<'a> {
    /// Creates a reader positioned at the first (most significant) input bit.
    #[must_use]
    pub fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            bit_position: 0,
            bit_len: bytes.len().checked_mul(8),
        }
    }

    /// Advances this reader by `bit_count` and returns a reader restricted to
    /// exactly that possibly unaligned window.
    ///
    /// # Errors
    ///
    /// Returns [`BitError`] without advancing when the complete window is not
    /// available or cursor arithmetic overflows.
    pub fn take_bits(&mut self, bit_count: usize) -> Result<Self, BitError> {
        let remaining = self.checked_remaining()?;
        if bit_count > remaining {
            return Err(BitError::EndOfInput {
                requested: bit_count,
                remaining,
            });
        }
        let start = self.bit_position;
        let end = start
            .checked_add(bit_count)
            .ok_or(BitError::LengthOverflow)?;
        self.bit_position = end;
        Ok(Self {
            bytes: self.bytes,
            bit_position: start,
            bit_len: Some(end),
        })
    }

    /// Returns the number of unread bits left in this reader window.
    ///
    /// # Errors
    ///
    /// Returns [`BitError`] when the window length cannot be represented.
    pub fn remaining_bits(&self) -> Result<usize, BitError> {
        self.checked_remaining()
    }

    fn checked_remaining(&self) -> Result<usize, BitError> {
        let bit_len = self.bit_len.ok_or(BitError::LengthOverflow)?;
        bit_len
            .checked_sub(self.bit_position)
            .ok_or(BitError::LengthOverflow)
    }
}

impl BitRead for BitReader<'_> {
    fn read_bit(&mut self) -> Result<bool, BitError> {
        Ok(self.read_bits(1)? != 0)
    }

    fn read_bits(&mut self, n: u8) -> Result<u64, BitError> {
        if n > 64 {
            return Err(BitError::InvalidWidth { width: n });
        }

        let requested = usize::from(n);
        let remaining = self.checked_remaining()?;
        if requested > remaining {
            return Err(BitError::EndOfInput {
                requested,
                remaining,
            });
        }

        let end = self
            .bit_position
            .checked_add(requested)
            .ok_or(BitError::LengthOverflow)?;
        if requested == 0 {
            return Ok(0);
        }

        let bytes = &self.bytes[self.bit_position / 8..end.div_ceil(8)];
        let trailing = (8 - end % 8) % 8;
        let value = match *bytes {
            [a] => u64::from(a) >> trailing,
            [a, b] => u64::from(u16::from_be_bytes([a, b])) >> trailing,
            [a, b, c] => u64::from(u32::from_be_bytes([0, a, b, c])) >> trailing,
            _ => {
                // An unaligned 64-bit field can occupy nine bytes.
                let joined = bytes
                    .iter()
                    .fold(0_u128, |word, &byte| (word << 8) | u128::from(byte));
                (joined >> trailing) as u64
            }
        };
        self.bit_position = end;
        Ok(value & (u64::MAX >> (64 - requested)))
    }

    fn bits_remaining(&self) -> usize {
        self.checked_remaining().unwrap_or(0)
    }

    fn byte_align(&mut self) -> Result<(), BitError> {
        let misalignment = self.bit_position % 8;
        if misalignment == 0 {
            return Ok(());
        }

        let discarded = 8 - misalignment;
        let remaining = self.checked_remaining()?;
        if discarded > remaining {
            return Err(BitError::EndOfInput {
                requested: discarded,
                remaining,
            });
        }
        self.bit_position = self
            .bit_position
            .checked_add(discarded)
            .ok_or(BitError::LengthOverflow)?;
        Ok(())
    }
}
