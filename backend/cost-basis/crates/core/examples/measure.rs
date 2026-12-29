//! The measurements of spec §21, on synthetic but realistic histories: what a recompute from zero
//! costs per fact, by method; how large AVG's exact costs grow; how many nodes daily income makes.
//!
//! `cargo run --release --example measure [scale] [filter]`: `scale` multiplies the history
//! lengths (default 1); `filter` keeps only the cases whose name and method contain it. The
//! histories are deterministic: a fixed-seed generator.
//!
//! `DIGEST=path` writes every history's full result instead, under every method: run it before
//! and after replacing an implementation, and compare the files (a differential test).
//! `TRADES=n,m,…` sets the active trader's history lengths.

use std::collections::BTreeMap;
use std::time::Instant;
use zeretra_cost_basis_core::{
    AccountId, Amount, AssetId, Body, Book, ComputeRequest, Decimal, Exchange, ExchangeKind, Fact,
    FactId, IncomeKind, Method, Output, Timestamp, Transfer, compute,
};

/// A fixed-seed generator (SplitMix64): the same histories on every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    /// Uniform in [0, 1).
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Seconds since 2016-01-01 as a c1 timestamp.
fn at(seconds: u64) -> Timestamp {
    let days = (seconds / 86_400) as i64 + 16_801; // 2016-01-01 is day 16801 since 1970-01-01
    let s = seconds % 86_400;
    // Civil date from days since the epoch (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    Timestamp::parse(&format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.000000Z",
        s / 3600,
        s / 60 % 60,
        s % 60
    ))
    .expect("a timestamp")
}

/// `value` written with `scale` decimals (truncated), never zero.
fn qty(value: f64, scale: u32) -> Decimal {
    let units = ((value * 10f64.powi(scale as i32)) as u128).max(1);
    let p = 10u128.pow(scale);
    let text = if scale == 0 {
        units.to_string()
    } else {
        format!("{}.{:0w$}", units / p, units % p, w = scale as usize)
    };
    Decimal::parse(&text).expect("a decimal")
}

fn asset(a: &str) -> AssetId {
    AssetId::new(a).expect("an asset")
}

struct History {
    facts: Vec<Fact>,
    n: usize,
}

impl History {
    fn new(assets: &[(&str, u32)]) -> Self {
        let mut h = History {
            facts: Vec::new(),
            n: 0,
        };
        for (a, scale) in assets {
            h.push(
                0,
                Body::AssetInfo {
                    asset: asset(a),
                    scale: *scale,
                    attributes: BTreeMap::new(),
                },
            );
        }
        h
    }

    fn push(&mut self, seconds: u64, body: Body) -> FactId {
        let id = FactId::new(format!("f{:07}", self.n)).expect("an ID");
        self.n += 1;
        self.facts.push(Fact {
            id: id.clone(),
            occurred_at: at(seconds),
            source: "measure".into(),
            source_sequence: None,
            body,
        });
        id
    }

    fn fund(&mut self, seconds: u64, account: &AccountId, usd: f64) {
        self.push(
            seconds,
            Body::TransferIn(Transfer {
                account: account.clone(),
                asset: asset("USD"),
                qty: qty(usd, 2),
            }),
        );
    }

    fn trade(&mut self, seconds: u64, account: &AccountId, give: Amount, get: Amount) {
        self.push(
            seconds,
            Body::Exchange(Exchange {
                account: account.clone(),
                give,
                get,
                fee: None,
                valuation: None,
                kind: ExchangeKind::Trade,
            }),
        );
    }
}

fn amount(a: &str, q: Decimal) -> Amount {
    Amount {
        asset: asset(a),
        qty: q,
    }
}

const ASSETS: &[(&str, u32)] = &[("USD", 2), ("BTC", 8), ("ETH", 18), ("SOL", 9)];

/// A weekly $100 buy of BTC for `years`, at a random-walk price, selling a fifth of the holding
/// once a year.
fn dca(years: u64) -> History {
    let mut h = History::new(ASSETS);
    let acct = AccountId::new("exchange").expect("an account");
    let mut rng = Rng(1);
    let mut price = 20_000.0;
    let mut held = 0.0;
    h.fund(0, &acct, 100.0 * 52.0 * years as f64);
    for week in 0..years * 52 {
        price *= 1.0 + (rng.unit() - 0.5) * 0.1;
        let t = 3600 + week * 7 * 86_400;
        let btc = qty(100.0 / price, 8);
        held += 100.0 / price;
        h.trade(t, &acct, amount("USD", qty(100.0, 2)), amount("BTC", btc));
        if week % 52 == 51 {
            let sold = held / 5.0;
            held -= sold;
            h.trade(
                t + 60,
                &acct,
                amount("BTC", qty(sold, 8)),
                amount("USD", qty(sold * price, 2)),
            );
        }
    }
    h
}

