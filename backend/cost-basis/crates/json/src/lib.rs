//! The engine's JSON boundary: c1 facts in (`contract/facts/`), results out.
//!
//! Parsing is strict, like the engine (spec §3.3): only strings, objects and arrays; no unknown
//! fields; an unknown kind or version is `Unsupported`, never skipped. The schemas stay the
//! reference: the contract's valid and invalid fixtures hold this parser to them.

use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use zeretra_cost_basis_core as core;
use zeretra_cost_basis_core::{
    AccountId, Amount, AssetId, Body, ComputeResult, Decimal, Destination, Diagnostic, Exchange,
    ExchangeKind, Fact, FactId, Holding, Money, NodeId, Origin, Scope, Selected, Sequence,
    Severity, Timestamp, Transfer,
};

/// Why a fact was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FactError {
    /// A kind or version this engine doesn't read: the whole input is `unsupported_input`.
    Unsupported(String),
    /// Not a valid fact.
    Invalid(String),
}

impl std::fmt::Display for FactError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported(kind) => write!(f, "unsupported fact kind {kind}"),
            Self::Invalid(why) => write!(f, "invalid fact: {why}"),
        }
    }
}

/// The kind versions this engine reads.
pub const KINDS: &[&str] = &[
    "exchange/1",
    "transfer_in/1",
    "transfer_out/1",
    "transfer_link/1",
    "lot_select/1",
    "period_definition/1",
    "method_election/1",
    "reporting_currency/1",
    "filing_election/1",
    "retract/1",
    "period_close/1",
    "dismiss/1",
    "opening_balance/1",
    "basis_declaration/1",
    "price_observation/1",
    "income/1",
    "fee/1",
    "expense/1",
    "slash/1",
    "rebase/1",
    "reorganization/1",
    "adjustment/1",
    "balance_snapshot/1",
    "asset_info/1",
    "account_info/1",
    "asset_alias/1",
];

/// Parses one fact from its c1 JSON text.
pub fn parse_fact_str(text: &str) -> Result<Fact, FactError> {
    let value: Value = serde_json::from_str(text).map_err(|e| FactError::Invalid(e.to_string()))?;
    parse_fact(&value)
}

/// Parses one fact from a JSON value.
pub fn parse_fact(value: &Value) -> Result<Fact, FactError> {
    only_c1_types(value, "")?;
    let kind = value
        .get("schema_version")
        .and_then(Value::as_str)
        .ok_or_else(|| FactError::Invalid("no schema_version".into()))?;
    let invalid = |e: serde_json::Error| FactError::Invalid(e.to_string());
    match kind {
        "exchange/1" => serde_json::from_value::<ExchangeV1>(value.clone())
            .map_err(invalid)?
            .into_fact(),
        "transfer_in/1" | "transfer_out/1" => {
            let t: TransferV1 = serde_json::from_value(value.clone()).map_err(invalid)?;
            t.into_fact(kind == "transfer_in/1")
        }
        "transfer_link/1" => serde_json::from_value::<TransferLinkV1>(value.clone())
            .map_err(invalid)?
            .into_fact(),
        "lot_select/1" => serde_json::from_value::<LotSelectV1>(value.clone())
            .map_err(invalid)?
            .into_fact(),
        "period_definition/1" => serde_json::from_value::<PeriodDefinitionV1>(value.clone())
            .map_err(invalid)?
            .into_fact(),
        "method_election/1" => serde_json::from_value::<MethodElectionV1>(value.clone())
            .map_err(invalid)?
            .into_fact(),
        "reporting_currency/1" => serde_json::from_value::<ReportingCurrencyV1>(value.clone())
            .map_err(invalid)?
            .into_fact(),
        "filing_election/1" => serde_json::from_value::<FilingElectionV1>(value.clone())
            .map_err(invalid)?
            .into_fact(),
        "retract/1" => serde_json::from_value::<RetractV1>(value.clone())
            .map_err(invalid)?
            .into_fact(),
        "period_close/1" => serde_json::from_value::<PeriodCloseV1>(value.clone())
            .map_err(invalid)?
            .into_fact(),
        "dismiss/1" => serde_json::from_value::<DismissV1>(value.clone())
            .map_err(invalid)?
            .into_fact(),
        "opening_balance/1" => serde_json::from_value::<OpeningBalanceV1>(value.clone())
            .map_err(invalid)?
            .into_fact(),
        "basis_declaration/1" => serde_json::from_value::<BasisDeclarationV1>(value.clone())
            .map_err(invalid)?
            .into_fact(),
        "price_observation/1" => serde_json::from_value::<PriceObservationV1>(value.clone())
            .map_err(invalid)?
            .into_fact(),
        "income/1" => serde_json::from_value::<IncomeV1>(value.clone())
            .map_err(invalid)?
            .into_fact(),
        "fee/1" => serde_json::from_value::<FeeV1>(value.clone())
            .map_err(invalid)?
            .into_fact(),
        "expense/1" => serde_json::from_value::<ExpenseV1>(value.clone())
            .map_err(invalid)?
            .into_fact(),
        "slash/1" => serde_json::from_value::<SlashV1>(value.clone())
            .map_err(invalid)?
            .into_fact(),
        "rebase/1" => serde_json::from_value::<RebaseV1>(value.clone())
            .map_err(invalid)?
            .into_fact(),
        "reorganization/1" => serde_json::from_value::<ReorganizationV1>(value.clone())
            .map_err(invalid)?
            .into_fact(),
        "adjustment/1" => serde_json::from_value::<AdjustmentV1>(value.clone())
            .map_err(invalid)?
            .into_fact(),
        "balance_snapshot/1" => serde_json::from_value::<BalanceSnapshotV1>(value.clone())
            .map_err(invalid)?
            .into_fact(),
        "asset_info/1" => serde_json::from_value::<AssetInfoV1>(value.clone())
            .map_err(invalid)?
            .into_fact(),
        "account_info/1" => serde_json::from_value::<AccountInfoV1>(value.clone())
            .map_err(invalid)?
            .into_fact(),
        "asset_alias/1" => serde_json::from_value::<AssetAliasV1>(value.clone())
            .map_err(invalid)?
            .into_fact(),
        other => Err(FactError::Unsupported(other.to_owned())),
    }
}

/// c1 has no numbers, booleans or null (§3.1).
fn only_c1_types(value: &Value, path: &str) -> Result<(), FactError> {
    match value {
        Value::String(_) => Ok(()),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .try_for_each(|(i, v)| only_c1_types(v, &format!("{path}/{i}"))),
        Value::Object(map) => map
            .iter()
            .try_for_each(|(k, v)| only_c1_types(v, &format!("{path}/{k}"))),
        other => Err(FactError::Invalid(format!(
            "{path}: {other} isn't a string, object or array"
        ))),
    }
}

fn bounded(field: &str, text: &str, max: usize) -> Result<(), FactError> {
    if text.is_empty() || text.chars().count() > max {
        Err(FactError::Invalid(format!(
            "{field} must have 1 to {max} characters"
        )))
    } else {
        Ok(())
    }
}

