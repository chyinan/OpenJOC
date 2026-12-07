//! Persistent dither for the legacy AC-3 / E-AC-3 Flat7 carrier pair.

const SLOTS_PER_BLOCK: usize = 5;
const MULTIPLIER: u16 = 0x448b;

#[derive(Clone, Copy, Debug)]
pub(crate) struct PairedDitherBank([u16; 30]);

impl Default for PairedDitherBank {
    fn default() -> Self {
        let mut state = 1;
        Self(std::array::from_fn(|_| {
            let seed = step(state, 1);
            state = step(seed, 1);
            seed
        }))
    }
}

impl PairedDitherBank {
    pub(crate) fn fill(&mut self, block: usize, channel: usize, samples: &mut [f64]) {
        let state = &mut self.0[block * SLOTS_PER_BLOCK + channel];
        for sample in samples {
            let first = step(*state, 3);
            let second = step(first, 3);
            *state = second;
            let average = (i32::from(i16::from_ne_bytes(first.to_ne_bytes()))
                + i32::from(i16::from_ne_bytes(second.to_ne_bytes())))
                >> 1;
            let mantissa = (average * 0x5a82) >> 15;
            *sample = f64::from(mantissa) / 32768.0;
        }
    }
}

fn step(state: u16, increment: u16) -> u16 {
    increment.wrapping_sub(MULTIPLIER.wrapping_mul(state))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dither_stays_with_its_slot_across_calls() {
        let mut bank = PairedDitherBank::default();
        let mut first = [0.0; 3];
        bank.fill(0, 0, &mut first);
        let mut second = [0.0; 2];
        bank.fill(0, 0, &mut second);

        let mut uninterrupted = PairedDitherBank::default();
        let mut all = [0.0; 5];
        uninterrupted.fill(0, 0, &mut all);
        assert_eq!(all, [first[0], first[1], first[2], second[0], second[1]]);

        let mut other_slot = [0.0; 3];
        bank.fill(1, 0, &mut other_slot);
        let mut fresh = [0.0; 3];
        PairedDitherBank::default().fill(1, 0, &mut fresh);
        assert_eq!(other_slot, fresh);
    }
}