/// An active trader: `trades` trades over three assets in two accounts, buying and selling at
/// random-walk prices, with a linked transfer between the accounts every 50 trades and a swap
/// between two assets (valued in USD) every 7.
fn trader(trades: u64) -> History {
    let mut h = History::new(ASSETS);
    let accounts = [
        AccountId::new("exchange").expect("an account"),
        AccountId::new("wallet").expect("an account"),
    ];
    let mut rng = Rng(2);
    let coins = [
        ("BTC", 8u32, 30_000.0f64),
        ("ETH", 18, 2_000.0),
        ("SOL", 9, 50.0),
    ];
    let mut price: Vec<f64> = coins.iter().map(|c| c.2).collect();
    let mut held = [[0.0f64; 3]; 2];
    for a in &accounts {
        h.fund(0, a, 3_000.0 * trades as f64);
    }
    for i in 0..trades {
        let t = 3600 + i * 600;
        for p in price.iter_mut() {
            *p *= 1.0 + (rng.unit() - 0.5) * 0.02;
        }
        let a = (rng.next() % 2) as usize;
        let c = (rng.next() % 3) as usize;
        let (name, scale, _) = coins[c];
        if i % 50 == 49 && held[a][c] > 0.0 {
            let moved = held[a][c] * rng.unit();
            let q = qty(moved, scale);
            let out = h.push(
                t,
                Body::TransferOut(Transfer {
                    account: accounts[a].clone(),
                    asset: asset(name),
                    qty: q.clone(),
                }),
            );
            let into = h.push(
                t + 300,
                Body::TransferIn(Transfer {
                    account: accounts[1 - a].clone(),
                    asset: asset(name),
                    qty: q,
                }),
            );
            h.push(t + 300, Body::TransferLink { out, into });
            held[a][c] -= moved;
            held[1 - a][c] += moved;
            continue;
        }
        if i % 7 == 6 && held[a][c] > 0.0 {
            let d = (c + 1) % 3;
            let (to, to_scale, _) = coins[d];
            let given = held[a][c] * rng.unit() * 0.5;
            let usd = given * price[c];
            h.push(
                t,
                Body::Exchange(Exchange {
                    account: accounts[a].clone(),
                    give: amount(name, qty(given, scale)),
                    get: amount(to, qty(usd / price[d], to_scale)),
                    fee: None,
                    valuation: Some(amount("USD", qty(usd, 2))),
                    kind: ExchangeKind::Trade,
                }),
            );
            held[a][c] -= given;
            held[a][d] += usd / price[d];
            continue;
        }
        let usd = 50.0 + rng.unit() * 5_000.0;
        let units = usd / price[c];
        if rng.unit() < 0.45 && held[a][c] > units {
            h.trade(
                t,
                &accounts[a],
                amount(name, qty(units, scale)),
                amount("USD", qty(usd, 2)),
            );
            held[a][c] -= units;
        } else {
            h.trade(
                t,
                &accounts[a],
                amount("USD", qty(usd, 2)),
                amount(name, qty(units, scale)),
            );
            held[a][c] += units;
        }
    }
    h
}

/// Daily staking income in ETH for `years`, valued in USD, with a sale every month.
fn staker(years: u64) -> History {
    let mut h = History::new(ASSETS);
    let acct = AccountId::new("validator").expect("an account");
    let mut rng = Rng(3);
    let mut price = 2_000.0;
    h.push(
        0,
        Body::OpeningBalance {
            account: acct.clone(),
            asset: asset("ETH"),
            qty: qty(32.0, 18),
            basis: Some(amount("USD", qty(32.0 * price, 2))),
            acquired_at: None,
        },
    );
    for day in 0..years * 365 {
        price *= 1.0 + (rng.unit() - 0.5) * 0.06;
        let t = 3600 + day * 86_400;
        let eth = 32.0 * 0.04 / 365.0 * (0.9 + rng.unit() * 0.2);
        h.push(
            t,
            Body::Income {
                account: acct.clone(),
                asset: asset("ETH"),
                qty: qty(eth, 18),
                kind: IncomeKind::Staking,
                accrued_at: None,
                valuation: Some(amount("USD", qty(eth * price, 2))),
            },
        );
        if day % 30 == 29 {
            let sold = 0.08;
            h.trade(
                t + 60,
                &acct,
                amount("ETH", qty(sold, 18)),
                amount("USD", qty(sold * price, 2)),
            );
        }
    }
    h
}

fn request(facts: Vec<Fact>, method: Method, output: Output) -> ComputeRequest {
    ComputeRequest {
        book: Book {
            method,
            reporting_currency: asset("USD"),
            regime: "neutral".into(),
        },
        facts,
        as_of: None,
        checkpoint: None,
        recorded_at: BTreeMap::new(),
        known_as_of: None,
        output,
    }
}

