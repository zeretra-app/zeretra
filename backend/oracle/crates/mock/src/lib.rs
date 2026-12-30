//! A mock exchange: the oracle's first [`PriceSource`] (`docs/architecture.md` §7.1, decision 35).
//! It answers like a generic exchange API (market symbols, pages, a forming last candle), not like
//! any real exchange's wire format.
//!
//! - **Deterministic:** a price is a pure function of (seed, market, time), in exact integer ticks:
//!   no clock, no generator state, no floating point. Its only state is the time it's told it is
//!   ([`MockExchange::set_now`]) and a call counter for faults.
//! - **Intervals agree:** 1h and 1d candles are aggregated from 1m ones.
//! - **Faults on demand** ([`Faults`]): gaps, revisions, page limits, repeated and reversed rows,
//!   corrupt values, rate limits and failing calls.
//! - **Fixtures:** [`MockExchange::fixtures`] answers from given candles instead.
//!
//! **Never in production.** It's its own crate so that a production build only gets it by
//! depending on it, and the oracle's server takes it only behind a `mock` feature that release
//! builds don't enable, refusing it under a production configuration.

mod generate;
mod hash;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use zeretra_oracle_source::{CandleRequest, Interval, Market, PriceSource, RawCandle, SourceError};

pub use generate::{Level, MockMarket, VolumeSpec};

/// 2020-01-01T00:00:00Z: when the standard markets list.
pub const STANDARD_LISTING_MS: i64 = 1_577_836_800_000;

