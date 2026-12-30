//! What the oracle asks of a price source (`docs/architecture.md` §7.1): its markets, and a
//! market's candles for an interval and a time range, one page per call. A source answers the way
//! exchanges do: times in epoch milliseconds, prices as the decimal text it sent, and the last
//! candle possibly still forming. Everything else (mapping markets to assets, checking candles,
//! keeping only closed ones, paging) is the oracle's, so every source is held to the same rules.
//!
//! The trait is synchronous: the first source is an in-memory mock. Whether network adapters keep
//! it, or it becomes async, is decided with the first real one.

use std::fmt;

/// A candle's length. The oracle stores 1m, 1h and 1d (contract `candle/1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Interval {
    Minute,
    Hour,
    Day,
}

impl Interval {
    pub const ALL: [Interval; 3] = [Interval::Minute, Interval::Hour, Interval::Day];

    /// The length in milliseconds.
    pub const fn ms(self) -> i64 {
        match self {
            Interval::Minute => 60_000,
            Interval::Hour => 3_600_000,
            Interval::Day => 86_400_000,
        }
    }

    /// As the contract writes it: `1m`, `1h`, `1d`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Interval::Minute => "1m",
            Interval::Hour => "1h",
            Interval::Day => "1d",
        }
    }
}

impl fmt::Display for Interval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A market as the source lists it, in the source's own names. Mapping these to global asset IDs
/// is the oracle's table, never the source's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Market {
    pub symbol: String,
    pub base: String,
    pub quote: String,
}

/// One candle as the source gave it. Nothing here is checked: prices are the source's text, which
/// may not even be a decimal, and the candle may still be forming.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawCandle {
    /// When it opens, in epoch milliseconds (UTC).
    pub open_time_ms: i64,
    pub open: String,
    pub high: String,
    pub low: String,
    pub close: String,
    /// How much of the base traded, when the source says.
    pub volume: Option<String>,
}

/// A page of a market's candles: those opening in `[start_ms, end_ms)`, oldest first, at most
/// `limit` (a source may cap it lower). The next page starts after the last candle returned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandleRequest {
    pub symbol: String,
    pub interval: Interval,
    pub start_ms: i64,
    pub end_ms: i64,
    pub limit: u32,
}

/// Why a call failed. Each is a whole call failing: a source never returns part of a page with an
/// error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceError {
    /// Called too often: try again no sooner than `retry_after_ms` from now.
    RateLimited { retry_after_ms: u64 },
    /// The source is down or answered with an error; retrying later may work.
    Unavailable(String),
    /// The source doesn't list this market.
    UnknownMarket(String),
    /// The request itself is wrong (an empty range, a zero limit); retrying won't help.
    BadRequest(String),
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SourceError::RateLimited { retry_after_ms } => {
                write!(f, "rate limited: retry after {retry_after_ms} ms")
            }
            SourceError::Unavailable(why) => write!(f, "unavailable: {why}"),
            SourceError::UnknownMarket(symbol) => write!(f, "unknown market {symbol}"),
            SourceError::BadRequest(why) => write!(f, "bad request: {why}"),
        }
    }
}

impl std::error::Error for SourceError {}

/// A price source.
pub trait PriceSource {
    /// The oracle's name for it: `candle/1`'s `source` (lower-case letters, digits, `_`).
    fn name(&self) -> &str;

    /// Every market it lists.
    fn markets(&self) -> Result<Vec<Market>, SourceError>;

    /// One page of a market's candles.
    fn candles(&self, request: &CandleRequest) -> Result<Vec<RawCandle>, SourceError>;
}
