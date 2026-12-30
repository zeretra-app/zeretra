//! Generated prices. A market's price at any millisecond is its base plus a noise term per level:
//! each level hashes a value in `[-amplitude, amplitude]` at every multiple of its period and
//! interpolates linearly between them, in integers. So the price is a pure function of (seed,
//! market, time), bounded by `base ± Σ amplitudes`, and continuous: a minute's close is the next
//! minute's open. A closed 1m candle is the price at its open and at its close, widened by hashed
//! wicks; coarser candles aggregate the 1m ones.

use crate::hash::{Tag, mix, signed, unsigned};
use crate::{Gap, Revision};
use zeretra_oracle_source::{Interval, Market, RawCandle};

/// One noise level: a value every `period_ms`, at most `amplitude` ticks either way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Level {
    pub period_ms: i64,
    pub amplitude: i128,
}

/// Volume per 1m candle: between one unit and `max`, at `scale` decimals.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeSpec {
    pub scale: u32,
    pub max: i128,
}

/// A generated market.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MockMarket {
    pub market: Market,
    /// No candle opens before this.
    pub listed_at_ms: i64,
    /// Decimals in its prices: a tick is `10^-price_scale` of the quote.
    pub price_scale: u32,
    /// The price the noise moves around, in ticks.
    pub base_price: i128,
    pub levels: Vec<Level>,
    /// The most a 1m candle's high or low reaches past its open and close, in ticks.
    pub wick: i128,
    /// None: the market reports no volume.
    pub volume: Option<VolumeSpec>,
}

impl MockMarket {
    /// Refuses a market whose prices could reach zero, or that the contract can't name.
    pub fn check(&self) -> Result<(), String> {
        let symbol = &self.market.symbol;
        let symbol_ok = !symbol.is_empty()
            && symbol.len() <= 64
            && symbol
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-');
        if !symbol_ok {
            return Err(format!(
                "market symbol {symbol:?} isn't [A-Za-z0-9._-]{{1,64}}"
            ));
        }
        if self.price_scale > 18 {
            return Err(format!("{symbol}: price scale over 18"));
        }
        if self.levels.len() > 200 {
            return Err(format!("{symbol}: more than 200 levels"));
        }
        if self
            .levels
            .iter()
            .any(|l| l.period_ms <= 0 || l.amplitude < 0)
            || self.wick < 0
        {
            return Err(format!(
                "{symbol}: a period isn't positive, or an amplitude is negative"
            ));
        }
        let swing: i128 = self.levels.iter().map(|l| l.amplitude).sum::<i128>() + self.wick;
        if self.base_price - swing < 1 {
            return Err(format!(
                "{symbol}: base price minus every amplitude and the wick is under one tick"
            ));
        }
        if self
            .volume
            .as_ref()
            .is_some_and(|v| v.max < 1 || v.scale > 18)
        {
            return Err(format!(
                "{symbol}: volume max under one unit, or scale over 18"
            ));
        }
        Ok(())
    }
}

/// A 1m candle, in ticks (volume in volume units).
#[derive(Clone, Copy, Debug)]
struct Ticks {
    open: i128,
    high: i128,
    low: i128,
    close: i128,
    volume: Option<i128>,
}

/// One market as of `now`, with the faults that apply to it.
pub struct View<'a> {
    pub seed: u64,
    pub market: &'a MockMarket,
    pub gaps: Vec<&'a Gap>,
    /// Only those in force at `now`.
    pub revisions: Vec<&'a Revision>,
    pub now: i64,
}

