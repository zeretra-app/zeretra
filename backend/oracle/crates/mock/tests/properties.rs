//! Properties of generated prices, over random seeds, markets and times, with the standard
//! markets: every candle is sane and bounded; answers are deterministic; minutes are continuous;
//! hours and days are their minutes aggregated; paging doesn't change what's returned; a closed
//! candle never changes as time passes, and a forming one keeps its open.

use proptest::prelude::*;
use zeretra_oracle_mock::{Faults, MockExchange, MockMarket, standard_markets};
use zeretra_oracle_source::{CandleRequest, Interval, PriceSource, RawCandle};

/// 2026-01-01 and 2027-01-01, in epoch milliseconds.
const FROM: i64 = 1_767_225_600_000;
const TO: i64 = 1_798_761_600_000;
const MIN: i64 = 60_000;

/// An exact decimal at exactly `scale` decimals, as ticks. Anything else fails the test.
fn ticks(text: &str, scale: u32) -> i128 {
    let (whole, frac) = match text.split_once('.') {
        Some((w, f)) => (w, f),
        None => (text, ""),
    };
    assert_eq!(frac.len(), scale as usize, "{text}: not {scale} decimals");
    assert!(
        !whole.is_empty()
            && whole.bytes().all(|b| b.is_ascii_digit())
            && frac.bytes().all(|b| b.is_ascii_digit()),
        "{text}: not a decimal"
    );
    assert!(
        whole == "0" || !whole.starts_with('0'),
        "{text}: a leading zero"
    );
    format!("{whole}{frac}").parse().expect("digits")
}

struct Parsed {
    open_time: i64,
    open: i128,
    high: i128,
    low: i128,
    close: i128,
    volume: Option<i128>,
}

fn parse(market: &MockMarket, c: &RawCandle) -> Parsed {
    let s = market.price_scale;
    Parsed {
        open_time: c.open_time_ms,
        open: ticks(&c.open, s),
        high: ticks(&c.high, s),
        low: ticks(&c.low, s),
        close: ticks(&c.close, s),
        volume: c.volume.as_ref().map(|v| {
            ticks(
                v,
                market
                    .volume
                    .as_ref()
                    .expect("volume only when the market has it")
                    .scale,
            )
        }),
    }
}

fn page(
    mock: &MockExchange,
    symbol: &str,
    interval: Interval,
    start: i64,
    end: i64,
    limit: u32,
) -> Vec<RawCandle> {
    mock.candles(&CandleRequest {
        symbol: symbol.into(),
        interval,
        start_ms: start,
        end_ms: end,
        limit,
    })
    .expect("no faults configured")
}

