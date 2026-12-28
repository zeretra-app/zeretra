//! Facts as the engine reads them (spec §3). Parsing them from c1 JSON is the `json` crate's job;
//! the types here check their own lexical rules again, so the core never trusts its caller.

use crate::model::Method;
use std::cmp::Ordering;
use std::fmt;

macro_rules! opaque_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(String);

        impl $name {
            pub fn new(id: impl Into<String>) -> Result<Self, String> {
                let id = id.into();
                if id.is_empty() {
                    return Err(concat!(stringify!($name), " is empty").into());
                }
                Ok(Self(id))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

opaque_id!(
    /// A fact's stable, opaque ID (D1). Never parsed; compared byte by byte.
    FactId
);
opaque_id!(
    /// An opaque asset ID (D5).
    AssetId
);
opaque_id!(
    /// An opaque account or wallet ID (D6).
    AccountId
);
opaque_id!(
    /// An opaque account group ID (§6): accounts tied together for reconciliation and display.
    GroupId
);

/// A c1 timestamp: RFC 3339, UTC, `Z`, exactly six fractional digits (§3.1). Fixed width, so
/// ordering the strings orders the instants.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(String);

impl Timestamp {
    pub fn parse(text: &str) -> Result<Self, String> {
        let b = text.as_bytes();
        let digit = |i: usize| b[i].is_ascii_digit();
        let num = |from: usize, to: usize| text[from..to].parse::<u32>().unwrap_or(u32::MAX);
        let shape = b.len() == 27
            && [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18]
                .iter()
                .all(|&i| digit(i))
            && (20..26).all(digit)
            && b[4] == b'-'
            && b[7] == b'-'
            && b[10] == b'T'
            && b[13] == b':'
            && b[16] == b':'
            && b[19] == b'.'
            && b[26] == b'Z';
        let fields = shape
            && (1..=12).contains(&num(5, 7))
            && (1..=31).contains(&num(8, 10))
            && num(11, 13) <= 23
            && num(14, 16) <= 59
            && num(17, 19) <= 59;
        if fields {
            Ok(Self(text.to_owned()))
        } else {
            Err(format!(
                "{text:?} isn't a c1 timestamp (UTC, six fractional digits)"
            ))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A source's own sequence for facts with equal timestamps (§4): a decimal integer, compared as
/// a number.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Sequence(String);

impl Sequence {
    pub fn parse(text: &str) -> Result<Self, String> {
        let ok = !text.is_empty()
            && text.bytes().all(|c| c.is_ascii_digit())
            && (text == "0" || !text.starts_with('0'));
        if ok {
            Ok(Self(text.to_owned()))
        } else {
            Err(format!("{text:?} isn't a sequence"))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Ord for Sequence {
    fn cmp(&self, other: &Self) -> Ordering {
        // No leading zeros, so a longer string is a larger number.
        (self.0.len(), &self.0).cmp(&(other.0.len(), &other.0))
    }
}

impl PartialOrd for Sequence {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// An exact decimal, as the source reported it (D4): no sign, exponent or leading zeros. Positive
/// for quantities (`parse`); a value, such as a declared basis, may be zero (`parse_value`).
/// Turned into base units with its asset's scale only inside the engine (§5).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Decimal(String);

impl Decimal {
    pub fn parse(text: &str) -> Result<Self, String> {
        let d = Self::parse_value(text)?;
        if text.bytes().any(|c| (b'1'..=b'9').contains(&c)) {
            Ok(d)
        } else {
            Err(format!("{text:?} isn't a positive exact decimal"))
        }
    }

    /// A non-negative exact decimal: zero allowed.
    pub fn parse_value(text: &str) -> Result<Self, String> {
        let (int, frac) = match text.split_once('.') {
            Some((i, f)) => (i, Some(f)),
            None => (text, None),
        };
        let int_ok = !int.is_empty()
            && int.bytes().all(|c| c.is_ascii_digit())
            && (int == "0" || !int.starts_with('0'));
        let frac_ok = frac.is_none_or(|f| !f.is_empty() && f.bytes().all(|c| c.is_ascii_digit()));
        if int_ok && frac_ok {
            Ok(Self(text.to_owned()))
        } else {
            Err(format!("{text:?} isn't an exact decimal"))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// An asset and a quantity of it: positive, except where a value may be zero (a basis).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Amount {
    pub asset: AssetId,
    pub qty: Decimal,
}

/// What an `Exchange` does to basis (§9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExchangeKind {
    /// Realizes: the give side is disposed of, the get side is a new intake.
    Trade,
    /// Carries basis, date and origin over to the get asset.
    Wrap,
    /// Like `Wrap`.
    Migrate,
}

/// One fill (`exchange/1`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exchange {
    pub account: AccountId,
    pub give: Amount,
    pub get: Amount,
    pub fee: Option<Amount>,
    pub valuation: Option<Amount>,
    pub kind: ExchangeKind,
}

/// One side of a transfer (`transfer_in/1`, `transfer_out/1`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transfer {
    pub account: AccountId,
    pub asset: AssetId,
    pub qty: Decimal,
}

/// A signed change of quantity: `qty` more, or (`increase: false`) less.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Delta {
    pub qty: Decimal,
    pub increase: bool,
}

/// How a `Rebase` is known. Recorded for people and reconciliation; the engine treats both
/// alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Evidence {
    /// Inferred from a balance that changed with no event.
    BalanceDiff,
    /// Declared by the token or the user.
    Declared,
}

/// What a `Reorganization` issues per whole unit of the asset it replaces: `ratio` whole units of
/// `asset`, and `basis_fraction` of the basis (all absent: unknown).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issued {
    pub asset: AssetId,
    pub ratio: Decimal,
    pub basis_fraction: Option<Decimal>,
}

/// What a `PeriodDefinition` is for (§13).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeriodKind {
    /// A fiscal period: fiscal periods never overlap.
    Fiscal,
    /// A lens for reports: may overlap anything.
    Custom,
}

/// Who observed a price, in the order the engine prefers them (§9.2): a user's override, then a
/// venue's own price, then an oracle's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Observer {
    User,
    Exchange,
    Oracle,
}

/// What an `Income` is (§9.3). Read by regimes and reporters; the neutral book treats every kind
/// alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IncomeKind {
    Staking,
    Interest,
    Airdrop,
    Mining,
    Fork,
    FuturesPnl,
    Other,
}

impl IncomeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Staking => "staking",
            Self::Interest => "interest",
            Self::Airdrop => "airdrop",
            Self::Mining => "mining",
            Self::Fork => "fork",
            Self::FuturesPnl => "futures_pnl",
            Self::Other => "other",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "staking" => Self::Staking,
            "interest" => Self::Interest,
            "airdrop" => Self::Airdrop,
            "mining" => Self::Mining,
            "fork" => Self::Fork,
            "futures_pnl" => Self::FuturesPnl,
            "other" => Self::Other,
            _ => return None,
        })
    }
}

