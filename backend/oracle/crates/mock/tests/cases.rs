//! Hand-worked cases: markets simple enough that every value is known without the generator (no
//! noise levels, no wicks), then each fault and each refusal.

#![allow(
    clippy::inconsistent_digit_grouping,
    reason = "prices in ticks: the last group is the decimals"
)]

use std::collections::{BTreeMap, BTreeSet};
use zeretra_oracle_mock::{
    Corruption, CorruptionKind, Faults, Gap, MockExchange, MockMarket, Revision, VolumeSpec,
};
use zeretra_oracle_source::{CandleRequest, Interval, Market, PriceSource, RawCandle, SourceError};

/// 2026-03-02T00:00:00Z.
const DAY: i64 = 1_772_409_600_000;
const MIN: i64 = 60_000;
const HOUR: i64 = 3_600_000;
/// 2026-03-02T14:00:00Z.
const T14: i64 = DAY + 14 * HOUR;

/// A market that never moves: 84000.00, with one base unit of volume per minute.
fn flat() -> MockMarket {
    MockMarket {
        market: Market {
            symbol: "FLAT".into(),
            base: "BTC".into(),
            quote: "USD".into(),
        },
        listed_at_ms: DAY,
        price_scale: 2,
        base_price: 84_000_00,
        levels: vec![],
        wick: 0,
        volume: Some(VolumeSpec { scale: 8, max: 1 }),
    }
}

fn exchange(faults: Faults, now: i64) -> MockExchange {
    MockExchange::generated("mock", 7, vec![flat()], faults, now).expect("a valid mock")
}

fn request(interval: Interval, start_ms: i64, end_ms: i64, limit: u32) -> CandleRequest {
    CandleRequest {
        symbol: "FLAT".into(),
        interval,
        start_ms,
        end_ms,
        limit,
    }
}

fn row(open_time_ms: i64, o: &str, h: &str, l: &str, c: &str, v: &str) -> RawCandle {
    RawCandle {
        open_time_ms,
        open: o.into(),
        high: h.into(),
        low: l.into(),
        close: c.into(),
        volume: Some(v.into()),
    }
}

fn flat_minute(open_time_ms: i64) -> RawCandle {
    let p = "84000.00";
    row(open_time_ms, p, p, p, p, "0.00000001")
}

#[test]
fn a_flat_market_gives_its_base_price_and_one_unit_a_minute() {
    let mock = exchange(Faults::default(), T14 + 3 * MIN);
    let page = mock
        .candles(&request(Interval::Minute, T14, T14 + 3 * MIN, 10))
        .unwrap();
    assert_eq!(
        page,
        vec![
            flat_minute(T14),
            flat_minute(T14 + MIN),
            flat_minute(T14 + 2 * MIN)
        ]
    );
}

#[test]
fn an_hour_sums_its_sixty_minutes_of_volume() {
    let mock = exchange(Faults::default(), T14 + HOUR);
    let page = mock
        .candles(&request(Interval::Hour, T14, T14 + HOUR, 10))
        .unwrap();
    let p = "84000.00";
    assert_eq!(page, vec![row(T14, p, p, p, p, "0.00000060")]);
}

#[test]
fn a_forming_candle_has_the_volume_traded_so_far() {
    // 14:02:30: the 14:02 minute is half done, and half of one base unit floors to zero.
    let mock = exchange(Faults::default(), T14 + 2 * MIN + 30_000);
    let page = mock
        .candles(&request(Interval::Minute, T14, T14 + 10 * MIN, 10))
        .unwrap();
    let p = "84000.00";
    assert_eq!(
        page.len(),
        3,
        "14:00, 14:01, and 14:02 forming; nothing after now"
    );
    assert_eq!(page[2], row(T14 + 2 * MIN, p, p, p, p, "0.00000000"));
    // The forming hour so far: 150 s, so two closed minutes and one at zero.
    let hour = mock
        .candles(&request(Interval::Hour, T14, T14 + HOUR, 10))
        .unwrap();
    assert_eq!(hour, vec![row(T14, p, p, p, p, "0.00000002")]);
}

#[test]
fn a_range_starting_mid_candle_starts_at_the_next_one() {
    let mock = exchange(Faults::default(), T14 + 5 * MIN);
    let page = mock
        .candles(&request(Interval::Minute, T14 + 1, T14 + 3 * MIN, 10))
        .unwrap();
    let times: Vec<_> = page.iter().map(|c| c.open_time_ms).collect();
    assert_eq!(times, vec![T14 + MIN, T14 + 2 * MIN]);
}

#[test]
fn nothing_opens_before_the_listing() {
    let mock = exchange(Faults::default(), DAY + 2 * MIN);
    let page = mock
        .candles(&request(Interval::Minute, 0, DAY + 2 * MIN, 10))
        .unwrap();
    let times: Vec<_> = page.iter().map(|c| c.open_time_ms).collect();
    assert_eq!(times, vec![DAY, DAY + MIN]);
}