impl View<'_> {
    fn symbol(&self) -> &str {
        &self.market.market.symbol
    }

    fn hash(&self, tag: Tag, index: i64) -> u64 {
        mix(self.seed, self.symbol(), tag, index)
    }

    /// The price at `t`, in ticks.
    fn price(&self, t: i64) -> i128 {
        let mut price = self.market.base_price;
        for (k, level) in self.market.levels.iter().enumerate() {
            let p = level.period_ms;
            let i = t.div_euclid(p);
            let r = i128::from(t.rem_euclid(p));
            let tag = Tag::Level(k as u8);
            let u0 = signed(self.hash(tag, i), level.amplitude);
            let u1 = signed(self.hash(tag, i + 1), level.amplitude);
            price += (u0 * (i128::from(p) - r) + u1 * r).div_euclid(i128::from(p));
        }
        price
    }

    fn exists(&self, minute: i64) -> bool {
        minute >= self.market.listed_at_ms
            && !self
                .gaps
                .iter()
                .any(|g| g.start_ms <= minute && minute < g.end_ms)
    }

    /// The 1m candle opening at `minute`, as of `now`: closed, or still forming.
    fn minute(&self, minute: i64) -> Option<Ticks> {
        if minute > self.now || !self.exists(minute) {
            return None;
        }
        let length = Interval::Minute.ms();
        let index = minute.div_euclid(length);
        let open = self.price(minute);
        let full_volume = self
            .market
            .volume
            .as_ref()
            .map(|v| 1 + unsigned(self.hash(Tag::Volume, index), v.max - 1));
        if minute + length > self.now {
            // Forming: only what's happened so far, no wicks yet. The price so far lies on the line
            // from the open to the final close, so a forming candle never reaches past the range
            // it closes with. (The price at the exact millisecond could, by a tick of rounding
            // per level.)
            let elapsed = i128::from(self.now - minute);
            let length = i128::from(length);
            let close =
                open + (self.price(minute + Interval::Minute.ms()) - open) * elapsed / length;
            return Some(Ticks {
                open,
                high: open.max(close),
                low: open.min(close),
                close,
                volume: full_volume.map(|v| v * elapsed / length),
            });
        }
        let mut close = self.price(minute + length);
        let wick_high = unsigned(self.hash(Tag::WickHigh, index), self.market.wick);
        let wick_low = unsigned(self.hash(Tag::WickLow, index), self.market.wick);
        let mut high = open.max(close) + wick_high;
        let mut low = (open.min(close) - wick_low).max(1);
        for revision in self.revisions.iter().filter(|r| r.minute_ms == minute) {
            close = (close + revision.close_delta).max(1);
            high = high.max(close);
            low = low.min(close);
        }
        Some(Ticks {
            open,
            high,
            low,
            close,
            volume: full_volume,
        })
    }

    /// The candle opening at `open_time`, aggregated from the minutes in it so far.
    fn candle(&self, interval: Interval, open_time: i64) -> Option<RawCandle> {
        let minute = Interval::Minute.ms();
        let end = (open_time + interval.ms()).min(self.now + 1);
        let mut total: Option<Ticks> = None;
        let mut t = open_time;
        while t < end {
            if let Some(m) = self.minute(t) {
                total = Some(match total {
                    None => m,
                    Some(acc) => Ticks {
                        open: acc.open,
                        high: acc.high.max(m.high),
                        low: acc.low.min(m.low),
                        close: m.close,
                        volume: acc.volume.zip(m.volume).map(|(a, b)| a + b),
                    },
                });
            }
            t += minute;
        }
        let ticks = total?;
        let scale = self.market.price_scale;
        Some(RawCandle {
            open_time_ms: open_time,
            open: decimal(ticks.open, scale),
            high: decimal(ticks.high, scale),
            low: decimal(ticks.low, scale),
            close: decimal(ticks.close, scale),
            volume: ticks
                .volume
                .zip(self.market.volume.as_ref())
                .map(|(v, spec)| decimal(v, spec.scale)),
        })
    }

    /// The candles opening in `[start, end)` and no later than `now`, oldest first, at most `limit`.
    pub fn page(&self, interval: Interval, start: i64, end: i64, limit: usize) -> Vec<RawCandle> {
        let length = interval.ms();
        let aligned = |t: i64| t.div_euclid(length) * length;
        // The first open time at or after start, skipping to the listing: nothing opens before.
        let first_at_start = aligned(start)
            + if start.rem_euclid(length) == 0 {
                0
            } else {
                length
            };
        let mut t = first_at_start.max(aligned(self.market.listed_at_ms));
        let mut rows = Vec::new();
        while t < end && t <= self.now && rows.len() < limit {
            if let Some(candle) = self.candle(interval, t) {
                rows.push(candle);
            }
            t += length;
        }
        rows
    }
}

/// Ticks as an exact decimal string at `scale` decimals.
fn decimal(ticks: i128, scale: u32) -> String {
    debug_assert!(ticks >= 0, "prices and volumes are never negative");
    if scale == 0 {
        return ticks.to_string();
    }
    let unit = 10_i128.pow(scale);
    format!(
        "{}.{:0width$}",
        ticks / unit,
        ticks % unit,
        width = scale as usize
    )
}

#[cfg(test)]
mod tests {
    use super::decimal;

    #[test]
    fn decimals_keep_every_digit() {
        assert_eq!(decimal(8_425_570, 2), "84255.70");
        assert_eq!(decimal(5, 2), "0.05");
        assert_eq!(decimal(108_412, 5), "1.08412");
        assert_eq!(decimal(0, 8), "0.00000000");
        assert_eq!(decimal(42, 0), "42");
    }
}