/// What an expense is (§9.4). An `Expense` fact is funding, interest, futures_pnl or other; the
/// engine also expenses fees, and a slash of the reporting currency.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpenseKind {
    Fee,
    Funding,
    Interest,
    FuturesPnl,
    Other,
    Slash,
}

impl ExpenseKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fee => "fee",
            Self::Funding => "funding",
            Self::Interest => "interest",
            Self::FuturesPnl => "futures_pnl",
            Self::Other => "other",
            Self::Slash => "slash",
        }
    }

    /// The kinds an `expense/1` fact may have.
    pub fn parse_fact_kind(text: &str) -> Option<Self> {
        Some(match text {
            "funding" => Self::Funding,
            "interest" => Self::Interest,
            "futures_pnl" => Self::FuturesPnl,
            "other" => Self::Other,
            _ => return None,
        })
    }
}

/// What an account is (§6): the kind decides what's allowed. In this engine every kind folds
/// alike, as a spot account does; shorts and liabilities arrive with margin (§18).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountKind {
    Spot,
    Margin,
    Futures,
}

impl AccountKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Spot => "spot",
            Self::Margin => "margin",
            Self::Futures => "futures",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "spot" => Self::Spot,
            "margin" => Self::Margin,
            "futures" => Self::Futures,
            _ => return None,
        })
    }
}

