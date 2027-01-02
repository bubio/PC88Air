//! Integer time and clock-domain conversion for the guest.

use std::num::NonZeroU64;

/// A position on the guest's monotonic timeline.
#[derive(
    bincode::Encode,
    bincode::Decode,
    Clone,
    Copy,
    Debug,
    Default,
    Eq,
    Hash,
    Ord,
    PartialEq,
    PartialOrd,
)]
pub struct GuestTick(u64);

impl GuestTick {
    /// Creates a timestamp from its integer tick value.
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// Returns the integer tick value.
    pub const fn value(self) -> u64 {
        self.0
    }

    /// Advances the timestamp or returns `None` on overflow.
    pub const fn checked_advance(self, ticks: u64) -> Option<Self> {
        match self.0.checked_add(ticks) {
            Some(value) => Some(Self(value)),
            None => None,
        }
    }
}

/// An integer clock conversion that retains its fractional remainder.
#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClockRatio {
    numerator: u64,
    denominator: NonZeroU64,
    remainder: u64,
}

impl ClockRatio {
    /// Starts a conversion at a zero fractional remainder.
    pub const fn new(numerator: u64, denominator: NonZeroU64) -> Self {
        Self {
            numerator,
            denominator,
            remainder: 0,
        }
    }

    /// Returns the output clock multiplier.
    pub const fn numerator(self) -> u64 {
        self.numerator
    }

    /// Returns the nonzero input clock divisor.
    pub const fn denominator(self) -> NonZeroU64 {
        self.denominator
    }

    /// Returns the retained fraction in units of the divisor.
    pub const fn remainder(self) -> u64 {
        self.remainder
    }

    /// Converts a batch of input ticks, retaining any fractional output.
    ///
    /// Returns `None` without changing the remainder if the result exceeds a `u64`.
    pub fn advance(&mut self, ticks: u64) -> Option<u64> {
        let divisor = self.denominator.get();
        if let Some(dividend) = ticks
            .checked_mul(self.numerator)
            .and_then(|value| value.checked_add(self.remainder))
        {
            // Most batches are short, and 32-bit hosts divide `u64` slowly.
            if let (Ok(dividend), Ok(divisor)) = (u32::try_from(dividend), u32::try_from(divisor)) {
                self.remainder = u64::from(dividend % divisor);
                return Some(u64::from(dividend / divisor));
            }
            self.remainder = dividend % divisor;
            return Some(dividend / divisor);
        }
        let dividend = u128::from(ticks) * u128::from(self.numerator) + u128::from(self.remainder);
        let divisor = u128::from(divisor);
        let output = u64::try_from(dividend / divisor).ok()?;
        // The remainder is less than the u64 divisor.
        self.remainder = (dividend % divisor) as u64;
        Some(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ratio_reports_the_terms_it_was_made_from() {
        let ratio = ClockRatio::new(7, NonZeroU64::new(11).unwrap());
        assert_eq!((ratio.numerator(), ratio.denominator().get()), (7, 11));
    }

    #[test]
    fn split_conversion_matches_one_batch_with_the_same_remainder() {
        for (numerator, denominator) in [(1, 2), (2, 1), (7, 11), (44_100, 3_993_624)] {
            let mut whole = ClockRatio::new(numerator, NonZeroU64::new(denominator).unwrap());
            let mut split = whole;
            let sum: u64 = [13, 0, 42, 91_003]
                .into_iter()
                .map(|count| split.advance(count).unwrap())
                .sum();

            assert_eq!(whole.advance(91_058), Some(sum));
            assert_eq!(whole.remainder(), split.remainder());
        }
    }

    #[test]
    fn conversion_is_exact_on_both_sides_of_the_32_bit_range() {
        const LIMIT: u64 = 1 << 32;
        for denominator in [3, LIMIT - 1, LIMIT, LIMIT + 1] {
            for ticks in [LIMIT - 2, LIMIT - 1, LIMIT, LIMIT + 1] {
                let mut ratio = ClockRatio::new(1, NonZeroU64::new(denominator).unwrap());
                assert_eq!(ratio.advance(ticks), Some(ticks / denominator));
                assert_eq!(ratio.remainder(), ticks % denominator);
            }
        }
    }

    #[test]
    fn wide_conversion_retains_the_fraction_when_the_result_fits() {
        let mut ratio = ClockRatio::new(2, NonZeroU64::new(3).unwrap());
        assert_eq!(ratio.advance(1), Some(0));
        assert_eq!(ratio.advance(u64::MAX), Some(u64::MAX / 3 * 2));
        assert_eq!(ratio.remainder(), 2);
    }

    #[test]
    fn failed_conversion_keeps_the_clock_remainder() {
        let mut ratio = ClockRatio::new(3, NonZeroU64::new(2).unwrap());
        assert_eq!(ratio.advance(1), Some(1));
        assert_eq!(ratio.advance(u64::MAX), None);
        assert_eq!(ratio.remainder(), 1);
    }

    #[test]
    fn guest_tick_never_wraps() {
        let tick = GuestTick::new(u64::MAX - 1);
        assert_eq!(
            tick.checked_advance(1).map(GuestTick::value),
            Some(u64::MAX)
        );
        assert_eq!(tick.checked_advance(2), None);
    }
}
