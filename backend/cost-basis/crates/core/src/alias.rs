//! Asset aliases (spec D5, §5): two asset IDs that were always one asset. Worked out once, before
//! the fold: every fact naming an aliased asset is read as naming its target, for the whole
//! history, so the fold, the planners and the output only ever see targets.

use crate::fact::{AssetId, Body, Fact, FactId};
use std::collections::{BTreeMap, BTreeSet};

/// The assets every alias among `facts` ties together, each to its component's least ID: closes
/// judge an alias, or a scale, from the first use of any asset it could merge (§13). Built from
/// every alias that counts under the retractions, held or not, so it never depends on a review
/// it feeds; a cycle or a second target only joins more.
pub(crate) fn components<'a>(
    facts: impl Iterator<Item = &'a Fact>,
) -> BTreeMap<&'a AssetId, &'a AssetId> {
    let mut parent: BTreeMap<&AssetId, &AssetId> = BTreeMap::new();
    fn root<'a>(parent: &BTreeMap<&'a AssetId, &'a AssetId>, mut a: &'a AssetId) -> &'a AssetId {
        while let Some(&p) = parent.get(a) {
            if p == a {
                break;
            }
            a = p;
        }
        a
    }
    for fact in facts {
        if let Body::AssetAlias { asset, alias_of } = &fact.body {
            let (a, b) = (root(&parent, asset), root(&parent, alias_of));
            let (low, high) = if a <= b { (a, b) } else { (b, a) };
            parent.insert(high, low);
            parent.entry(low).or_insert(low);
        }
    }
    let keys: Vec<&AssetId> = parent.keys().copied().collect();
    keys.into_iter().map(|a| (a, root(&parent, a))).collect()
}

/// The aliases in force: each aliased asset and the asset it's finally read as, through any
/// chain. `aliases` are the counting aliases not held. A self-alias, an asset aliased twice and a
/// cycle are refused (fact, why); none of them is in the result.
pub(crate) fn resolve<'a>(
    aliases: impl Iterator<Item = &'a Fact>,
) -> (BTreeMap<AssetId, AssetId>, Vec<(&'a FactId, String)>) {
    let mut errors = Vec::new();
    let mut next: BTreeMap<&AssetId, (&FactId, &AssetId)> = BTreeMap::new();
    for fact in aliases {
        let Body::AssetAlias { asset, alias_of } = &fact.body else {
            continue;
        };
        if asset == alias_of {
            errors.push((&fact.id, format!("{asset} can't be an alias of itself")));
        } else if next.contains_key(asset) {
            errors.push((&fact.id, format!("{asset} has two aliases")));
        } else {
            next.insert(asset, (&fact.id, alias_of));
        }
    }
    let mut resolved = BTreeMap::new();
    for (&asset, &(id, _)) in &next {
        let mut seen = BTreeSet::from([asset]);
        let mut at = asset;
        let mut cyclic = false;
        while let Some(&(_, to)) = next.get(at) {
            if !seen.insert(to) {
                cyclic = true;
                break;
            }
            at = to;
        }
        if cyclic {
            errors.push((id, format!("{asset}'s alias leads back through a cycle")));
        } else {
            resolved.insert(asset.clone(), at.clone());
        }
    }
    (resolved, errors)
}

/// The fact as the engine reads it: every asset it names replaced by its target. `None` when it
/// names no aliased asset. An info and an alias are about the asset itself, so never rewritten.
pub(crate) fn rewrite(fact: &Fact, aliases: &BTreeMap<AssetId, AssetId>) -> Option<Fact> {
    if aliases.is_empty() || !fact.assets().iter().any(|a| aliases.contains_key(*a)) {
        return None;
    }
    let mut out = fact.clone();
    let mut changed = false;
    for asset in out.assets_mut() {
        if let Some(to) = aliases.get(asset) {
            *asset = to.clone();
            changed = true;
        }
    }
    changed.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fact::Timestamp;

    fn alias(id: &str, asset: &str, of: &str) -> Fact {
        Fact {
            id: FactId::new(id).unwrap(),
            occurred_at: Timestamp::parse("2026-01-01T00:00:00.000000Z").unwrap(),
            source: "manual".into(),
            source_sequence: None,
            body: Body::AssetAlias {
                asset: AssetId::new(asset).unwrap(),
                alias_of: AssetId::new(of).unwrap(),
            },
        }
    }

    fn a(s: &str) -> AssetId {
        AssetId::new(s).unwrap()
    }

    #[test]
    fn chains_resolve_through() {
        let facts = [alias("a1", "XBT", "BTC"), alias("a2", "BTC", "btc")];
        let (resolved, errors) = resolve(facts.iter());
        assert!(errors.is_empty());
        assert_eq!(resolved[&a("XBT")], a("btc"));
        assert_eq!(resolved[&a("BTC")], a("btc"));
        let c = components(facts.iter());
        assert_eq!(c[&a("XBT")], c[&a("btc")]);
    }

    #[test]
    fn refusals() {
        let facts = [
            alias("a1", "X", "X"),
            alias("a2", "Y", "Z"),
            alias("a3", "Y", "W"),
            alias("a4", "P", "Q"),
            alias("a5", "Q", "P"),
        ];
        let (resolved, errors) = resolve(facts.iter());
        let ids: Vec<&str> = errors.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["a1", "a3", "a4", "a5"]);
        assert!(!resolved.contains_key(&a("P")) && !resolved.contains_key(&a("Q")));
        assert_eq!(resolved[&a("Y")], a("Z"));
        // Components join across a cycle and a second target alike.
        let c = components(facts.iter());
        assert_eq!(c[&a("Y")], c[&a("W")]);
        assert_eq!(c[&a("P")], c[&a("Q")]);
    }
}