/// Faults the mock produces on demand. The default is none.
#[derive(Clone, Debug, Default)]
pub struct Faults {
    /// Minutes with no candle: no 1m candle opens in a gap, and coarser candles aggregate only the
    /// minutes left. A coarser candle with none left isn't there.
    pub gaps: Vec<Gap>,
    /// 1m candles whose values change once `now` reaches a time.
    pub revisions: Vec<Revision>,
    /// Candles returned with a corrupt value.
    pub corruptions: Vec<Corruption>,
    /// The most candles one call returns, whatever the request's limit.
    pub max_page: Option<u32>,
    /// Every row returned twice.
    pub duplicate_rows: bool,
    /// Rows newest first instead of oldest first.
    pub newest_first: bool,
    /// Every Nth call (counting every call, from 1) is rate limited.
    pub rate_limit_every: Option<u64>,
    /// What a rate-limited call says to wait.
    pub retry_after_ms: u64,
    /// Calls (counted as above) that fail as unavailable.
    pub failing_calls: BTreeSet<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gap {
    pub symbol: String,
    /// The first minute missing, and the end of the gap (exclusive), in epoch milliseconds.
    pub start_ms: i64,
    pub end_ms: i64,
}

/// A 1m candle the source later reports differently: from `from_ms` on, its close is moved by
/// `close_delta` ticks (never below one tick), and its high and low widen to include it. Coarser
/// candles holding it change with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Revision {
    pub symbol: String,
    pub minute_ms: i64,
    pub from_ms: i64,
    pub close_delta: i128,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Corruption {
    pub symbol: String,
    pub interval: Interval,
    pub open_time_ms: i64,
    pub kind: CorruptionKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CorruptionKind {
    /// The low is zero.
    ZeroLow,
    /// High and low swapped, so the high is below the low.
    HighBelowLow,
    /// The close written with an exponent (`84255.70e0`): not a decimal the oracle accepts.
    ExponentClose,
}

enum Prices {
    Generated {
        seed: u64,
        markets: Vec<MockMarket>,
    },
    Fixtures {
        markets: Vec<Market>,
        candles: BTreeMap<(String, Interval), Vec<RawCandle>>,
    },
}

/// The mock exchange. See the crate's documentation.
pub struct MockExchange {
    name: String,
    prices: Prices,
    faults: Faults,
    now_ms: AtomicI64,
    calls: AtomicU64,
}

impl MockExchange {
    /// Prices generated from `seed` for `markets`. `name` is the oracle's name for the source.
    pub fn generated(
        name: &str,
        seed: u64,
        markets: Vec<MockMarket>,
        faults: Faults,
        now_ms: i64,
    ) -> Result<Self, String> {
        check_name(name)?;
        let mut symbols = BTreeSet::new();
        for market in &markets {
            market.check()?;
            if !symbols.insert(market.market.symbol.clone()) {
                return Err(format!("market {} listed twice", market.market.symbol));
            }
        }
        check_faults(&faults)?;
        Ok(Self::new(
            name,
            Prices::Generated { seed, markets },
            faults,
            now_ms,
        ))
    }

    /// The standard universe: BTCUSD, ETHUSD and ETHUSDT (prices to 2 decimals) and EURUSD (to 5,
    /// no volume), listed from 2020-01-01, named `mock`.
    pub fn standard(seed: u64, faults: Faults, now_ms: i64) -> Result<Self, String> {
        Self::generated("mock", seed, standard_markets(), faults, now_ms)
    }

    /// Candles given per market and interval, returned as they are when they open in the requested
    /// range and no later than `now`. Nothing is generated, aggregated or kept from forming: a
    /// fixture is exactly what the source says. Faults apply, except gaps and revisions (leave
    /// candles out, or swap fixtures, instead).
    pub fn fixtures(
        name: &str,
        markets: Vec<Market>,
        candles: BTreeMap<(String, Interval), Vec<RawCandle>>,
        faults: Faults,
        now_ms: i64,
    ) -> Result<Self, String> {
        check_name(name)?;
        check_faults(&faults)?;
        if !faults.gaps.is_empty() || !faults.revisions.is_empty() {
            return Err("fixtures take no gaps or revisions".into());
        }
        let mut candles = candles;
        for ((symbol, _), rows) in candles.iter_mut() {
            if !markets.iter().any(|m| &m.symbol == symbol) {
                return Err(format!("fixture candles for unlisted market {symbol}"));
            }
            rows.sort_by_key(|c| c.open_time_ms);
        }
        Ok(Self::new(
            name,
            Prices::Fixtures { markets, candles },
            faults,
            now_ms,
        ))
    }

    fn new(name: &str, prices: Prices, faults: Faults, now_ms: i64) -> Self {
        Self {
            name: name.to_owned(),
            prices,
            faults,
            now_ms: AtomicI64::new(now_ms),
            calls: AtomicU64::new(0),
        }
    }

    /// The time the mock answers as of, in epoch milliseconds.
    pub fn now(&self) -> i64 {
        self.now_ms.load(Ordering::SeqCst)
    }

    /// Moves the mock's time, either way.
    pub fn set_now(&self, now_ms: i64) {
        self.now_ms.store(now_ms, Ordering::SeqCst);
    }

    /// How many calls it has answered, failed ones included.
    pub fn calls(&self) -> u64 {
        self.calls.load(Ordering::SeqCst)
    }

    /// Counts a call and applies the call faults.
    fn call(&self) -> Result<(), SourceError> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if self.faults.failing_calls.contains(&n) {
            return Err(SourceError::Unavailable(format!("call {n} fails")));
        }
        if self
            .faults
            .rate_limit_every
            .is_some_and(|every| n.is_multiple_of(every))
        {
            return Err(SourceError::RateLimited {
                retry_after_ms: self.faults.retry_after_ms,
            });
        }
        Ok(())
    }

    fn rows(
        &self,
        request: &CandleRequest,
        limit: usize,
        now: i64,
    ) -> Result<Vec<RawCandle>, SourceError> {
        match &self.prices {
            Prices::Generated { seed, markets } => {
                let market = markets
                    .iter()
                    .find(|m| m.market.symbol == request.symbol)
                    .ok_or_else(|| SourceError::UnknownMarket(request.symbol.clone()))?;
                let view = generate::View {
                    seed: *seed,
                    market,
                    gaps: self
                        .faults
                        .gaps
                        .iter()
                        .filter(|g| g.symbol == request.symbol)
                        .collect(),
                    revisions: self
                        .faults
                        .revisions
                        .iter()
                        .filter(|r| r.symbol == request.symbol && now >= r.from_ms)
                        .collect(),
                    now,
                };
                Ok(view.page(request.interval, request.start_ms, request.end_ms, limit))
            }
            Prices::Fixtures { markets, candles } => {
                if !markets.iter().any(|m| m.symbol == request.symbol) {
                    return Err(SourceError::UnknownMarket(request.symbol.clone()));
                }
                let rows = candles
                    .get(&(request.symbol.clone(), request.interval))
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                Ok(rows
                    .iter()
                    .filter(|c| {
                        c.open_time_ms >= request.start_ms
                            && c.open_time_ms < request.end_ms
                            && c.open_time_ms <= now
                    })
                    .take(limit)
                    .cloned()
                    .collect())
            }
        }
    }
}

impl PriceSource for MockExchange {
    fn name(&self) -> &str {
        &self.name
    }

    fn markets(&self) -> Result<Vec<Market>, SourceError> {
        self.call()?;
        Ok(match &self.prices {
            Prices::Generated { markets, .. } => markets.iter().map(|m| m.market.clone()).collect(),
            Prices::Fixtures { markets, .. } => markets.clone(),
        })
    }

