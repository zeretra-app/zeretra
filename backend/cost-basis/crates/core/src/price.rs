//! Price observations (spec §9.2): every `PriceObservation` that names an event, checked once
//! before the fold and indexed by that event. Read before the fold, like declarations, so a price
//! written after the event still values it. The engine never picks a price by time: which candle
//! applies to an event is the writer's choice, made by naming the event.

use crate::fact::{Amount, AssetId, Body, Exchange, Fact, FactId, Observer};
use crate::model::{Diagnostic, DiagnosticKind, Severity};
use crate::number::decimal_value;
use num_rational::BigRational;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug)]
struct Observed {
    id: FactId,
    asset: AssetId,
    quote: AssetId,
    price: BigRational,
    observer: Observer,
}

#[derive(Debug, Default)]
pub(crate) struct Prices {
    /// event → the observations naming it.
    by_event: BTreeMap<FactId, Vec<Observed>>,
    /// Diagnostics about `PriceObservation` facts, raised when they're folded.
    pub problems: BTreeMap<FactId, Diagnostic>,
}

/// What the observations say a value is.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Priced {
    /// No observation gives it.
    Unknown,
    /// `by_user`: a user's override decided it.
    Known { value: BigRational, by_user: bool },
    /// The deciding rank disagrees: these observations, none of them used.
    Conflicting(Vec<FactId>),
}

/// The kinds an observation may price: an exchange's value, an income's fair value, the basis
/// of an intake given in another currency (an opening balance's, or a transfer in's declared
/// cost, or a positive adjustment's), the rate a reporting currency changes at (§10.1), or the
/// cash a reorganization pays (§9.7).
fn priceable(fact: &Fact) -> bool {
    matches!(
        fact.body,
        Body::Exchange(_)
            | Body::Income { .. }
            | Body::OpeningBalance { .. }
            | Body::TransferIn(_)
            | Body::ReportingCurrency { .. }
            | Body::Adjustment { .. }
            | Body::Reorganization { .. }
    )
}

pub(crate) fn prices(facts: &BTreeMap<&FactId, &Fact>) -> Prices {
    let mut result = Prices::default();
    for fact in facts.values() {
        let Body::PriceObservation {
            asset,
            quote,
            price,
            observer,
            for_event: Some(event),
        } = &fact.body
        else {
            continue;
        };
        if facts.get(event).is_some_and(|e| priceable(e)) {
            result
                .by_event
                .entry(event.clone())
                .or_default()
                .push(Observed {
                    id: fact.id.clone(),
                    asset: asset.clone(),
                    quote: quote.clone(),
                    price: decimal_value(price),
                    observer: *observer,
                });
        } else {
            result.problems.insert(
                fact.id.clone(),
                Diagnostic {
                    kind: DiagnosticKind::InvalidPrice,
                    severity: Severity::Error,
                    at: fact.id.clone(),
                    scope: None,
                    qty: None,
                },
            );
        }
    }
    result
}

impl Prices {
    /// What `observer`'s observations for `event` say one whole unit of `asset` is worth in
    /// `rc`, read directly (`asset` in `rc`) or inverted (`rc` in `asset`). Several observations
    /// agreeing on one price are one answer.
    fn rank(&self, event: &FactId, observer: Observer, asset: &AssetId, rc: &AssetId) -> Priced {
        let mut ids = Vec::new();
        let mut values = BTreeSet::new();
        for o in self.by_event.get(event).into_iter().flatten() {
            if o.observer != observer {
                continue;
            }
            let value = if &o.asset == asset && &o.quote == rc {
                o.price.clone()
            } else if &o.asset == rc && &o.quote == asset {
                o.price.recip()
            } else {
                continue;
            };
            ids.push(o.id.clone());
            values.insert(value);
        }
        let mut values = values.into_iter();
        match (values.next(), values.next()) {
            (None, _) => Priced::Unknown,
            (Some(value), None) => Priced::Known {
                value,
                by_user: observer == Observer::User,
            },
            (Some(_), Some(_)) => Priced::Conflicting(ids),
        }
    }

    /// One whole unit of `asset` in `rc` for `event`: the first observer that gives any price
    /// decides, a user's override first.
    pub fn price(&self, event: &FactId, asset: &AssetId, rc: &AssetId) -> Priced {
        for observer in [Observer::User, Observer::Exchange, Observer::Oracle] {
            match self.rank(event, observer, asset, rc) {
                Priced::Unknown => {}
                decided => return decided,
            }
        }
        Priced::Unknown
    }

    /// The value in `rc` of an exchange with no reporting-currency side (§9): a user's override
    /// first, then the exchange's own valuation (converted when it's in another currency), then
    /// a venue's price, then an oracle's. Within a rank, the price of what's received is preferred
    /// to the price of what's given.
    pub fn exchange(&self, event: &FactId, x: &Exchange, rc: &AssetId) -> Priced {
        self.value(event, &[&x.get, &x.give], x.valuation.as_ref(), rc)
    }

    /// The fair value in `rc` of an income (§9.3), by the same ranks as an exchange, with one side.
    pub fn income(
        &self,
        event: &FactId,
        received: &Amount,
        valuation: Option<&Amount>,
        rc: &AssetId,
    ) -> Priced {
        self.value(event, &[received], valuation, rc)
    }

    /// The value of an event whose `sides` (preferred first) can be priced, with its own
    /// `valuation`.
    fn value(
        &self,
        event: &FactId,
        sides: &[&Amount],
        valuation: Option<&Amount>,
        rc: &AssetId,
    ) -> Priced {
        let side = |observer| {
            for amount in sides {
                match self.rank(event, observer, &amount.asset, rc) {
                    Priced::Unknown => {}
                    Priced::Known { value, by_user } => {
                        return Priced::Known {
                            value: decimal_value(&amount.qty) * value,
                            by_user,
                        };
                    }
                    conflict => return conflict,
                }
            }
            Priced::Unknown
        };
        match side(Observer::User) {
            Priced::Unknown => {}
            decided => return decided,
        }
        if let Some(v) = valuation {
            let own = if &v.asset == rc {
                Priced::Known {
                    value: decimal_value(&v.qty),
                    by_user: false,
                }
            } else {
                match self.price(event, &v.asset, rc) {
                    Priced::Known { value, .. } => Priced::Known {
                        value: decimal_value(&v.qty) * value,
                        by_user: false,
                    },
                    other => other,
                }
            };
            if own != Priced::Unknown {
                return own;
            }
        }
        for observer in [Observer::Exchange, Observer::Oracle] {
            match side(observer) {
                Priced::Unknown => {}
                decided => return decided,
            }
        }
        Priced::Unknown
    }
}