#[test]
fn a_revision_changes_a_close_only_from_its_time() {
    let faults = Faults {
        revisions: vec![Revision {
            symbol: "FLAT".into(),
            minute_ms: T14 + MIN,
            from_ms: T14 + 10 * MIN,
            close_delta: 5,
        }],
        ..Faults::default()
    };
    let mock = exchange(faults, T14 + 5 * MIN);
    let minutes = request(Interval::Minute, T14 + MIN, T14 + 2 * MIN, 10);
    assert_eq!(
        mock.candles(&minutes).unwrap(),
        vec![flat_minute(T14 + MIN)],
        "before 14:10"
    );

    mock.set_now(T14 + HOUR);
    let p = "84000.00";
    let revised = row(T14 + MIN, p, "84000.05", p, "84000.05", "0.00000001");
    assert_eq!(mock.candles(&minutes).unwrap(), vec![revised]);
    // The hour holding it: its high moves, its close (14:59's) doesn't.
    let hour = mock
        .candles(&request(Interval::Hour, T14, T14 + HOUR, 10))
        .unwrap();
    assert_eq!(hour, vec![row(T14, p, "84000.05", p, p, "0.00000060")]);
}

#[test]
fn a_downward_revision_lowers_the_low() {
    let faults = Faults {
        revisions: vec![Revision {
            symbol: "FLAT".into(),
            minute_ms: T14,
            from_ms: 0,
            close_delta: -5,
        }],
        ..Faults::default()
    };
    let mock = exchange(faults, T14 + MIN);
    let page = mock
        .candles(&request(Interval::Minute, T14, T14 + MIN, 10))
        .unwrap();
    let p = "84000.00";
    assert_eq!(
        page,
        vec![row(T14, p, p, "83999.95", "83999.95", "0.00000001")]
    );
}

#[test]
fn a_gap_removes_minutes_and_a_whole_gapped_hour() {
    let faults = Faults {
        gaps: vec![
            Gap {
                symbol: "FLAT".into(),
                start_ms: T14 + MIN,
                end_ms: T14 + 3 * MIN,
            },
            Gap {
                symbol: "FLAT".into(),
                start_ms: T14 + HOUR,
                end_ms: T14 + 2 * HOUR,
            },
        ],
        ..Faults::default()
    };
    let mock = exchange(faults, T14 + 3 * HOUR);
    let page = mock
        .candles(&request(Interval::Minute, T14, T14 + 4 * MIN, 10))
        .unwrap();
    let times: Vec<_> = page.iter().map(|c| c.open_time_ms).collect();
    assert_eq!(times, vec![T14, T14 + 3 * MIN]);
    let hours = mock
        .candles(&request(Interval::Hour, T14, T14 + 3 * HOUR, 10))
        .unwrap();
    let times: Vec<_> = hours.iter().map(|c| c.open_time_ms).collect();
    assert_eq!(times, vec![T14, T14 + 2 * HOUR], "15:00 is all gap");
    assert_eq!(
        hours[0].volume.as_deref(),
        Some("0.00000058"),
        "58 minutes left in 14:00"
    );
}

#[test]
fn a_page_holds_no_more_than_the_limit_or_the_cap() {
    let capped = exchange(
        Faults {
            max_page: Some(2),
            ..Faults::default()
        },
        T14 + HOUR,
    );
    let page = capped
        .candles(&request(Interval::Minute, T14, T14 + HOUR, 10))
        .unwrap();
    assert_eq!(page.len(), 2);
    let page = capped
        .candles(&request(Interval::Minute, T14, T14 + HOUR, 1))
        .unwrap();
    assert_eq!(page.len(), 1);
}

#[test]
fn rows_can_come_repeated_and_newest_first() {
    let faults = Faults {
        duplicate_rows: true,
        newest_first: true,
        ..Faults::default()
    };
    let mock = exchange(faults, T14 + HOUR);
    let page = mock
        .candles(&request(Interval::Minute, T14, T14 + 2 * MIN, 10))
        .unwrap();
    let times: Vec<_> = page.iter().map(|c| c.open_time_ms).collect();
    assert_eq!(times, vec![T14 + MIN, T14 + MIN, T14, T14]);
}

#[test]
fn every_nth_call_is_rate_limited_and_listed_calls_fail() {
    let faults = Faults {
        rate_limit_every: Some(3),
        retry_after_ms: 1_500,
        failing_calls: BTreeSet::from([2]),
        ..Faults::default()
    };
    let mock = exchange(faults, T14 + HOUR);
    let r = request(Interval::Minute, T14, T14 + MIN, 10);
    assert!(mock.markets().is_ok(), "call 1");
    assert!(
        matches!(mock.candles(&r), Err(SourceError::Unavailable(_))),
        "call 2"
    );
    assert_eq!(
        mock.candles(&r),
        Err(SourceError::RateLimited {
            retry_after_ms: 1_500
        }),
        "call 3"
    );
    assert!(mock.candles(&r).is_ok(), "call 4");
    assert!(mock.candles(&r).is_ok(), "call 5");
    assert!(
        matches!(mock.markets(), Err(SourceError::RateLimited { .. })),
        "call 6"
    );
    assert_eq!(mock.calls(), 6);
}

