//! Exact numbers (spec §5): quantities are big integers of base units, costs and values are exact
//! ratios, and rounding for people happens only at output (§16). No floating point anywhere.
//!
//! Where the engine divides a cost into parts, each part is kept to [`COST_DECIMALS`] decimals of
//! its currency, and a part that completes the whole takes exactly what's left: conservation stays
//! exact by construction, and an AVG pool's cost no longer grows without bound (§5, §8.1).

use crate::fact::Decimal;
use num_bigint::BigInt;
use num_integer::Integer;
use num_rational::BigRational;
use num_traits::{One, Signed, Zero};
use std::cmp::Reverse;

/// A cost or value in the reporting currency, exact. `None` is an unknown cost: it makes every sum
/// it takes part in unknown.
pub type Cost = Option<BigRational>;

pub fn pow10(n: u32) -> BigInt {
    num_traits::pow(BigInt::from(10), n as usize)
}

/// A decimal as base units of an asset with `scale` decimals, or `None` if it has more
/// significant decimals than the scale (§5). Trailing zeros beyond the scale are accepted: the
/// value is still exactly representable.
pub fn to_units(decimal: &Decimal, scale: u32) -> Option<BigInt> {
    let text = decimal.as_str();
    let (int, frac) = text.split_once('.').unwrap_or((text, ""));
    let frac = frac.trim_end_matches('0');
    let frac_len = u32::try_from(frac.len()).ok()?;
    if frac_len > scale {
        return None;
    }
    let int: BigInt = int.parse().ok()?;
    let frac: BigInt = if frac.is_empty() {
        BigInt::zero()
    } else {
        frac.parse().ok()?
    };
    Some(int * pow10(scale) + frac * pow10(scale - frac_len))
}

/// A decimal's exact value.
pub fn decimal_value(decimal: &Decimal) -> BigRational {
    let text = decimal.as_str();
    let (int, frac) = text.split_once('.').unwrap_or((text, ""));
    let digits: BigInt = format!("{int}{frac}").parse().expect("a checked decimal");
    BigRational::new(digits, pow10(frac.len() as u32))
}

/// Base units as a value in whole units of the asset: `units / 10^scale`.
pub fn units_value(units: &BigInt, scale: u32) -> BigRational {
    BigRational::new(units.clone(), pow10(scale))
}

/// Adds two costs; unknown if either is.
pub fn add(a: &Cost, b: &Cost) -> Cost {
    Some(a.as_ref()? + b.as_ref()?)
}

/// The decimals of its currency a cost divided into parts is kept to (§5).
pub const COST_DECIMALS: u32 = 18;

/// `cost × part / whole`, rounded half to even to [`COST_DECIMALS`] decimals; unknown if `cost`
/// is.
pub fn share(cost: &Cost, part: &BigInt, whole: &BigInt) -> Cost {
    let c = cost.as_ref()?;
    let exact = c * BigRational::new(part.clone(), whole.clone());
    Some(BigRational::new(
        round_half_even(&exact, COST_DECIMALS),
        pow10(COST_DECIMALS),
    ))
}

/// `cost` divided into `parts` of `whole`: each its [`share`], except that when the parts are
/// the whole, the last part with any weight takes exactly what the others leave, so they sum to
/// `cost` (a part of weight 0 costs exactly 0).
pub fn divide<'a>(
    cost: &Cost,
    parts: impl IntoIterator<Item = &'a BigInt>,
    whole: &BigInt,
) -> Vec<Cost> {
    let parts: Vec<&BigInt> = parts.into_iter().collect();
    let mut out: Vec<Cost> = parts.iter().map(|p| share(cost, p, whole)).collect();
    let sum: BigInt = parts.iter().copied().sum();
    let last = parts.iter().rposition(|p| p.is_positive());
    if &sum == whole
        && let (Some(c), Some(last)) = (cost, last)
    {
        let others: Option<BigRational> = (0..out.len())
            .filter(|&i| i != last)
            .map(|i| out[i].clone())
            .sum();
        out[last] = others.map(|o| c - o);
    }
    out
}

/// Rounds a value to `scale` decimals, half to even (the neutral regime's mode, §16). Returns
/// minor units.
pub fn round_half_even(value: &BigRational, scale: u32) -> BigInt {
    let scaled = value * BigRational::from_integer(pow10(scale));
    let floor = scaled.floor();
    let rest = &scaled - &floor;
    let half = BigRational::new(BigInt::one(), BigInt::from(2));
    let floor = floor.to_integer();
    if rest > half || (rest == half && floor.is_odd()) {
        floor + 1
    } else {
        floor
    }
}