/// What a fact says happened. One variant per fact kind the engine reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Body {
    Exchange(Exchange),
    TransferIn(Transfer),
    TransferOut(Transfer),
    /// Connects a `TransferOut` (`out`) to a `TransferIn` (`into`).
    TransferLink {
        out: FactId,
        into: FactId,
    },
    /// A Spec ID choice for the spending fact `spend` (`lot_select/1`).
    LotSelect {
        spend: FactId,
        selections: Vec<Selected>,
    },
    /// A period from `start` up to but not including `end`, both UTC instants
    /// (`period_definition/1`). The engine knows no time zones: turning a local date into an
    /// instant is the writer's job.
    PeriodDefinition {
        start: Timestamp,
        end: Timestamp,
        kind: PeriodKind,
    },
    /// The method in force from the start of the fiscal period `from_period`, for every scope
    /// matching `account` and `asset` (absent = any) (`method_election/1`, §8.3).
    MethodElection {
        account: Option<AccountId>,
        asset: Option<AssetId>,
        method: Method,
        from_period: FactId,
    },
    /// The book's reporting currency from the start of the fiscal period `from_period`
    /// (`reporting_currency/1`, §10.1). Open costs are converted at one rate, observed for this
    /// election.
    ReportingCurrency {
        currency: AssetId,
        from_period: FactId,
    },
    /// The book of `regime` is the filing book for the fiscal period `period`
    /// (`filing_election/1`, §10.2). It changes no number.
    FilingElection {
        regime: String,
        period: FactId,
    },
    /// A rebasing token's balance changes with no trade (`rebase/1`, §9.6): the scope's nodes are
    /// rescaled, keeping their cost and dates.
    Rebase {
        account: AccountId,
        asset: AssetId,
        delta: Delta,
        evidence: Evidence,
    },
    /// Every holding of `from`, in every account, is replaced by `outputs` (and `cash`): a
    /// split, reverse split, merger, migration or spin-off (`reorganization/1`, §9.7).
    Reorganization {
        from: AssetId,
        outputs: Vec<Issued>,
        cash: Option<Issued>,
    },
    /// An accepted, unexplained quantity difference (`adjustment/1`, §9.8): more is an intake of
    /// unknown basis, less leaves tracking. `reason` is for people.
    Adjustment {
        account: AccountId,
        asset: AssetId,
        delta: Delta,
        reason: String,
    },
    /// `qty` of `asset` observed in `account` at `occurred_at` (`balance_snapshot/1`, §12),
    /// negative for a balance owed. It's compared with the balance the facts state there, and
    /// changes nothing.
    BalanceSnapshot {
        account: AccountId,
        asset: AssetId,
        qty: Decimal,
        negative: bool,
    },
    /// What the engine knows of `asset` (`asset_info/1`, §5): its `scale`, the decimals of its
    /// base unit, and `attributes` read only by regimes. One per asset, for the whole history:
    /// its `occurred_at` is when it was written, and a correction is a retraction and a new one.
    AssetInfo {
        asset: AssetId,
        scale: u32,
        attributes: std::collections::BTreeMap<String, String>,
    },
    /// `asset` is the same asset as `alias_of`, and always was (`asset_alias/1`, D5): every fact
    /// naming `asset` is read as naming `alias_of`, for the whole history. One per aliased asset;
    /// an alias of an alias resolves through. Its `occurred_at` is when it was written.
    AssetAlias {
        asset: AssetId,
        alias_of: AssetId,
    },
    /// What `account` is (`account_info/1`, §6): its kind, and the group it belongs to. One per
    /// account, for the whole history; an account without one is a spot account in no group.
    AccountInfo {
        account: AccountId,
        kind: AccountKind,
        group: Option<GroupId>,
    },
    /// Withdraws `fact` from the books: it counts as if it had never been recorded, unless this
    /// retraction is itself withdrawn (`retract/1`, §3.4). `reason` is for people; the engine
    /// doesn't read it.
    Retract {
        fact: FactId,
        reason: String,
    },
    /// The fiscal period `period` is closed (`period_close/1`, §13): from the close's
    /// `recorded_at` on, a fact changing anything before the period's end is held for review.
    /// Reopening is retracting the close.
    PeriodClose {
        period: FactId,
    },
    /// A fact held by a close is dismissed after review (`dismiss/1`, §13): an event is carried
    /// into the first open period, a reference is left out. `reason` is for people.
    Dismiss {
        fact: FactId,
        reason: String,
    },
    /// History that starts partway through: `qty` of `asset` held in `account` at `occurred_at`,
    /// one lot per fact (`opening_balance/1`, §9). `basis` is the lot's total cost; `acquired_at`
    /// its acquisition date, at or before `occurred_at` (default: `occurred_at`).
    OpeningBalance {
        account: AccountId,
        asset: AssetId,
        qty: Decimal,
        basis: Option<Amount>,
        acquired_at: Option<Timestamp>,
    },
    /// The total cost, and optionally the acquisition date, of an intake whose basis is unknown:
    /// the unexplained part of a `TransferIn`, or an `OpeningBalance` without a basis
    /// (`basis_declaration/1`, §9). Read before the fold, so it holds from the intake on.
    BasisDeclaration {
        intake: FactId,
        cost: Amount,
        acquired_at: Option<Timestamp>,
    },
    /// One whole unit of `asset` is worth `price` of `quote` (`price_observation/1`, §9.2). Used by
    /// the engine only for the event `for_event` names: to value an exchange, or to convert a
    /// basis into the reporting currency. One with no event is for reporters (market value).
    PriceObservation {
        asset: AssetId,
        quote: AssetId,
        price: Decimal,
        observer: Observer,
        for_event: Option<FactId>,
    },
    /// `qty` of `asset` received into `account` at `occurred_at` as income (`income/1`, §9.3): an
    /// intake at fair value. `accrued_at` is when it was earned, for regimes; `valuation` is the
    /// source's own value of it.
    Income {
        account: AccountId,
        asset: AssetId,
        qty: Decimal,
        kind: IncomeKind,
        accrued_at: Option<Timestamp>,
        valuation: Option<Amount>,
    },
    /// `qty` of `asset` paid from `account` as a fee (`fee/1`, §9.4). One naming an exchange or a
    /// transfer out (`for_event`) is paid as part of it; any other is an expense at `occurred_at`.
    Fee {
        account: AccountId,
        asset: AssetId,
        qty: Decimal,
        for_event: Option<FactId>,
    },
    /// `qty` of `asset` paid from `account` for something that isn't a disposal: funding,
    /// interest, a futures loss, other (`expense/1`, §9.5). Its cost is an expense.
    Expense {
        account: AccountId,
        asset: AssetId,
        qty: Decimal,
        kind: ExpenseKind,
    },
    /// `qty` of staked `asset` lost from `account` (`slash/1`, §9.5): a disposal for nothing.
    Slash {
        account: AccountId,
        asset: AssetId,
        qty: Decimal,
    },
}