/// The largest numerator and denominator, in bits, of any exact cost the checkpoint holds.
fn cost_bits(c: &zeretra_cost_basis_core::Checkpoint) -> (u64, u64) {
    let costs = c
        .lots
        .iter()
        .filter_map(|l| l.cost.as_ref())
        .chain(c.pools.iter().filter_map(|p| p.cost.as_ref()));
    costs.fold((0, 0), |(n, d), r| {
        (n.max(r.numer().bits()), d.max(r.denom().bits()))
    })
}

fn measure(name: &str, h: &History, methods: &[Method], filter: &str) {
    let facts = h.facts.len();
    for &method in methods {
        if !format!("{name} {method:?}").contains(filter) {
            continue;
        }
        let started = Instant::now();
        let result = compute(&request(h.facts.clone(), method, Output::Summary)).expect("valid");
        let summary = started.elapsed();
        let started = Instant::now();
        let full = compute(&request(h.facts.clone(), method, Output::Full)).expect("valid");
        let with_graph = started.elapsed();
        // An append: resume from the checkpoint before the last 1% of the facts.
        let cut = h.facts[facts - facts / 100 - 1].occurred_at.clone();
        let mut prefix = request(h.facts.clone(), method, Output::Summary);
        prefix.as_of = Some(cut);
        let prefix = compute(&prefix).expect("valid");
        let mut rest = request(h.facts.clone(), method, Output::Summary);
        rest.checkpoint = Some(prefix.checkpoint);
        let started = Instant::now();
        compute(&rest).expect("valid");
        let append = started.elapsed();
        let (numer, denom) = cost_bits(&result.checkpoint);
        let nodes = full.graph.as_ref().map_or(0, |g| g.nodes.len());
        println!(
            "{name:<24} {:<5} {facts:>7} facts  {:>8.1} ms  {:>6.2} µs/fact  full {:>8.1} ms  \
             append 1% {:>7.1} ms  open {:>6}  nodes {:>7}  cost bits {numer:>5}/{denom:<5}  \
             diagnostics {}",
            format!("{method:?}"),
            summary.as_secs_f64() * 1e3,
            summary.as_secs_f64() * 1e6 / facts as f64,
            with_graph.as_secs_f64() * 1e3,
            append.as_secs_f64() * 1e3,
            result.open.len(),
            nodes,
            result.diagnostics.len(),
        );
    }
}

/// How AVG's exact cost grows along one long history: the pool's numerator and denominator, in
/// bits, at every tenth of it.
fn avg_growth(h: &History, filter: &str) {
    if !"AVG growth".contains(filter) {
        return;
    }
    let facts = h.facts.len();
    print!("AVG cost bits along the active trader's history (numerator/denominator):");
    for tenth in 1..=10 {
        let mut req = request(h.facts.clone(), Method::Avg, Output::Summary);
        req.as_of = Some(h.facts[facts * tenth / 10 - 1].occurred_at.clone());
        let r = compute(&req).expect("valid");
        let (n, d) = cost_bits(&r.checkpoint);
        print!(" {n}/{d}");
    }
    println!();
}

/// `DIGEST=path`: writes every case's full result, for comparing two implementations.
fn digest(path: &str) {
    let mut out = String::new();
    let all = [
        Method::Fifo,
        Method::Lifo,
        Method::Hifo,
        Method::Avg,
        Method::SpecId,
    ];
    for h in [dca(10), staker(3), trader(3000)] {
        for &method in &all {
            out += &format!(
                "{:?}\n",
                compute(&request(h.facts.clone(), method, Output::Full))
            );
        }
    }
    std::fs::write(path, out).expect("written");
}

fn main() {
    if let Ok(path) = std::env::var("DIGEST") {
        return digest(&path);
    }
    let scale: u64 = std::env::args()
        .nth(1)
        .map(|s| s.parse().expect("a scale"))
        .unwrap_or(1);
    let filter = std::env::args().nth(2).unwrap_or_default();
    let all = [Method::Fifo, Method::Lifo, Method::Hifo, Method::Avg];
    measure("DCA, 10 years", &dca(10 * scale), &all, &filter);
    measure("staker, 10 years", &staker(10 * scale), &all, &filter);
    // `TRADES`: the active trader's history lengths, comma-separated.
    let lengths: Vec<u64> = std::env::var("TRADES")
        .unwrap_or("10000,50000,100000".into())
        .split(',')
        .map(|n| n.parse().expect("a length"))
        .collect();
    for &trades in &lengths {
        let h = trader(trades * scale);
        measure(
            &format!("trader, {} trades", trades * scale),
            &h,
            &all,
            &filter,
        );
    }
    avg_growth(&trader(lengths[lengths.len() - 1] * scale), &filter);
}
