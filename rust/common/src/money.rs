use crate::{Result, SpreadForgeError};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::ops::{Add, Mul, Sub};

/// A CLOB price, always in [0, 1] (Polymarket quotes probability-space prices in USDC).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Price(Decimal);

impl Price {
    pub fn new(v: Decimal) -> Result<Self> {
        if v < Decimal::ZERO || v > Decimal::ONE {
            return Err(SpreadForgeError::InvalidPrice(v.to_string()));
        }
        Ok(Self(v))
    }

    /// Construct without bounds-checking; only for internal derived values
    /// (e.g. `1 - price`) that are provably in-range.
    pub fn new_unchecked(v: Decimal) -> Self {
        Self(v)
    }

    pub fn raw(self) -> Decimal {
        self.0
    }

    pub fn complement(self) -> Price {
        Price(dec!(1) - self.0)
    }
}

impl fmt::Display for Price {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// An order/fill size, always >= 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Size(Decimal);

impl Size {
    pub fn new(v: Decimal) -> Result<Self> {
        if v < Decimal::ZERO {
            return Err(SpreadForgeError::InvalidSize(v.to_string()));
        }
        Ok(Self(v))
    }

    pub fn zero() -> Self {
        Self(Decimal::ZERO)
    }

    pub fn raw(self) -> Decimal {
        self.0
    }

    pub fn is_zero(self) -> bool {
        self.0.is_zero()
    }
}

impl fmt::Display for Size {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl Add for Size {
    type Output = Size;
    fn add(self, rhs: Size) -> Size {
        Size(self.0 + rhs.0)
    }
}

impl Sub for Size {
    type Output = Size;
    fn sub(self, rhs: Size) -> Size {
        Size((self.0 - rhs.0).max(Decimal::ZERO))
    }
}

impl Mul<Price> for Size {
    type Output = Decimal;
    fn mul(self, rhs: Price) -> Decimal {
        self.0 * rhs.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn price_rejects_out_of_range() {
        assert!(Price::new(dec!(1.5)).is_err());
        assert!(Price::new(dec!(-0.1)).is_err());
        assert!(Price::new(dec!(0.5)).is_ok());
    }

    #[test]
    fn price_complement_sums_to_one() {
        let p = Price::new(dec!(0.37)).unwrap();
        assert_eq!(p.raw() + p.complement().raw(), dec!(1));
    }

    #[test]
    fn size_rejects_negative() {
        assert!(Size::new(dec!(-1)).is_err());
    }

    #[test]
    fn size_sub_floors_at_zero() {
        let a = Size::new(dec!(1)).unwrap();
        let b = Size::new(dec!(5)).unwrap();
        assert_eq!((a - b).raw(), Decimal::ZERO);
    }
}