fn fact_id(field: &str, text: String) -> Result<FactId, FactError> {
    bounded(field, &text, 512)?;
    FactId::new(text).map_err(FactError::Invalid)
}

fn account(text: String) -> Result<AccountId, FactError> {
    bounded("account", &text, 256)?;
    AccountId::new(text).map_err(FactError::Invalid)
}

fn asset(text: String) -> Result<AssetId, FactError> {
    bounded("asset", &text, 256)?;
    AssetId::new(text).map_err(FactError::Invalid)
}

fn decimal(text: &str) -> Result<Decimal, FactError> {
    bounded("qty", text, 100)?;
    Decimal::parse(text).map_err(FactError::Invalid)
}

/// A value that may be zero, such as a basis.
fn value(text: &str) -> Result<Decimal, FactError> {
    bounded("qty", text, 100)?;
    Decimal::parse_value(text).map_err(FactError::Invalid)
}

fn instant(field: &str, text: &str) -> Result<Timestamp, FactError> {
    Timestamp::parse(text).map_err(|e| FactError::Invalid(format!("{field}: {e}")))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Common {
    #[allow(dead_code)]
    schema_version: String,
    id: String,
    occurred_at: String,
    source: String,
    source_sequence: Option<String>,
}

impl Common {
    fn into_fact(self, body: Body) -> Result<Fact, FactError> {
        bounded("source", &self.source, 256)?;
        let source_sequence = match self.source_sequence {
            Some(s) => {
                bounded("source_sequence", &s, 40)?;
                Some(Sequence::parse(&s).map_err(FactError::Invalid)?)
            }
            None => None,
        };
        Ok(Fact {
            id: fact_id("id", self.id)?,
            occurred_at: Timestamp::parse(&self.occurred_at).map_err(FactError::Invalid)?,
            source: self.source,
            source_sequence,
            body,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AmountV1 {
    asset: String,
    qty: String,
}

impl AmountV1 {
    fn parse(self) -> Result<Amount, FactError> {
        Ok(Amount {
            asset: asset(self.asset)?,
            qty: decimal(&self.qty)?,
        })
    }

    /// An amount whose quantity may be zero: a value, such as a basis.
    fn parse_value(self) -> Result<Amount, FactError> {
        Ok(Amount {
            asset: asset(self.asset)?,
            qty: value(&self.qty)?,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExchangeV1 {
    schema_version: String,
    id: String,
    occurred_at: String,
    source: String,
    source_sequence: Option<String>,
    account: String,
    give: AmountV1,
    get: AmountV1,
    fee: Option<AmountV1>,
    valuation: Option<AmountV1>,
    kind: String,
}

impl ExchangeV1 {
    fn into_fact(self) -> Result<Fact, FactError> {
        let kind = match self.kind.as_str() {
            "trade" => ExchangeKind::Trade,
            "wrap" => ExchangeKind::Wrap,
            "migrate" => ExchangeKind::Migrate,
            other => {
                return Err(FactError::Invalid(format!(
                    "unknown exchange kind {other:?}"
                )));
            }
        };
        let body = Body::Exchange(Exchange {
            account: account(self.account)?,
            give: self.give.parse()?,
            get: self.get.parse()?,
            fee: self.fee.map(AmountV1::parse).transpose()?,
            valuation: self.valuation.map(AmountV1::parse).transpose()?,
            kind,
        });
        Common {
            schema_version: self.schema_version,
            id: self.id,
            occurred_at: self.occurred_at,
            source: self.source,
            source_sequence: self.source_sequence,
        }
        .into_fact(body)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TransferV1 {
    schema_version: String,
    id: String,
    occurred_at: String,
    source: String,
    source_sequence: Option<String>,
    account: String,
    asset: String,
    qty: String,
}

impl TransferV1 {
    fn into_fact(self, arriving: bool) -> Result<Fact, FactError> {
        let t = Transfer {
            account: account(self.account)?,
            asset: asset(self.asset)?,
            qty: decimal(&self.qty)?,
        };
        let body = if arriving {
            Body::TransferIn(t)
        } else {
            Body::TransferOut(t)
        };
        Common {
            schema_version: self.schema_version,
            id: self.id,
            occurred_at: self.occurred_at,
            source: self.source,
            source_sequence: self.source_sequence,
        }
        .into_fact(body)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TransferLinkV1 {
    schema_version: String,
    id: String,
    occurred_at: String,
    source: String,
    out: String,
    #[serde(rename = "in")]
    into: String,
}

impl TransferLinkV1 {
    fn into_fact(self) -> Result<Fact, FactError> {
        let body = Body::TransferLink {
            out: fact_id("out", self.out)?,
            into: fact_id("in", self.into)?,
        };
        Common {
            schema_version: self.schema_version,
            id: self.id,
            occurred_at: self.occurred_at,
            source: self.source,
            source_sequence: None,
        }
        .into_fact(body)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SelectedV1 {
    asset: String,
    origin: String,
    qty: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LotSelectV1 {
    schema_version: String,
    id: String,
    occurred_at: String,
    source: String,
    source_sequence: Option<String>,
    spend: String,
    selections: Vec<SelectedV1>,
}

impl LotSelectV1 {
    fn into_fact(self) -> Result<Fact, FactError> {
        if self.selections.is_empty() {
            return Err(FactError::Invalid("a lot_select needs a selection".into()));
        }
        let selections = self
            .selections
            .into_iter()
            .map(|s| {
                Ok(Selected {
                    asset: asset(s.asset)?,
                    origin: fact_id("origin", s.origin)?,
                    qty: decimal(&s.qty)?,
                })
            })
            .collect::<Result<_, FactError>>()?;
        let body = Body::LotSelect {
            spend: fact_id("spend", self.spend)?,
            selections,
        };
        Common {
            schema_version: self.schema_version,
            id: self.id,
            occurred_at: self.occurred_at,
            source: self.source,
            source_sequence: self.source_sequence,
        }
        .into_fact(body)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PeriodDefinitionV1 {
    schema_version: String,
    id: String,
    occurred_at: String,
    source: String,
    source_sequence: Option<String>,
    start: String,
    end: String,
    kind: String,
}

impl PeriodDefinitionV1 {
    fn into_fact(self) -> Result<Fact, FactError> {
        let instant = |field: &str, text: &str| {
            Timestamp::parse(text).map_err(|e| FactError::Invalid(format!("{field}: {e}")))
        };
        let body = Body::PeriodDefinition {
            start: instant("start", &self.start)?,
            end: instant("end", &self.end)?,
            kind: match self.kind.as_str() {
                "fiscal" => core::PeriodKind::Fiscal,
                "custom" => core::PeriodKind::Custom,
                other => return Err(FactError::Invalid(format!("unknown period kind {other:?}"))),
            },
        };
        Common {
            schema_version: self.schema_version,
            id: self.id,
            occurred_at: self.occurred_at,
            source: self.source,
            source_sequence: self.source_sequence,
        }
        .into_fact(body)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MethodElectionV1 {
    schema_version: String,
    id: String,
    occurred_at: String,
    source: String,
    source_sequence: Option<String>,
    account: Option<String>,
    asset: Option<String>,
    method: String,
    from_period: String,
}

impl MethodElectionV1 {
    fn into_fact(self) -> Result<Fact, FactError> {
        let body = Body::MethodElection {
            account: self.account.map(account).transpose()?,
            asset: self.asset.map(asset).transpose()?,
            method: method(&self.method)
                .ok_or_else(|| FactError::Invalid(format!("unknown method {:?}", self.method)))?,
            from_period: fact_id("from_period", self.from_period)?,
        };
        Common {
            schema_version: self.schema_version,
            id: self.id,
            occurred_at: self.occurred_at,
            source: self.source,
            source_sequence: self.source_sequence,
        }
        .into_fact(body)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReportingCurrencyV1 {
    schema_version: String,
    id: String,
    occurred_at: String,
    source: String,
    source_sequence: Option<String>,
    currency: String,
    from_period: String,
}

impl ReportingCurrencyV1 {
    fn into_fact(self) -> Result<Fact, FactError> {
        let body = Body::ReportingCurrency {
            currency: asset(self.currency)?,
            from_period: fact_id("from_period", self.from_period)?,
        };
        Common {
            schema_version: self.schema_version,
            id: self.id,
            occurred_at: self.occurred_at,
            source: self.source,
            source_sequence: self.source_sequence,
        }
        .into_fact(body)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FilingElectionV1 {
    schema_version: String,
    id: String,
    occurred_at: String,
    source: String,
    source_sequence: Option<String>,
    regime: String,
    period: String,
}

impl FilingElectionV1 {
    fn into_fact(self) -> Result<Fact, FactError> {
        bounded("regime", &self.regime, 64)?;
        let body = Body::FilingElection {
            regime: self.regime,
            period: fact_id("period", self.period)?,
        };
        Common {
            schema_version: self.schema_version,
            id: self.id,
            occurred_at: self.occurred_at,
            source: self.source,
            source_sequence: self.source_sequence,
        }
        .into_fact(body)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetractV1 {
    schema_version: String,
    id: String,
    occurred_at: String,
    source: String,
    source_sequence: Option<String>,
    fact: String,
    reason: String,
}

impl RetractV1 {
    fn into_fact(self) -> Result<Fact, FactError> {
        bounded("reason", &self.reason, 2048)?;
        let body = Body::Retract {
            fact: fact_id("fact", self.fact)?,
            reason: self.reason,
        };
        Common {
            schema_version: self.schema_version,
            id: self.id,
            occurred_at: self.occurred_at,
            source: self.source,
            source_sequence: self.source_sequence,
        }
        .into_fact(body)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PeriodCloseV1 {
    schema_version: String,
    id: String,
    occurred_at: String,
    source: String,
    source_sequence: Option<String>,
    period: String,
}

impl PeriodCloseV1 {
    fn into_fact(self) -> Result<Fact, FactError> {
        let body = Body::PeriodClose {
            period: fact_id("period", self.period)?,
        };
        Common {
            schema_version: self.schema_version,
            id: self.id,
            occurred_at: self.occurred_at,
            source: self.source,
            source_sequence: self.source_sequence,
        }
        .into_fact(body)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DismissV1 {
    schema_version: String,
    id: String,
    occurred_at: String,
    source: String,
    source_sequence: Option<String>,
    fact: String,
    reason: String,
}

impl DismissV1 {
    fn into_fact(self) -> Result<Fact, FactError> {
        bounded("reason", &self.reason, 2048)?;
        let body = Body::Dismiss {
            fact: fact_id("fact", self.fact)?,
            reason: self.reason,
        };
        Common {
            schema_version: self.schema_version,
            id: self.id,
            occurred_at: self.occurred_at,
            source: self.source,
            source_sequence: self.source_sequence,
        }
        .into_fact(body)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpeningBalanceV1 {
    schema_version: String,
    id: String,
    occurred_at: String,
    source: String,
    source_sequence: Option<String>,
    account: String,
    asset: String,
    qty: String,
    basis: Option<AmountV1>,
    acquired_at: Option<String>,
}

impl OpeningBalanceV1 {
    fn into_fact(self) -> Result<Fact, FactError> {
        let body = Body::OpeningBalance {
            account: account(self.account)?,
            asset: asset(self.asset)?,
            qty: decimal(&self.qty)?,
            basis: self.basis.map(AmountV1::parse_value).transpose()?,
            acquired_at: self
                .acquired_at
                .map(|t| instant("acquired_at", &t))
                .transpose()?,
        };
        Common {
            schema_version: self.schema_version,
            id: self.id,
            occurred_at: self.occurred_at,
            source: self.source,
            source_sequence: self.source_sequence,
        }
        .into_fact(body)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BasisDeclarationV1 {
    schema_version: String,
    id: String,
    occurred_at: String,
    source: String,
    source_sequence: Option<String>,
    intake: String,
    cost: AmountV1,
    acquired_at: Option<String>,
}

impl BasisDeclarationV1 {
    fn into_fact(self) -> Result<Fact, FactError> {
        let body = Body::BasisDeclaration {
            intake: fact_id("intake", self.intake)?,
            cost: self.cost.parse_value()?,
            acquired_at: self
                .acquired_at
                .map(|t| instant("acquired_at", &t))
                .transpose()?,
        };
        Common {
            schema_version: self.schema_version,
            id: self.id,
            occurred_at: self.occurred_at,
            source: self.source,
            source_sequence: self.source_sequence,
        }
        .into_fact(body)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PriceObservationV1 {
    schema_version: String,
    id: String,
    occurred_at: String,
    source: String,
    source_sequence: Option<String>,
    asset: String,
    quote: String,
    price: String,
    observer: String,
    for_event: Option<String>,
}

impl PriceObservationV1 {
    fn into_fact(self) -> Result<Fact, FactError> {
        bounded("price", &self.price, 100)?;
        let body = Body::PriceObservation {
            asset: asset(self.asset)?,
            quote: asset(self.quote)?,
            price: Decimal::parse(&self.price).map_err(FactError::Invalid)?,
            observer: match self.observer.as_str() {
                "user" => core::Observer::User,
                "exchange" => core::Observer::Exchange,
                "oracle" => core::Observer::Oracle,
                other => return Err(FactError::Invalid(format!("unknown observer {other:?}"))),
            },
            for_event: self
                .for_event
                .map(|e| fact_id("for_event", e))
                .transpose()?,
        };
        Common {
            schema_version: self.schema_version,
            id: self.id,
            occurred_at: self.occurred_at,
            source: self.source,
            source_sequence: self.source_sequence,
        }
        .into_fact(body)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IncomeV1 {
    schema_version: String,
    id: String,
    occurred_at: String,
    source: String,
    source_sequence: Option<String>,
    account: String,
    asset: String,
    qty: String,
    kind: String,
    accrued_at: Option<String>,
    valuation: Option<AmountV1>,
}

impl IncomeV1 {
    fn into_fact(self) -> Result<Fact, FactError> {
        let body = Body::Income {
            account: account(self.account)?,
            asset: asset(self.asset)?,
            qty: decimal(&self.qty)?,
            kind: core::IncomeKind::parse(&self.kind).ok_or_else(|| {
                FactError::Invalid(format!("unknown income kind {:?}", self.kind))
            })?,
            accrued_at: self
                .accrued_at
                .map(|t| instant("accrued_at", &t))
                .transpose()?,
            valuation: self.valuation.map(AmountV1::parse).transpose()?,
        };
        Common {
            schema_version: self.schema_version,
            id: self.id,
            occurred_at: self.occurred_at,
            source: self.source,
            source_sequence: self.source_sequence,
        }
        .into_fact(body)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FeeV1 {
    schema_version: String,
    id: String,
    occurred_at: String,
    source: String,
    source_sequence: Option<String>,
    account: String,
    asset: String,
    qty: String,
    for_event: Option<String>,
}

impl FeeV1 {
    fn into_fact(self) -> Result<Fact, FactError> {
        let body = Body::Fee {
            account: account(self.account)?,
            asset: asset(self.asset)?,
            qty: decimal(&self.qty)?,
            for_event: self
                .for_event
                .map(|e| fact_id("for_event", e))
                .transpose()?,
        };
        Common {
            schema_version: self.schema_version,
            id: self.id,
            occurred_at: self.occurred_at,
            source: self.source,
            source_sequence: self.source_sequence,
        }
        .into_fact(body)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpenseV1 {
    schema_version: String,
    id: String,
    occurred_at: String,
    source: String,
    source_sequence: Option<String>,
    account: String,
    asset: String,
    qty: String,
    kind: String,
}

impl ExpenseV1 {
    fn into_fact(self) -> Result<Fact, FactError> {
        let body = Body::Expense {
            account: account(self.account)?,
            asset: asset(self.asset)?,
            qty: decimal(&self.qty)?,
            kind: core::ExpenseKind::parse_fact_kind(&self.kind).ok_or_else(|| {
                FactError::Invalid(format!("unknown expense kind {:?}", self.kind))
            })?,
        };
        Common {
            schema_version: self.schema_version,
            id: self.id,
            occurred_at: self.occurred_at,
            source: self.source,
            source_sequence: self.source_sequence,
        }
        .into_fact(body)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SlashV1 {
    schema_version: String,
    id: String,
    occurred_at: String,
    source: String,
    source_sequence: Option<String>,
    account: String,
    asset: String,
    qty: String,
}

impl SlashV1 {
    fn into_fact(self) -> Result<Fact, FactError> {
        let body = Body::Slash {
            account: account(self.account)?,
            asset: asset(self.asset)?,
            qty: decimal(&self.qty)?,
        };
        Common {
            schema_version: self.schema_version,
            id: self.id,
            occurred_at: self.occurred_at,
            source: self.source,
            source_sequence: self.source_sequence,
        }
        .into_fact(body)
    }
}

/// A signed, non-zero decimal: `"5"` more, `"-5"` less.
fn delta(text: &str) -> Result<core::Delta, FactError> {
    let (qty, increase) = match text.strip_prefix('-') {
        Some(rest) => (rest, false),
        None => (text, true),
    };
    Ok(core::Delta {
        qty: decimal(qty)?,
        increase,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RebaseV1 {
    schema_version: String,
    id: String,
    occurred_at: String,
    source: String,
    source_sequence: Option<String>,
    account: String,
    asset: String,
    delta: String,
    evidence: String,
}

impl RebaseV1 {
    fn into_fact(self) -> Result<Fact, FactError> {
        let body = Body::Rebase {
            account: account(self.account)?,
            asset: asset(self.asset)?,
            delta: delta(&self.delta)?,
            evidence: match self.evidence.as_str() {
                "balance_diff" => core::Evidence::BalanceDiff,
                "declared" => core::Evidence::Declared,
                other => {
                    return Err(FactError::Invalid(format!(
                        "unknown rebase evidence {other:?}"
                    )));
                }
            },
        };
        Common {
            schema_version: self.schema_version,
            id: self.id,
            occurred_at: self.occurred_at,
            source: self.source,
            source_sequence: self.source_sequence,
        }
        .into_fact(body)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IssuedV1 {
    asset: String,
    ratio: String,
    basis_fraction: Option<String>,
}

impl IssuedV1 {
    fn parse(self) -> Result<core::Issued, FactError> {
        Ok(core::Issued {
            asset: asset(self.asset)?,
            ratio: decimal(&self.ratio)?,
            basis_fraction: self.basis_fraction.as_deref().map(value).transpose()?,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReorganizationV1 {
    schema_version: String,
    id: String,
    occurred_at: String,
    source: String,
    source_sequence: Option<String>,
    from: String,
    outputs: Vec<IssuedV1>,
    cash: Option<IssuedV1>,
}

impl ReorganizationV1 {
    fn into_fact(self) -> Result<Fact, FactError> {
        if self.outputs.is_empty() || self.outputs.len() > 64 {
            return Err(FactError::Invalid(
                "outputs must have 1 to 64 entries".into(),
            ));
        }
        let body = Body::Reorganization {
            from: asset(self.from)?,
            outputs: self
                .outputs
                .into_iter()
                .map(IssuedV1::parse)
                .collect::<Result<_, _>>()?,
            cash: self.cash.map(IssuedV1::parse).transpose()?,
        };
        Common {
            schema_version: self.schema_version,
            id: self.id,
            occurred_at: self.occurred_at,
            source: self.source,
            source_sequence: self.source_sequence,
        }
        .into_fact(body)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AdjustmentV1 {
    schema_version: String,
    id: String,
    occurred_at: String,
    source: String,
    source_sequence: Option<String>,
    account: String,
    asset: String,
    delta: String,
    reason: String,
}

impl AdjustmentV1 {
    fn into_fact(self) -> Result<Fact, FactError> {
        bounded("reason", &self.reason, 2048)?;
        let body = Body::Adjustment {
            account: account(self.account)?,
            asset: asset(self.asset)?,
            delta: delta(&self.delta)?,
            reason: self.reason,
        };
        Common {
            schema_version: self.schema_version,
            id: self.id,
            occurred_at: self.occurred_at,
            source: self.source,
            source_sequence: self.source_sequence,
        }
        .into_fact(body)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BalanceSnapshotV1 {
    schema_version: String,
    id: String,
    occurred_at: String,
    source: String,
    source_sequence: Option<String>,
    account: String,
    asset: String,
    qty: String,
}

impl BalanceSnapshotV1 {
    fn into_fact(self) -> Result<Fact, FactError> {
        // Zero is a balance; a negative one is owed. "-0" isn't a number anyone writes.
        let (text, negative) = match self.qty.strip_prefix('-') {
            Some(rest) => (rest, true),
            None => (self.qty.as_str(), false),
        };
        let qty = value(text)?;
        if negative && qty.as_str().chars().all(|c| c == '0' || c == '.') {
            return Err(FactError::Invalid("qty: -0 isn't a balance".into()));
        }
        let body = Body::BalanceSnapshot {
            account: account(self.account)?,
            asset: asset(self.asset)?,
            qty,
            negative,
        };
        Common {
            schema_version: self.schema_version,
            id: self.id,
            occurred_at: self.occurred_at,
            source: self.source,
            source_sequence: self.source_sequence,
        }
        .into_fact(body)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AssetInfoV1 {
    schema_version: String,
    id: String,
    occurred_at: String,
    source: String,
    source_sequence: Option<String>,
    asset: String,
    scale: String,
    attributes: Option<BTreeMap<String, String>>,
}

impl AssetInfoV1 {
    fn into_fact(self) -> Result<Fact, FactError> {
        // A decimal integer string (c1 has no numbers): 0 to 99, without leading zeros.
        let b = self.scale.as_bytes();
        let integer = (1..=2).contains(&b.len())
            && b.iter().all(u8::is_ascii_digit)
            && !(b.len() == 2 && b[0] == b'0');
        if !integer {
            return Err(FactError::Invalid(format!(
                "scale: {:?} isn't an integer from 0 to 99",
                self.scale
            )));
        }
        let scale = self.scale.parse::<u32>().expect("one or two digits");
        // No attributes is the field left out: one way to say it.
        let attributes = match self.attributes {
            Some(a) if a.is_empty() => {
                return Err(FactError::Invalid(
                    "attributes: leave the field out when there are none".into(),
                ));
            }
            a => a.unwrap_or_default(),
        };
        for (key, text) in &attributes {
            let snake = key.len() <= 64
                && key.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
                && key
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_');
            if !snake {
                return Err(FactError::Invalid(format!(
                    "attributes: {key:?} isn't a snake_case key of at most 64 characters"
                )));
            }
            bounded(&format!("attributes.{key}"), text, 256)?;
        }
        let body = Body::AssetInfo {
            asset: asset(self.asset)?,
            scale,
            attributes,
        };
        Common {
            schema_version: self.schema_version,
            id: self.id,
            occurred_at: self.occurred_at,
            source: self.source,
            source_sequence: self.source_sequence,
        }
        .into_fact(body)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AccountInfoV1 {
    schema_version: String,
    id: String,
    occurred_at: String,
    source: String,
    source_sequence: Option<String>,
    account: String,
    kind: String,
    group: Option<String>,
}

impl AccountInfoV1 {
    fn into_fact(self) -> Result<Fact, FactError> {
        let kind = core::AccountKind::parse(&self.kind)
            .ok_or_else(|| FactError::Invalid(format!("unknown account kind {:?}", self.kind)))?;
        let group = match self.group {
            Some(g) => {
                bounded("group", &g, 256)?;
                Some(core::GroupId::new(g).map_err(FactError::Invalid)?)
            }
            None => None,
        };
        let body = Body::AccountInfo {
            account: account(self.account)?,
            kind,
            group,
        };
        Common {
            schema_version: self.schema_version,
            id: self.id,
            occurred_at: self.occurred_at,
            source: self.source,
            source_sequence: self.source_sequence,
        }
        .into_fact(body)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AssetAliasV1 {
    schema_version: String,
    id: String,
    occurred_at: String,
    source: String,
    source_sequence: Option<String>,
    asset: String,
    alias_of: String,
}

impl AssetAliasV1 {
    fn into_fact(self) -> Result<Fact, FactError> {
        let body = Body::AssetAlias {
            asset: asset(self.asset)?,
            alias_of: asset(self.alias_of)?,
        };
        Common {
            schema_version: self.schema_version,
            id: self.id,
            occurred_at: self.occurred_at,
            source: self.source,
            source_sequence: self.source_sequence,
        }
        .into_fact(body)
    }
}

/// Parses a method's name: `fifo`, `lifo`, `hifo`, `avg` or `spec_id`.
pub fn method(name: &str) -> Option<core::Method> {
    Some(match name {
        "fifo" => core::Method::Fifo,
        "lifo" => core::Method::Lifo,
        "hifo" => core::Method::Hifo,
        "avg" => core::Method::Avg,
        "spec_id" => core::Method::SpecId,
        _ => return None,
    })
}

/// Renders a result as JSON: `realizations`, `income`, `expenses`, `open`, `reconciliation`,
/// `diagnostics`, `filing` and `aliases` (the format is described in `contract/vectors/README.md`). Quantities are written at
/// their asset's scale, money at its currency's (each entry names it); an exact value is added
/// beside a rounded one only when they differ.
pub fn render(result: &ComputeResult) -> Value {
    let assets = &result.scales;
    let r = Renderer { assets };
    let mut out = render_summary(&r, result);
    if let (Some(g), Value::Object(map)) = (&result.graph, &mut out) {
        map.insert("graph".into(), graph(&r, g));
    }
    out
}

/// The graph (spec §7): nodes, flows and restatements, each money value in its own currency.
fn graph(r: &Renderer<'_>, g: &core::Graph) -> Value {
    let held = |h: &Holding| {
        let mut out = Map::new();
        holding(&mut out, h);
        Value::Object(out)
    };
    json!({
        "nodes": g.nodes.iter().map(|n| {
            let mut out = Map::new();
            out.insert("event".into(), n.event.as_str().into());
            out.insert("scope".into(), scope(&n.scope));
            holding(&mut out, &n.holding);
            out.insert("qty".into(), r.qty(&n.scope.asset, &n.qty).into());
            out.insert("currency".into(), n.currency.as_str().into());
            r.money(&mut out, &n.currency, "cost", n.cost.as_ref());
            if let Some(at) = &n.acquired_at {
                out.insert("acquired_at".into(), at.as_str().into());
            }
            if let Some(p) = &n.parent {
                out.insert("parent".into(), held(p));
            }
            Value::Object(out)
        }).collect::<Vec<_>>(),
        "flows": g.flows.iter().map(|f| {
            let mut out = Map::new();
            out.insert("event".into(), f.event.as_str().into());
            out.insert("scope".into(), scope(&f.scope));
            out.insert("from".into(), held(&f.from));
            out.insert("qty".into(), r.qty(&f.scope.asset, &f.qty).into());
            out.insert("currency".into(), f.currency.as_str().into());
            out.insert("to".into(), f.to.iter().map(|p| {
                let mut part = Map::new();
                match &p.to {
                    Destination::Holding { scope: s, holding: h } => {
                        part.insert("scope".into(), scope(s));
                        holding(&mut part, h);
                    }
                    Destination::Realization(s) => {
                        part.insert("realization".into(), scope(s));
                    }
                    Destination::Proceeds(s) => {
                        part.insert("proceeds".into(), scope(s));
                    }
                    Destination::Expense(s) => {
                        part.insert("expense".into(), scope(s));
                    }
                    Destination::Sink => {
                        part.insert("sink".into(), true.into());
                    }
                }
                r.money(&mut part, &f.currency, "cost", p.cost.as_ref());
                Value::Object(part)
            }).collect());
            Value::Object(out)
        }).collect::<Vec<_>>(),
        "restated": g.restated.iter().map(|x| {
            let mut out = Map::new();
            out.insert("event".into(), x.event.as_str().into());
            out.insert("scope".into(), scope(&x.scope));
            holding(&mut out, &x.holding);
            out.insert("currency".into(), x.currency.as_str().into());
            r.money(&mut out, &x.currency, "cost", x.cost.as_ref());
            Value::Object(out)
        }).collect::<Vec<_>>(),
    })
}

fn render_summary(r: &Renderer<'_>, result: &ComputeResult) -> Value {
    let assets = &result.scales;
    json!({
        "realizations": result.realizations.iter().map(|x| {
            let mut out = Map::new();
            out.insert("event".into(), x.event.as_str().into());
            out.insert("scope".into(), scope(&x.scope));
            out.insert("currency".into(), x.currency.as_str().into());
            out.insert("qty".into(), r.qty(&x.scope.asset, &x.qty).into());
            r.money(&mut out, &x.currency, "proceeds", x.proceeds.as_ref());
            r.money(&mut out, &x.currency, "basis", x.basis.as_ref());
            if let Some(gain) = &x.gain {
                out.insert("gain".into(), units(gain, assets[&x.currency]).into());
            }
            out.insert("edges".into(), x.edges.iter().map(|e| {
                let mut edge = Map::new();
                holding(&mut edge, &e.from);
                edge.insert("qty".into(), r.qty(&x.scope.asset, &e.qty).into());
                r.money(&mut edge, &x.currency, "cost", e.cost.as_ref());
                Value::Object(edge)
            }).collect());
            let flags: Vec<&str> = [(x.incomplete, "incomplete"), (x.override_valued, "override_valued")]
                .into_iter()
                .filter_map(|(set, name)| set.then_some(name))
                .collect();
            if !flags.is_empty() {
                out.insert("flags".into(), json!(flags));
            }
            Value::Object(out)
        }).collect::<Vec<_>>(),
        "income": result.income.iter().map(|i| {
            let mut out = Map::new();
            out.insert("event".into(), i.event.as_str().into());
            out.insert("scope".into(), scope(&i.scope));
            out.insert("currency".into(), i.currency.as_str().into());
            out.insert("qty".into(), r.qty(&i.scope.asset, &i.qty).into());
            out.insert("kind".into(), i.kind.as_str().into());
            if let Some(at) = &i.accrued_at {
                out.insert("accrued_at".into(), at.as_str().into());
            }
            r.money(&mut out, &i.currency, "value", i.value.as_ref());
            let flags: Vec<&str> = [(i.value.is_none(), "incomplete"), (i.override_valued, "override_valued")]
                .into_iter()
                .filter_map(|(set, name)| set.then_some(name))
                .collect();
            if !flags.is_empty() {
                out.insert("flags".into(), json!(flags));
            }
            Value::Object(out)
        }).collect::<Vec<_>>(),
        "expenses": result.expenses.iter().map(|e| {
            let mut out = Map::new();
            out.insert("event".into(), e.event.as_str().into());
            out.insert("scope".into(), scope(&e.scope));
            out.insert("currency".into(), e.currency.as_str().into());
            out.insert("qty".into(), r.qty(&e.scope.asset, &e.qty).into());
            out.insert("kind".into(), e.kind.as_str().into());
            r.money(&mut out, &e.currency, "cost", e.cost.as_ref());
            if e.cost.is_none() {
                out.insert("flags".into(), json!(["incomplete"]));
            }
            Value::Object(out)
        }).collect::<Vec<_>>(),
        "open": result.open.iter().map(|o| {
            let mut out = Map::new();
            holding(&mut out, &o.holding);
            out.insert("scope".into(), scope(&o.scope));
            out.insert("currency".into(), o.currency.as_str().into());
            out.insert("qty".into(), r.qty(&o.scope.asset, &o.qty).into());
            r.money(&mut out, &o.currency, "cost", o.cost.as_ref());
            if let Some(at) = &o.acquired_at {
                out.insert("acquired_at".into(), at.as_str().into());
            }
            Value::Object(out)
        }).collect::<Vec<_>>(),
        "reconciliation": result.reconciliation.iter().map(|x| {
            let mut out = Map::new();
            out.insert("snapshot".into(), x.snapshot.as_str().into());
            out.insert("scope".into(), scope(&x.scope));
            out.insert("observed".into(), r.qty(&x.scope.asset, &x.observed).into());
            out.insert("computed".into(), r.qty(&x.scope.asset, &x.computed).into());
            // Observed − computed: what's unexplained. Not compared when snapshots conflict.
            if x.status != core::ReconciliationStatus::Conflicting {
                out.insert("difference".into(), r.qty(&x.scope.asset, &(&x.observed - &x.computed)).into());
            }
            out.insert("status".into(), x.status.as_str().into());
            Value::Object(out)
        }).collect::<Vec<_>>(),
        "diagnostics": result.diagnostics.iter().map(|d| diagnostic(r, d)).collect::<Vec<_>>(),
        "filing": result.filing.iter().map(|p| p.as_str()).collect::<Vec<_>>(),
        "aliases": result.aliases.iter().map(|(asset, to)| json!({
            "asset": asset.as_str(),
            "alias_of": to.as_str(),
        })).collect::<Vec<_>>(),
    })
}

struct Renderer<'a> {
    assets: &'a BTreeMap<AssetId, u32>,
}

impl Renderer<'_> {
    fn qty(&self, asset: &AssetId, qty: &core::BigInt) -> String {
        units(qty, self.assets[asset])
    }

    /// Writes `name` (rounded) and, when it differs, `name_exact`. Nothing when unknown.
    fn money(
        &self,
        out: &mut Map<String, Value>,
        currency: &AssetId,
        name: &str,
        money: Option<&Money>,
    ) {
        let Some(m) = money else { return };
        let scale = self.assets[currency];
        out.insert(name.into(), units(&m.rounded, scale).into());
        let rounded = core::BigRational::new(m.rounded.clone(), core::pow10(scale));
        if m.exact != rounded {
            out.insert(format!("{name}_exact"), exact(m).into());
        }
    }
}

/// Base units (or minor units) as a decimal with exactly `scale` decimals.
fn units(value: &core::BigInt, scale: u32) -> String {
    let negative = value.sign() == core::Sign::Minus;
    let digits = value.magnitude().to_string();
    let scale = scale as usize;
    let padded = format!("{digits:0>width$}", width = scale + 1);
    let (int, frac) = padded.split_at(padded.len() - scale);
    let sign = if negative { "-" } else { "" };
    if scale == 0 {
        format!("{sign}{int}")
    } else {
        format!("{sign}{int}.{frac}")
    }
}

/// An exact value: a decimal with as many digits as it needs if it terminates, otherwise a
/// reduced fraction `n/d`.
fn exact(m: &Money) -> String {
    let (numer, denom) = (m.exact.numer(), m.exact.denom());
    let mut d = denom.clone();
    let (mut twos, mut fives) = (0u32, 0u32);
    let two = core::BigInt::from(2);
    let five = core::BigInt::from(5);
    while (&d % &two) == core::BigInt::from(0) {
        d /= &two;
        twos += 1;
    }
    while (&d % &five) == core::BigInt::from(0) {
        d /= &five;
        fives += 1;
    }
    if d != core::BigInt::from(1) {
        return format!("{numer}/{denom}");
    }
    let places = twos.max(fives);
    let scaled = numer * core::pow10(places) / denom;
    units(&scaled, places)
}

fn scope(s: &Scope) -> Value {
    json!({ "account": s.account.as_str(), "asset": s.asset.as_str() })
}

fn node(id: &NodeId) -> Value {
    let mut out = Map::new();
    match &id.origin {
        Origin::Fact(f) => out.insert("origin".into(), f.as_str().into()),
        Origin::Shortfall(f) => out.insert("shortfall".into(), f.as_str().into()),
    };
    if let Some(e) = &id.event {
        out.insert("event".into(), e.as_str().into());
    }
    Value::Object(out)
}

fn holding(out: &mut Map<String, Value>, h: &Holding) {
    match h {
        Holding::Node(id) => out.insert("node".into(), node(id)),
        Holding::Pool(state) => out.insert("pool".into(), state.as_str().into()),
        // What's on its way to `into`, of one origin: `{"into": "t2", "origin": "f1"}`.
        Holding::Transit { into, origin } => {
            let mut transit = match node(&NodeId {
                origin: origin.clone(),
                event: None,
            }) {
                Value::Object(o) => o,
                _ => unreachable!("a node is an object"),
            };
            transit.insert("into".into(), into.as_str().into());
            out.insert("transit".into(), Value::Object(transit))
        }
    };
}

fn diagnostic(r: &Renderer<'_>, d: &Diagnostic) -> Value {
    let mut out = Map::new();
    out.insert("kind".into(), d.kind.as_str().into());
    let severity = match d.severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
    };
    out.insert("severity".into(), severity.into());
    out.insert("at".into(), d.at.as_str().into());
    if let Some(s) = &d.scope {
        out.insert("scope".into(), scope(s));
        if let Some(q) = &d.qty {
            out.insert("qty".into(), r.qty(&s.asset, q).into());
        }
    }
    Value::Object(out)
}

/// A checkpoint as JSON, for ledger to store as it is (spec §14.1). Integers are decimal strings,
/// costs exact reduced fractions `n/d`: nothing is rounded, so resuming is exact. Only the engine
/// version that wrote it reads it back.
pub fn checkpoint_to_json(c: &core::Checkpoint) -> Value {
    let book = json!({
        "method": method_name(c.book.method),
        "reporting_currency": c.book.reporting_currency.as_str(),
        "regime": c.book.regime,
    });
    let mut out = Map::new();
    out.insert("engine".into(), c.engine.clone().into());
    out.insert("book".into(), book);
    out.insert("currency".into(), c.currency.as_str().into());
    if let Some(cut) = &c.cut {
        out.insert("cut".into(), cut.as_str().into());
    }
    if let Some(known) = &c.known_as_of {
        out.insert("known_as_of".into(), known.as_str().into());
    }
    out.insert("next_seq".into(), c.next_seq.to_string().into());
    let lots = c.lots.iter().map(|l| {
        let mut o = Map::new();
        o.insert("scope".into(), scope(&l.scope));
        o.insert("node".into(), node(&l.id));
        o.insert("qty".into(), l.qty.to_string().into());
        if let Some(cost) = &l.cost {
            o.insert("cost".into(), ratio(cost).into());
        }
        o.insert("acquired_at".into(), l.acquired_at.as_str().into());
        o.insert("seq".into(), l.seq.to_string().into());
        Value::Object(o)
    });
    out.insert("lots".into(), lots.collect());
    let pools = c.pools.iter().map(|p| {
        let mut o = Map::new();
        o.insert("scope".into(), scope(&p.scope));
        if let Some(state) = &p.state {
            o.insert("state".into(), state.as_str().into());
        }
        o.insert("qty".into(), p.qty.to_string().into());
        if let Some(cost) = &p.cost {
            o.insert("cost".into(), ratio(cost).into());
        }
        let parts = p.parts.iter().map(|part| {
            json!({
                "origin": node(&NodeId { origin: part.origin.clone(), event: None }),
                "acquired_at": part.acquired_at.as_str(),
                "seq": part.seq.to_string(),
                "qty": part.qty.to_string(),
            })
        });
        o.insert("parts".into(), parts.collect());
        Value::Object(o)
    });
    out.insert("pools".into(), pools.collect());
    out.insert("blocked".into(), c.blocked.iter().map(scope).collect());
    let elections = c.elections.iter().map(|e| {
        let mut o = Map::new();
        if let Some(account) = &e.account {
            o.insert("account".into(), account.as_str().into());
        }
        if let Some(asset) = &e.asset {
            o.insert("asset".into(), asset.as_str().into());
        }
        o.insert("method".into(), method_name(e.method).into());
        Value::Object(o)
    });
    out.insert("elections".into(), elections.collect());
    let transit = c.transit.iter().map(|t| {
        let mut o = Map::new();
        o.insert("into".into(), t.into.as_str().into());
        if let Some(groups) = &t.groups {
            let groups = groups.iter().map(|g| {
                let mut o = Map::new();
                o.insert(
                    "origin".into(),
                    node(&NodeId {
                        origin: g.origin.clone(),
                        event: None,
                    }),
                );
                o.insert("acquired_at".into(), g.acquired_at.as_str().into());
                o.insert("qty".into(), g.qty.to_string().into());
                if let Some(cost) = &g.cost {
                    o.insert("cost".into(), ratio(cost).into());
                }
                Value::Object(o)
            });
            o.insert("groups".into(), groups.collect());
        }
        Value::Object(o)
    });
    out.insert("transit".into(), transit.collect());
    let balances = c.balances.iter().map(|b| {
        let mut o = Map::new();
        o.insert("scope".into(), scope(&b.scope));
        o.insert("qty".into(), b.qty.to_string().into());
        o.insert("held".into(), b.held.to_string().into());
        Value::Object(o)
    });
    out.insert("balances".into(), balances.collect());
    let assets = c.assets.iter().map(|a| {
        let mut o = Map::new();
        o.insert("asset".into(), a.asset.as_str().into());
        o.insert("scale".into(), a.scale.to_string().into());
        o.insert("first_use".into(), a.first_use.as_str().into());
        if let Some(to) = &a.alias_of {
            o.insert("alias_of".into(), to.as_str().into());
        }
        Value::Object(o)
    });
    out.insert("assets".into(), assets.collect());
    Value::Object(out)
}

/// Reads a checkpoint written by [`checkpoint_to_json`].
pub fn checkpoint_from_json(v: &Value) -> Result<core::Checkpoint, String> {
    let book = field(v, "book")?;
    let book = core::Book {
        method: method(text(book, "method")?).ok_or("unknown method")?,
        reporting_currency: AssetId::new(text(book, "reporting_currency")?)?,
        regime: text(book, "regime")?.to_owned(),
    };
    let currency = AssetId::new(text(v, "currency")?)?;
    let lots = list(v, "lots")?
        .iter()
        .map(|l| {
            Ok(core::CheckpointLot {
                scope: scope_from(field(l, "scope")?)?,
                id: node_from(field(l, "node")?)?,
                qty: int(l, "qty")?,
                cost: optional_ratio(l, "cost")?,
                acquired_at: Timestamp::parse(text(l, "acquired_at")?)?,
                seq: count(l, "seq")?,
            })
        })
        .collect::<Result<_, String>>()?;
    let pools = list(v, "pools")?
        .iter()
        .map(|p| {
            Ok(core::CheckpointPool {
                scope: scope_from(field(p, "scope")?)?,
                state: p
                    .get("state")
                    .map(|s| FactId::new(s.as_str().ok_or("state isn't a string")?))
                    .transpose()?,
                qty: int(p, "qty")?,
                cost: optional_ratio(p, "cost")?,
                parts: list(p, "parts")?
                    .iter()
                    .map(|part| {
                        Ok(core::CheckpointPoolPart {
                            origin: node_from(field(part, "origin")?)?.origin,
                            acquired_at: Timestamp::parse(text(part, "acquired_at")?)?,
                            seq: count(part, "seq")?,
                            qty: int(part, "qty")?,
                        })
                    })
                    .collect::<Result<_, String>>()?,
            })
        })
        .collect::<Result<_, String>>()?;
    let blocked = list(v, "blocked")?
        .iter()
        .map(scope_from)
        .collect::<Result<_, String>>()?;
    let elections = list(v, "elections")?
        .iter()
        .map(|e| {
            let optional = |name: &str| {
                e.get(name)
                    .map(|x| x.as_str().ok_or(format!("{name} isn't a string")))
            };
            Ok(core::CheckpointElection {
                account: optional("account")
                    .transpose()?
                    .map(AccountId::new)
                    .transpose()?,
                asset: optional("asset")
                    .transpose()?
                    .map(AssetId::new)
                    .transpose()?,
                method: method(text(e, "method")?).ok_or("unknown method")?,
            })
        })
        .collect::<Result<_, String>>()?;
    let transit = list(v, "transit")?
        .iter()
        .map(|t| {
            let groups = match t.get("groups") {
                None => None,
                Some(_) => Some(
                    list(t, "groups")?
                        .iter()
                        .map(|g| {
                            Ok(core::TransitPart {
                                origin: node_from(field(g, "origin")?)?.origin,
                                acquired_at: Timestamp::parse(text(g, "acquired_at")?)?,
                                qty: int(g, "qty")?,
                                cost: optional_ratio(g, "cost")?,
                            })
                        })
                        .collect::<Result<_, String>>()?,
                ),
            };
            Ok(core::CheckpointTransit {
                into: FactId::new(text(t, "into")?)?,
                groups,
            })
        })
        .collect::<Result<_, String>>()?;
    let balances = list(v, "balances")?
        .iter()
        .map(|b| {
            Ok(core::CheckpointBalance {
                scope: scope_from(field(b, "scope")?)?,
                qty: int(b, "qty")?,
                held: int(b, "held")?,
            })
        })
        .collect::<Result<_, String>>()?;
    let assets = list(v, "assets")?
        .iter()
        .map(|a| {
            Ok(core::CheckpointAsset {
                asset: AssetId::new(text(a, "asset")?)?,
                scale: text(a, "scale")?
                    .parse()
                    .map_err(|_| "scale isn't an integer")?,
                first_use: Timestamp::parse(text(a, "first_use")?)?,
                alias_of: match a.get("alias_of") {
                    Some(_) => Some(AssetId::new(text(a, "alias_of")?)?),
                    None => None,
                },
            })
        })
        .collect::<Result<_, String>>()?;
    Ok(core::Checkpoint {
        engine: text(v, "engine")?.to_owned(),
        book,
        currency,
        cut: v
            .get("cut")
            .map(|c| Timestamp::parse(c.as_str().ok_or("cut isn't a string")?))
            .transpose()?,
        known_as_of: v
            .get("known_as_of")
            .map(|k| Timestamp::parse(k.as_str().ok_or("known_as_of isn't a string")?))
            .transpose()?,
        next_seq: count(v, "next_seq")?,
        lots,
        pools,
        blocked,
        elections,
        transit,
        balances,
        assets,
    })
}

/// A method's name, as [`method`] reads it.
pub fn method_name(m: core::Method) -> &'static str {
    match m {
        core::Method::Fifo => "fifo",
        core::Method::Lifo => "lifo",
        core::Method::Hifo => "hifo",
        core::Method::Avg => "avg",
        core::Method::SpecId => "spec_id",
    }
}

fn ratio(r: &core::BigRational) -> String {
    format!("{}/{}", r.numer(), r.denom())
}

fn field<'a>(v: &'a Value, name: &str) -> Result<&'a Value, String> {
    v.get(name).ok_or_else(|| format!("no {name}"))
}

fn text<'a>(v: &'a Value, name: &str) -> Result<&'a str, String> {
    field(v, name)?
        .as_str()
        .ok_or_else(|| format!("{name} isn't a string"))
}

fn list<'a>(v: &'a Value, name: &str) -> Result<&'a Vec<Value>, String> {
    field(v, name)?
        .as_array()
        .ok_or_else(|| format!("{name} isn't a list"))
}

fn int(v: &Value, name: &str) -> Result<core::BigInt, String> {
    text(v, name)?
        .parse()
        .map_err(|_| format!("{name} isn't an integer"))
}

fn count(v: &Value, name: &str) -> Result<usize, String> {
    text(v, name)?
        .parse()
        .map_err(|_| format!("{name} isn't a count"))
}

fn optional_ratio(v: &Value, name: &str) -> Result<Option<core::BigRational>, String> {
    let Some(r) = v.get(name) else {
        return Ok(None);
    };
    let r = r.as_str().ok_or_else(|| format!("{name} isn't a string"))?;
    let (n, d) = r
        .split_once('/')
        .ok_or_else(|| format!("{name} isn't n/d"))?;
    let n: core::BigInt = n.parse().map_err(|_| format!("{name} isn't n/d"))?;
    let d: core::BigInt = d.parse().map_err(|_| format!("{name} isn't n/d"))?;
    if d.sign() != core::Sign::Plus {
        return Err(format!("{name} has a non-positive denominator"));
    }
    Ok(Some(core::BigRational::new(n, d)))
}

fn scope_from(v: &Value) -> Result<Scope, String> {
    Ok(Scope {
        account: AccountId::new(text(v, "account")?)?,
        asset: AssetId::new(text(v, "asset")?)?,
    })
}

fn node_from(v: &Value) -> Result<NodeId, String> {
    let origin = match (v.get("origin"), v.get("shortfall")) {
        (Some(o), None) => Origin::Fact(FactId::new(o.as_str().ok_or("origin isn't a string")?)?),
        (None, Some(s)) => {
            Origin::Shortfall(FactId::new(s.as_str().ok_or("shortfall isn't a string")?)?)
        }
        _ => return Err("a node has one origin or shortfall".into()),
    };
    let event = v
        .get("event")
        .map(|e| FactId::new(e.as_str().ok_or("event isn't a string")?))
        .transpose()?;
    Ok(NodeId { origin, event })
}
