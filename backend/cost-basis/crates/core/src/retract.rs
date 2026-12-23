//! Retraction (spec §3.4): which facts count. A fact counts unless a retraction that counts names
//! it, so retracting a retraction brings its fact back. Worked out once, before validation, from
//! IDs alone: a withdrawn fact's content is never read, so a fact the engine would refuse can be
//! corrected by withdrawing it.

use crate::fact::{Body, Fact, FactId};
use std::collections::{BTreeMap, BTreeSet};

/// The outcome: which facts are withdrawn, and which retractions can't be resolved.
pub(crate) struct Retractions<'a> {
    pub withdrawn: BTreeSet<&'a FactId>,
    /// Retractions whose standing depends on itself through a cycle no counting retraction
    /// outside it breaks. The input is refused.
    pub cyclic: BTreeSet<&'a FactId>,
}

/// Resolves every fact's standing. A fact is decided once a retraction naming it is known to count
/// (withdrawn), or once every retraction naming it is known to be withdrawn (it counts). Facts no
/// retraction names count from the start. What's left undecided sits on a cycle.
pub(crate) fn resolve<'a>(facts: &BTreeMap<&'a FactId, &'a Fact>) -> Retractions<'a> {
    // fact → the retractions naming it
    let mut named_by: BTreeMap<&FactId, Vec<&FactId>> = BTreeMap::new();
    for fact in facts.values() {
        if let Body::Retract { fact: target, .. } = &fact.body {
            named_by.entry(target).or_default().push(&fact.id);
        }
    }
    // undecided fact → how many retractions naming it are still undecided
    let mut pending: BTreeMap<&FactId, usize> = BTreeMap::new();
    let mut counts: BTreeMap<&FactId, bool> = BTreeMap::new();
    let mut queue: Vec<&FactId> = Vec::new();
    for &id in facts.keys() {
        match named_by.get(id) {
            None => {
                counts.insert(id, true);
                queue.push(id);
            }
            Some(by) => {
                pending.insert(id, by.len());
            }
        }
    }
    while let Some(id) = queue.pop() {
        // A decided retraction decides or advances its target.
        let Body::Retract { fact: target, .. } = &facts[id].body else {
            continue;
        };
        let Some(left) = pending.get_mut(target) else {
            continue; // decided already, or not a fact of this input
        };
        if counts[id] {
            pending.remove(target);
            counts.insert(target, false);
            queue.push(target);
        } else {
            *left -= 1;
            if *left == 0 {
                pending.remove(target);
                counts.insert(target, true);
                queue.push(target);
            }
        }
    }
    Retractions {
        withdrawn: counts
            .iter()
            .filter(|(_, c)| !**c)
            .map(|(id, _)| *id)
            .collect(),
        cyclic: pending
            .keys()
            .copied()
            .filter(|id| matches!(facts[id].body, Body::Retract { .. }))
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fact::{Timestamp, Transfer};

    fn fact(id: &str, body: Body) -> Fact {
        Fact {
            id: FactId::new(id).unwrap(),
            occurred_at: Timestamp::parse("2026-01-01T00:00:00.000000Z").unwrap(),
            source: "manual".into(),
            source_sequence: None,
            body,
        }
    }
    fn retract(id: &str, target: &str) -> Fact {
        fact(
            id,
            Body::Retract {
                fact: FactId::new(target).unwrap(),
                reason: "test".into(),
            },
        )
    }

    fn run(facts: &[Fact]) -> (Vec<String>, Vec<String>) {
        let map = facts.iter().map(|f| (&f.id, f)).collect();
        let r = resolve(&map);
        let names = |s: BTreeSet<&FactId>| s.iter().map(|i| i.as_str().to_owned()).collect();
        (names(r.withdrawn), names(r.cyclic))
    }

    #[test]
    fn chains_alternate_and_cycles_are_found() {
        let transfer = || {
            Body::TransferIn(Transfer {
                account: crate::fact::AccountId::new("a").unwrap(),
                asset: crate::fact::AssetId::new("X").unwrap(),
                qty: crate::fact::Decimal::parse("1").unwrap(),
            })
        };
        let f = || fact("f", transfer());
        assert_eq!(run(&[f(), retract("r1", "f")]).0, ["f"]);
        assert_eq!(
            run(&[f(), retract("r1", "f"), retract("r2", "r1")]).0,
            ["r1"]
        );
        // Two retractions of one fact: withdrawing one leaves it withdrawn by the other.
        assert_eq!(
            run(&[
                f(),
                retract("r1", "f"),
                retract("r2", "f"),
                retract("r3", "r1")
            ])
            .0,
            ["f", "r1"]
        );
        // A cycle: undecidable, refused.
        let (_, cyclic) = run(&[retract("a", "b"), retract("b", "a")]);
        assert_eq!(cyclic, ["a", "b"]);
        assert_eq!(run(&[retract("a", "a")]).1, ["a"]);
        // A counting retraction from outside decides the cycle.
        let (withdrawn, cyclic) = run(&[retract("a", "b"), retract("b", "a"), retract("c", "a")]);
        assert_eq!((withdrawn, cyclic), (vec!["a".to_owned()], vec![]));
        // Naming a fact that isn't there withdraws nothing.
        assert_eq!(run(&[retract("r", "nowhere")]), (vec![], vec![]));
    }
}