#[test]
fn corruptions_change_one_candle_each() {
    let corrupt = |open_time_ms, kind| Corruption {
        symbol: "FLAT".into(),
        interval: Interval::Minute,
        open_time_ms,
        kind,
    };
    let faults = Faults {
        corruptions: vec![
            corrupt(T14, CorruptionKind::ZeroLow),
            corrupt(T14 + MIN, CorruptionKind::HighBelowLow),
            corrupt(T14 + 2 * MIN, CorruptionKind::ExponentClose),
        ],
        ..Faults::default()
    };
    let revised = Faults {
        revisions: vec![Revision {
            symbol: "FLAT".into(),
            minute_ms: T14 + MIN,
            from_ms: 0,
            close_delta: 5,
        }],
        ..faults
    };
    let mock = exchange(revised, T14 + HOUR);
    let page = mock
        .candles(&request(Interval::Minute, T14, T14 + 4 * MIN, 10))
        .unwrap();
    let p = "84000.00";
    assert_eq!(page[0], row(T14, p, p, "0", p, "0.00000001"));
    // 14:01 revised up: high 84000.05, low 84000.00, then swapped.
    assert_eq!(
        page[1],
        row(T14 + MIN, p, p, "84000.05", "84000.05", "0.00000001")
    );
    assert_eq!(
        page[2],
        row(T14 + 2 * MIN, p, p, p, "84000.00e0", "0.00000001")
    );
    assert_eq!(page[3], flat_minute(T14 + 3 * MIN), "untouched");
}

#[test]
fn wrong_requests_are_refused() {
    let mock = exchange(Faults::default(), T14 + HOUR);
    let unknown = CandleRequest {
        symbol: "NOPE".into(),
        ..request(Interval::Minute, T14, T14 + MIN, 1)
    };
    assert_eq!(
        mock.candles(&unknown),
        Err(SourceError::UnknownMarket("NOPE".into()))
    );
    assert!(matches!(
        mock.candles(&request(Interval::Minute, T14, T14 + MIN, 0)),
        Err(SourceError::BadRequest(_))
    ));
    assert!(matches!(
        mock.candles(&request(Interval::Minute, T14, T14, 1)),
        Err(SourceError::BadRequest(_))
    ));
}

#[test]
fn a_mock_that_could_misbehave_is_refused_at_construction() {
    let named = |name| MockExchange::generated(name, 1, vec![flat()], Faults::default(), 0);
    assert!(named("Mock").is_err());
    assert!(named("mock:1").is_err());
    assert!(named("mock_1").is_ok());

    let zero_possible = MockMarket {
        wick: 84_000_00,
        ..flat()
    };
    assert!(MockExchange::generated("mock", 1, vec![zero_possible], Faults::default(), 0).is_err());
    let colon = MockMarket {
        market: Market {
            symbol: "BTC:USD".into(),
            ..flat().market
        },
        ..flat()
    };
    assert!(MockExchange::generated("mock", 1, vec![colon], Faults::default(), 0).is_err());
    assert!(
        MockExchange::generated("mock", 1, vec![flat(), flat()], Faults::default(), 0).is_err()
    );
    let every_call = Faults {
        rate_limit_every: Some(1),
        ..Faults::default()
    };
    assert!(MockExchange::generated("mock", 1, vec![flat()], every_call, 0).is_err());
}

#[test]
fn fixtures_answer_exactly_what_they_were_given() {
    let market = Market {
        symbol: "EURUSD".into(),
        base: "EUR".into(),
        quote: "USD".into(),
    };
    let given = vec![
        // Out of order on purpose: the mock sorts them.
        row(
            DAY + 24 * HOUR,
            "1.08655",
            "1.08801",
            "1.08600",
            "1.08790",
            "0",
        ),
        row(DAY, "1.08412", "1.08730", "1.08105", "1.08655", "0"),
    ];
    let candles = BTreeMap::from([(("EURUSD".to_owned(), Interval::Day), given.clone())]);
    let mock = MockExchange::fixtures(
        "mock",
        vec![market],
        candles,
        Faults::default(),
        DAY + 24 * HOUR,
    )
    .expect("valid fixtures");
    let day = |start, end| CandleRequest {
        symbol: "EURUSD".into(),
        interval: Interval::Day,
        start_ms: start,
        end_ms: end,
        limit: 10,
    };
    assert_eq!(
        mock.candles(&day(DAY, DAY + 48 * HOUR)).unwrap(),
        vec![given[1].clone(), given[0].clone()]
    );
    mock.set_now(DAY + 24 * HOUR - 1);
    assert_eq!(
        mock.candles(&day(DAY, DAY + 48 * HOUR)).unwrap(),
        vec![given[1].clone()],
        "not open yet"
    );
    let none = CandleRequest {
        interval: Interval::Hour,
        ..day(DAY, DAY + 48 * HOUR)
    };
    assert_eq!(mock.candles(&none).unwrap(), vec![]);
}