/// One entry of a Spec ID choice: take `qty` of `asset` from the nodes of `origin`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selected {
    pub asset: AssetId,
    pub origin: FactId,
    pub qty: Decimal,
}

/// A fact: the common fields (§3) and its body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fact {
    pub id: FactId,
    pub occurred_at: Timestamp,
    pub source: String,
    pub source_sequence: Option<Sequence>,
    pub body: Body,
}

impl Fact {
    /// The fact's kind and version, e.g. `exchange/1`.
    pub fn kind(&self) -> &'static str {
        match self.body {
            Body::Exchange(_) => "exchange/1",
            Body::TransferIn(_) => "transfer_in/1",
            Body::TransferOut(_) => "transfer_out/1",
            Body::TransferLink { .. } => "transfer_link/1",
            Body::LotSelect { .. } => "lot_select/1",
            Body::PeriodDefinition { .. } => "period_definition/1",
            Body::MethodElection { .. } => "method_election/1",
            Body::ReportingCurrency { .. } => "reporting_currency/1",
            Body::FilingElection { .. } => "filing_election/1",
            Body::Retract { .. } => "retract/1",
            Body::PeriodClose { .. } => "period_close/1",
            Body::Dismiss { .. } => "dismiss/1",
            Body::OpeningBalance { .. } => "opening_balance/1",
            Body::BasisDeclaration { .. } => "basis_declaration/1",
            Body::PriceObservation { .. } => "price_observation/1",
            Body::Income { .. } => "income/1",
            Body::Fee { .. } => "fee/1",
            Body::Expense { .. } => "expense/1",
            Body::Slash { .. } => "slash/1",
            Body::Rebase { .. } => "rebase/1",
            Body::Reorganization { .. } => "reorganization/1",
            Body::Adjustment { .. } => "adjustment/1",
            Body::BalanceSnapshot { .. } => "balance_snapshot/1",
            Body::AssetInfo { .. } => "asset_info/1",
            Body::AssetAlias { .. } => "asset_alias/1",
            Body::AccountInfo { .. } => "account_info/1",
        }
    }

    /// Every asset the fact names, so needs a scale for (§5). An asset's own info names it too;
    /// an alias names its target, since the asset aliased needs no scale of its own.
    pub fn assets(&self) -> Vec<&AssetId> {
        match &self.body {
            Body::Exchange(x) => {
                let mut out = vec![&x.give.asset, &x.get.asset];
                out.extend(x.fee.iter().chain(&x.valuation).map(|a| &a.asset));
                out
            }
            Body::TransferIn(t) | Body::TransferOut(t) => vec![&t.asset],
            Body::LotSelect { selections, .. } => selections.iter().map(|s| &s.asset).collect(),
            Body::MethodElection { asset, .. } => asset.iter().collect(),
            Body::ReportingCurrency { currency, .. } => vec![currency],
            Body::Rebase { asset, .. }
            | Body::Adjustment { asset, .. }
            | Body::BalanceSnapshot { asset, .. }
            | Body::Fee { asset, .. }
            | Body::Expense { asset, .. }
            | Body::Slash { asset, .. }
            | Body::AssetInfo { asset, .. } => vec![asset],
            Body::AssetAlias { alias_of, .. } => vec![alias_of],
            Body::Reorganization {
                from,
                outputs,
                cash,
            } => {
                let mut out = vec![from];
                out.extend(outputs.iter().chain(cash).map(|o| &o.asset));
                out
            }
            Body::OpeningBalance { asset, basis, .. } => {
                let mut out = vec![asset];
                out.extend(basis.iter().map(|b| &b.asset));
                out
            }
            Body::BasisDeclaration { cost, .. } => vec![&cost.asset],
            Body::Income {
                asset, valuation, ..
            } => {
                let mut out = vec![asset];
                out.extend(valuation.iter().map(|v| &v.asset));
                out
            }
            Body::PriceObservation { asset, quote, .. } => vec![asset, quote],
            Body::TransferLink { .. }
            | Body::PeriodDefinition { .. }
            | Body::FilingElection { .. }
            | Body::Retract { .. }
            | Body::PeriodClose { .. }
            | Body::Dismiss { .. }
            | Body::AccountInfo { .. } => Vec::new(),
        }
    }

    /// Every asset an alias renames in this fact (§5): those `assets` gives, except an info's
    /// and an alias's, which are about the asset itself.
    pub fn assets_mut(&mut self) -> Vec<&mut AssetId> {
        match &mut self.body {
            Body::Exchange(x) => {
                let mut out = vec![&mut x.give.asset, &mut x.get.asset];
                out.extend(
                    x.fee
                        .iter_mut()
                        .chain(&mut x.valuation)
                        .map(|a| &mut a.asset),
                );
                out
            }
            Body::TransferIn(t) | Body::TransferOut(t) => vec![&mut t.asset],
            Body::LotSelect { selections, .. } => {
                selections.iter_mut().map(|s| &mut s.asset).collect()
            }
            Body::MethodElection { asset, .. } => asset.iter_mut().collect(),
            Body::ReportingCurrency { currency, .. } => vec![currency],
            Body::Rebase { asset, .. }
            | Body::Adjustment { asset, .. }
            | Body::BalanceSnapshot { asset, .. }
            | Body::Fee { asset, .. }
            | Body::Expense { asset, .. }
            | Body::Slash { asset, .. } => vec![asset],
            Body::Reorganization {
                from,
                outputs,
                cash,
            } => {
                let mut out = vec![from];
                out.extend(outputs.iter_mut().chain(cash).map(|o| &mut o.asset));
                out
            }
            Body::OpeningBalance { asset, basis, .. } => {
                let mut out = vec![asset];
                out.extend(basis.iter_mut().map(|b| &mut b.asset));
                out
            }
            Body::BasisDeclaration { cost, .. } => vec![&mut cost.asset],
            Body::Income {
                asset, valuation, ..
            } => {
                let mut out = vec![asset];
                out.extend(valuation.iter_mut().map(|v| &mut v.asset));
                out
            }
            Body::PriceObservation { asset, quote, .. } => vec![asset, quote],
            Body::TransferLink { .. }
            | Body::PeriodDefinition { .. }
            | Body::FilingElection { .. }
            | Body::Retract { .. }
            | Body::PeriodClose { .. }
            | Body::Dismiss { .. }
            | Body::AccountInfo { .. }
            | Body::AssetInfo { .. }
            | Body::AssetAlias { .. } => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps() {
        assert!(Timestamp::parse("2026-01-02T00:00:00.000000Z").is_ok());
        for bad in [
            "2026-01-02T00:00:00Z",
            "2026-01-02T00:00:00.000000+00:00",
            "2026-13-02T00:00:00.000000Z",
            "2026-01-02T24:00:00.000000Z",
            "2026-01-02 00:00:00.000000Z",
        ] {
            assert!(Timestamp::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn decimals() {
        for good in ["1", "0.1", "10.50", "1000000.00"] {
            assert!(Decimal::parse(good).is_ok(), "{good}");
        }
        for bad in [
            "", "0", "0.00", "01", "-1", "1e3", "1.", ".5", "1.2.3", "+1",
        ] {
            assert!(Decimal::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn sequences_compare_as_numbers() {
        let s = |t| Sequence::parse(t).unwrap();
        assert!(s("9") < s("10"));
        assert!(s("0") < s("1"));
        assert!(Sequence::parse("01").is_err());
    }
}