    fn candles(&self, request: &CandleRequest) -> Result<Vec<RawCandle>, SourceError> {
        self.call()?;
        if request.limit == 0 {
            return Err(SourceError::BadRequest("limit is zero".into()));
        }
        if request.start_ms >= request.end_ms {
            return Err(SourceError::BadRequest("the range is empty".into()));
        }
        let limit = self
            .faults
            .max_page
            .map_or(request.limit, |cap| cap.min(request.limit)) as usize;
        let mut rows = self.rows(request, limit, self.now())?;
        for corruption in &self.faults.corruptions {
            if corruption.symbol != request.symbol || corruption.interval != request.interval {
                continue;
            }
            for row in rows
                .iter_mut()
                .filter(|r| r.open_time_ms == corruption.open_time_ms)
            {
                corrupt(row, corruption.kind);
            }
        }
        if self.faults.newest_first {
            rows.reverse();
        }
        if self.faults.duplicate_rows {
            rows = rows.into_iter().flat_map(|r| [r.clone(), r]).collect();
        }
        Ok(rows)
    }
}

fn corrupt(row: &mut RawCandle, kind: CorruptionKind) {
    match kind {
        CorruptionKind::ZeroLow => row.low = "0".into(),
        CorruptionKind::HighBelowLow => std::mem::swap(&mut row.high, &mut row.low),
        CorruptionKind::ExponentClose => row.close = format!("{}e0", row.close),
    }
}

fn check_name(name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if ok {
        Ok(())
    } else {
        Err(format!(
            "source name {name:?} isn't lower-case letters, digits and _"
        ))
    }
}

fn check_faults(faults: &Faults) -> Result<(), String> {
    if faults.rate_limit_every.is_some_and(|n| n < 2) {
        return Err("rate_limit_every under 2 would refuse every call".into());
    }
    if faults.max_page == Some(0) {
        return Err("max_page of zero returns nothing".into());
    }
    for gap in &faults.gaps {
        if gap.start_ms >= gap.end_ms {
            return Err(format!("empty gap for {}", gap.symbol));
        }
    }
    for revision in &faults.revisions {
        if revision.minute_ms.rem_euclid(Interval::Minute.ms()) != 0 {
            return Err(format!("revision of {} not at a minute", revision.symbol));
        }
    }
    Ok(())
}

/// The standard markets (see [`MockExchange::standard`]).
#[allow(
    clippy::inconsistent_digit_grouping,
    reason = "prices in ticks: the last group is the decimals, so 84_000_00 reads 84000.00"
)]
pub fn standard_markets() -> Vec<MockMarket> {
    let market = |symbol: &str, base: &str, quote: &str| Market {
        symbol: symbol.into(),
        base: base.into(),
        quote: quote.into(),
    };
    let levels = |month: i128, day: i128, hour: i128, minute: i128| {
        vec![
            Level {
                period_ms: 30 * Interval::Day.ms(),
                amplitude: month,
            },
            Level {
                period_ms: Interval::Day.ms(),
                amplitude: day,
            },
            Level {
                period_ms: Interval::Hour.ms(),
                amplitude: hour,
            },
            Level {
                period_ms: Interval::Minute.ms(),
                amplitude: minute,
            },
        ]
    };
    vec![
        MockMarket {
            market: market("BTCUSD", "BTC", "USD"),
            listed_at_ms: STANDARD_LISTING_MS,
            price_scale: 2,
            base_price: 84_000_00,
            levels: levels(10_000_00, 2_000_00, 400_00, 30_00),
            wick: 15_00,
            volume: Some(VolumeSpec {
                scale: 8,
                max: 5_00000000,
            }),
        },
        MockMarket {
            market: market("ETHUSD", "ETH", "USD"),
            listed_at_ms: STANDARD_LISTING_MS,
            price_scale: 2,
            base_price: 2_200_00,
            levels: levels(300_00, 80_00, 15_00, 1_50),
            wick: 75,
            volume: Some(VolumeSpec {
                scale: 8,
                max: 80_00000000,
            }),
        },
        MockMarket {
            market: market("ETHUSDT", "ETH", "USDT"),
            listed_at_ms: STANDARD_LISTING_MS,
            price_scale: 2,
            base_price: 2_201_50,
            levels: levels(300_00, 80_00, 15_00, 1_50),
            wick: 75,
            volume: Some(VolumeSpec {
                scale: 8,
                max: 120_00000000,
            }),
        },
        MockMarket {
            market: market("EURUSD", "EUR", "USD"),
            listed_at_ms: STANDARD_LISTING_MS,
            price_scale: 5,
            base_price: 1_08500,
            levels: levels(2_000, 600, 120, 10),
            wick: 5,
            volume: None,
        },
    ]
}