/// Splits `total` minor units across `parts` (exact, already in minor units) by largest remainder,
/// ties broken by position, so the results sum to `total` exactly (§5, §16).
///
/// Panics if `total` can't be reached from the floors with at most one extra unit per part: for a
/// `total` that is a rounding of the parts' sum, that never happens.
pub fn allocate(total: &BigInt, parts: &[BigRational]) -> Vec<BigInt> {
    let mut out: Vec<BigInt> = parts.iter().map(|p| p.floor().to_integer()).collect();
    let floors: BigInt = out.iter().sum();
    let extra = total - floors;
    assert!(
        !extra.is_negative() && extra <= BigInt::from(parts.len()),
        "allocate: {total} isn't reachable from the parts"
    );
    let mut order: Vec<usize> = (0..parts.len()).collect();
    order.sort_by_key(|&i| (Reverse(&parts[i] - parts[i].floor()), i));
    let mut extra = extra;
    for i in order {
        if extra.is_zero() {
            break;
        }
        out[i] += 1;
        extra -= 1;
    }
    out
}

/// Splits `total` whole units in proportion to `weights` by largest remainder, ties broken by
/// position (§5). The results sum to `total` exactly.
pub fn apportion(total: &BigInt, weights: &[BigInt]) -> Vec<BigInt> {
    let sum: BigInt = weights.iter().sum();
    assert!(sum.is_positive(), "apportion: weights sum to zero");
    let parts: Vec<BigRational> = weights
        .iter()
        .map(|w| BigRational::new(total * w, sum.clone()))
        .collect();
    allocate(total, &parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dec(t: &str) -> Decimal {
        Decimal::parse(t).unwrap()
    }

    fn r(n: i64, d: i64) -> BigRational {
        BigRational::new(n.into(), d.into())
    }

    #[test]
    fn divided_costs_are_kept_to_18_decimals_and_sum_exactly() {
        let ten = Some(r(10, 1));
        let n = |v: i64| BigInt::from(v);
        let third = Some(BigRational::new(
            BigInt::parse_bytes(b"3333333333333333333", 10).unwrap(),
            pow10(18),
        ));
        // A share alone is rounded half to even to 18 decimals.
        assert_eq!(share(&ten, &n(1), &n(3)), third);
        // Parts that are the whole: the last weighted part takes what's left.
        let parts = divide(&ten, &[n(1), n(1), n(1)], &n(3));
        assert_eq!(parts[..2], [third.clone(), third.clone()]);
        assert_eq!(parts.iter().cloned().sum::<Option<BigRational>>(), ten);
        // A part of weight 0 costs exactly 0, even last.
        let parts = divide(&ten, &[n(1), n(1), n(1), n(0)], &n(3));
        assert_eq!(parts[3], Some(r(0, 1)));
        assert_eq!(parts.iter().cloned().sum::<Option<BigRational>>(), ten);
        // Parts short of the whole are each a share: the rest is the remainder's.
        assert_eq!(divide(&ten, &[n(1)], &n(3)), vec![third]);
        // An unknown cost divides into unknown parts.
        assert_eq!(divide(&None, &[n(1), n(2)], &n(3)), vec![None, None]);
    }

    #[test]
    fn decimals_to_units() {
        assert_eq!(to_units(&dec("1.5"), 2), Some(150.into()));
        assert_eq!(
            to_units(&dec("10000"), 8),
            Some(1_000_000_000_000i64.into())
        );
        assert_eq!(to_units(&dec("1.500"), 1), Some(15.into()));
        assert_eq!(to_units(&dec("1.55"), 1), None);
        assert_eq!(to_units(&dec("0.01"), 2), Some(1.into()));
    }

    #[test]
    fn rounding_is_half_even() {
        assert_eq!(round_half_even(&r(5, 1000), 2), 0.into()); // 0.005 → 0.00
        assert_eq!(round_half_even(&r(15, 1000), 2), 2.into()); // 0.015 → 0.02
        assert_eq!(round_half_even(&r(16, 1000), 2), 2.into());
        assert_eq!(round_half_even(&r(1, 3), 2), 33.into());
        assert_eq!(round_half_even(&r(-15, 1000), 2), (-2).into());
        assert_eq!(round_half_even(&r(-25, 1000), 2), (-2).into());
    }

    #[test]
    fn allocation_sums_exactly() {
        let thirds = vec![r(100, 3); 3];
        assert_eq!(
            allocate(&100.into(), &thirds),
            vec![34.into(), 33.into(), 33.into()]
        );
        assert_eq!(
            apportion(&10.into(), &[1.into(), 1.into(), 1.into()]),
            vec![4.into(), 3.into(), 3.into()]
        );
        assert_eq!(
            apportion(&7.into(), &[3.into(), 0.into()]),
            vec![7.into(), 0.into()]
        );
    }
}