fn arb_case() -> impl Strategy<Value = (u64, usize, i64)> {
    (any::<u64>(), 0..standard_markets().len(), FROM..TO)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn every_candle_is_sane_and_bounded((seed, m, now) in arb_case(), back in 1..180i64) {
        let market = &standard_markets()[m];
        let mock = MockExchange::standard(seed, Faults::default(), now).unwrap();
        let swing: i128 = market.levels.iter().map(|l| l.amplitude).sum::<i128>() + market.wick;
        for interval in Interval::ALL {
            // A day aggregates 1,440 minutes: fewer of them keep the test quick.
            let back = if interval == Interval::Day { back.min(10) } else { back };
            let start = now - back * interval.ms();
            let rows = page(&mock, &market.market.symbol, interval, start, now + interval.ms(), 1_000);
            prop_assert!(!rows.is_empty());
            let mut previous = None;
            for row in &rows {
                let c = parse(market, row);
                prop_assert_eq!(c.open_time.rem_euclid(interval.ms()), 0, "aligned");
                prop_assert!(c.open_time >= start && c.open_time <= now, "in range, not after now");
                prop_assert!(previous.is_none_or(|p| p < c.open_time), "oldest first, no repeats");
                previous = Some(c.open_time);
                prop_assert!(c.low >= 1, "positive");
                prop_assert!(c.low <= c.open.min(c.close) && c.high >= c.open.max(c.close));
                prop_assert!(c.low >= market.base_price - swing && c.high <= market.base_price + swing);
                prop_assert_eq!(c.volume.is_some(), market.volume.is_some());
            }
            let last = rows.last().unwrap().open_time_ms;
            prop_assert!(last + interval.ms() > now, "the last candle is the one forming at now");
        }
    }

    #[test]
    fn answers_are_deterministic((seed, m, now) in arb_case()) {
        let symbol = &standard_markets()[m].market.symbol;
        let a = MockExchange::standard(seed, Faults::default(), now).unwrap();
        let b = MockExchange::standard(seed, Faults::default(), now).unwrap();
        // b answers other questions first: nothing it was asked before matters.
        for other in standard_markets() {
            page(&b, &other.market.symbol, Interval::Hour, now - 3_600_000 * 5, now, 100);
        }
        for interval in Interval::ALL {
            let count = if interval == Interval::Day { 3 } else { 30 };
            let start = now - count * interval.ms();
            prop_assert_eq!(
                page(&a, symbol, interval, start, now, 100),
                page(&b, symbol, interval, start, now, 100)
            );
        }
    }

    #[test]
    fn another_seed_gives_other_prices((seed, m, now) in arb_case()) {
        let symbol = &standard_markets()[m].market.symbol;
        let a = MockExchange::standard(seed, Faults::default(), now).unwrap();
        let b = MockExchange::standard(seed.wrapping_add(1), Faults::default(), now).unwrap();
        let start = now - 60 * MIN;
        prop_assert_ne!(page(&a, symbol, Interval::Minute, start, now, 60), page(&b, symbol, Interval::Minute, start, now, 60));
    }

    #[test]
    fn a_minute_opens_at_the_last_ones_close((seed, m, now) in arb_case()) {
        let market = &standard_markets()[m];
        let mock = MockExchange::standard(seed, Faults::default(), now).unwrap();
        let rows = page(&mock, &market.market.symbol, Interval::Minute, now - 120 * MIN, now + MIN, 200);
        for pair in rows.windows(2) {
            prop_assert_eq!(&pair[1].open, &pair[0].close);
        }
    }

    #[test]
    fn hours_and_days_are_their_minutes_aggregated((seed, m, now) in arb_case(), day in any::<bool>()) {
        let market = &standard_markets()[m];
        let symbol = &market.market.symbol;
        let interval = if day { Interval::Day } else { Interval::Hour };
        let mock = MockExchange::standard(seed, Faults::default(), now).unwrap();
        // The last closed candle of the interval, and the minutes in it.
        let open_time = now.div_euclid(interval.ms()) * interval.ms() - interval.ms();
        let coarse = page(&mock, symbol, interval, open_time, open_time + 1, 1);
        prop_assert_eq!(coarse.len(), 1);
        let coarse = parse(market, &coarse[0]);
        let minutes: Vec<_> = page(&mock, symbol, Interval::Minute, open_time, open_time + interval.ms(), 2_000)
            .iter()
            .map(|c| parse(market, c))
            .collect();
        prop_assert_eq!(minutes.len() as i64, interval.ms() / MIN);
        prop_assert_eq!(coarse.open, minutes[0].open);
        prop_assert_eq!(coarse.close, minutes.last().unwrap().close);
        prop_assert_eq!(coarse.high, minutes.iter().map(|c| c.high).max().unwrap());
        prop_assert_eq!(coarse.low, minutes.iter().map(|c| c.low).min().unwrap());
        let summed = minutes.iter().map(|c| c.volume).try_fold(0, |acc, v| v.map(|v| acc + v));
        prop_assert_eq!(coarse.volume, summed);
    }

    #[test]
    fn paging_returns_the_same_candles((seed, m, now) in arb_case(), size in 1..40u32) {
        let symbol = &standard_markets()[m].market.symbol;
        let mock = MockExchange::standard(seed, Faults::default(), now).unwrap();
        let (start, end) = (now - 100 * MIN, now + MIN);
        let whole = page(&mock, symbol, Interval::Minute, start, end, 1_000);
        let mut pages = Vec::new();
        let mut from = start;
        loop {
            let rows = page(&mock, symbol, Interval::Minute, from, end, size);
            let Some(last) = rows.last() else { break };
            from = last.open_time_ms + MIN;
            pages.extend(rows);
        }
        prop_assert_eq!(pages, whole);
    }

    #[test]
    fn a_closed_candle_never_changes_and_a_forming_one_keeps_its_open(
        (seed, m, now) in arb_case(),
        later in 1..(3 * 86_400_000i64),
    ) {
        let symbol = &standard_markets()[m].market.symbol;
        let mock = MockExchange::standard(seed, Faults::default(), now).unwrap();
        for interval in Interval::ALL {
            let start = now - 3 * interval.ms();
            let before = page(&mock, symbol, interval, start, now + 1, 10);
            mock.set_now(now + later);
            let after = page(&mock, symbol, interval, start, now + 1, 10);
            mock.set_now(now);
            prop_assert_eq!(before.len(), after.len());
            let (forming_before, closed_before) = before.split_last().unwrap();
            let (forming_after, closed_after) = after.split_last().unwrap();
            prop_assert_eq!(closed_before, closed_after);
            prop_assert_eq!(&forming_before.open, &forming_after.open);
            if forming_before.open_time_ms + interval.ms() <= now + later {
                // It has closed since: its values now are final, and its volume can only have grown.
                let market = &standard_markets()[m];
                let (b, a) = (parse(market, forming_before), parse(market, forming_after));
                prop_assert!(a.high >= b.high && a.low <= b.low);
                prop_assert!(a.volume >= b.volume);
            }
        }
    }
}
