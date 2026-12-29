//! The engine's inputs and outputs: books, scopes, nodes, realizations and diagnostics (spec §6,
//! §7, §10, §11, §15, §16).

use crate::checkpoint::Checkpoint;
use crate::fact::{AccountId, AssetId, ExpenseKind, Fact, FactId, IncomeKind, Timestamp};
use num_bigint::BigInt;
use num_rational::BigRational;
use std::collections::BTreeMap;

/// A method: a matcher plus a coster (§8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// Oldest first: by `acquired_at`, then origin, then the node's position in the fold.
    Fifo,
    /// FIFO's order reversed.
    Lifo,
    /// Highest unit cost first, then FIFO's order. An unknown cost blocks matching (§11).
    Hifo,
    /// A moving-average pool per scope (§8.1).
    Avg,
    /// The origins a `LotSelect` names, each origin's nodes oldest first (§8.2). No fallback,
    /// except in the reporting currency, where the choice can't change any value: FIFO.
    SpecId,
}

/// A book (§10): the method and reporting currency before any election, and the regime.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Book {
    pub method: Method,
    pub reporting_currency: AssetId,
    pub regime: String,
}

/// What the engine is asked to compute (§15, the part this slice supports).
#[derive(Clone, Debug)]
pub struct ComputeRequest {
    pub book: Book,
    /// In any order: the engine orders them (§4). Every asset a fact names, and the book's
    /// reporting currency, needs exactly one `asset_info` among them (§5), unless an
    /// `asset_alias` reads it as another asset. When resuming from a checkpoint: every fact after
    /// its cut, every fact those name or are named by (links, selections, the other side of a
    /// transfer), and every asset info, asset alias and account info. Facts at or
    /// before the cut are read only as references; sending all facts is also correct.
    pub facts: Vec<Fact>,
    /// Fold only facts whose effective time is at or before this.
    pub as_of: Option<Timestamp>,
    /// Resume from this instead of from zero (§14).
    pub checkpoint: Option<Checkpoint>,
    /// When the system learned each fact (record metadata, §3). Needed for every fact once a
    /// period is closed (§13): a close holds what was recorded after it.
    pub recorded_at: BTreeMap<FactId, Timestamp>,
    /// The book as known then (§13): only facts recorded at or before it count, as if the others
    /// were never sent. Every fact then needs its `recorded_at`. A checkpoint resumes only under
    /// the `known_as_of` it was made under.
    pub known_as_of: Option<Timestamp>,
    /// Whether the result carries the graph (§7, §15).
    pub output: Output,
}

/// How much a result carries (§15).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Output {
    /// Everything but the graph.
    #[default]
    Summary,
    /// The graph too.
    Full,
}

/// An account (or wallet) and an asset (§6).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Scope {
    pub account: AccountId,
    pub asset: AssetId,
}

/// Where a node's quantity first entered tracking. Kept through transfers and carry-over
/// exchanges (§7.3).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Origin {
    /// The fact that created the intake.
    Fact(FactId),
    /// A shortfall: quantity spent beyond what was open, at this event (§11).
    Shortfall(FactId),
}

/// A node's identity within its scope: `origin@event` (§7.3). `event` is absent for the node an
/// intake created, and names the fact that produced it otherwise: the spend that left a
/// remainder, or the event that carried quantity in.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId {
    pub origin: Origin,
    pub event: Option<FactId>,
}

/// What a spend consumed, or what is open: a lot-based node, or an AVG pool state named by the
/// event that produced it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Holding {
    Node(NodeId),
    Pool(FactId),
    /// Quantity of `origin` on its way to the transfer in `into` (§10.1: realized when the
    /// reporting currency changes to its asset).
    Transit {
        into: FactId,
        origin: Origin,
    },
}

/// An exact value with its rounding to its currency's minor unit (§16).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Money {
    pub exact: BigRational,
    /// Minor units of the currency.
    pub rounded: BigInt,
}

/// One consumed part of a realization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edge {
    pub from: Holding,
    /// Base units of the realization's asset.
    pub qty: BigInt,
    /// `None` when unknown. Rounded parts sum exactly to the rounded basis (§16).
    pub cost: Option<Money>,
}

/// A disposal (§15).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Realization {
    pub event: FactId,
    pub scope: Scope,
    /// The reporting currency its money is in: the one in force at its event (§10.1).
    pub currency: AssetId,
    pub qty: BigInt,
    pub proceeds: Option<Money>,
    pub basis: Option<Money>,
    /// Rounded proceeds − rounded basis, in minor units (§16). `None` when either is unknown.
    pub gain: Option<BigInt>,
    pub edges: Vec<Edge>,
    /// Proceeds or basis is unknown.
    pub incomplete: bool,
    /// The event was valued by a user's price override (§9.2).
    pub override_valued: bool,
}

/// Income recognized (§9.3): an intake at fair value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Income {
    pub event: FactId,
    pub scope: Scope,
    /// The reporting currency its value is in.
    pub currency: AssetId,
    pub qty: BigInt,
    pub kind: IncomeKind,
    pub accrued_at: Option<Timestamp>,
    /// Fair value; `None` when no price gives it.
    pub value: Option<Money>,
    /// A user's price override valued it (§9.2).
    pub override_valued: bool,
}

/// Cost that left tracking as an expense (§9.4): a fee nothing it paid for can carry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expense {
    pub event: FactId,
    pub scope: Scope,
    /// The reporting currency its cost is in.
    pub currency: AssetId,
    pub qty: BigInt,
    pub kind: ExpenseKind,
    /// `None` when unknown.
    pub cost: Option<Money>,
}

/// An open node or pool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Open {
    pub holding: Holding,
    pub scope: Scope,
    /// The reporting currency its cost is in: the one in force at the end.
    pub currency: AssetId,
    pub qty: BigInt,
    pub cost: Option<Money>,
    /// Absent for AVG pools.
    pub acquired_at: Option<Timestamp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

/// The diagnostic kinds this slice raises (§11). An open set: consumers tolerate unknown kinds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticKind {
    /// A spend larger than the open quantity.
    Shortfall,
    /// An intake whose basis isn't known.
    UnknownBasis,
    /// A value the book needs has no price in the reporting currency.
    MissingPrice,
    /// A dangling transfer out: the nodes left tracking.
    LeftTracking,
    /// A link that doesn't connect a transfer out to a transfer in of the same asset.
    InvalidLink,
    /// A transfer side linked more than once: all its links are ignored.
    ConflictingLinks,
    /// HIFO can't choose between nodes when one's cost is unknown: blocks the scope (§11).
    HifoUnknownBasis,
    /// The scope is blocked because a blocked scope feeds it.
    BlockedUpstream,
    /// A planner produced an invalid plan; the event wasn't applied (§10).
    RegimeViolation,
    /// Spec ID: a spend that needs a choice has no selection. Blocks the scope.
    PendingSelection,
    /// Spec ID: a selection that can't be applied. Blocks the scope, except in the reporting
    /// currency (a warning there: FIFO is used).
    InvalidSelection,
    /// Spec ID: several selections name one spend. None of them is used.
    ConflictingSelections,
    /// A fiscal period overlapping an earlier one (§13). Raised at the later one.
    OverlappingPeriods,
    /// An election naming a withdrawn period (§8.3, §10). It has no effect.
    InvalidElection,
    /// A basis declaration naming something other than an intake of unknown basis, or giving a
    /// date it can't (§9). It isn't used.
    InvalidDeclaration,
    /// Several basis declarations for one intake. None of them is used.
    ConflictingDeclarations,
    /// A price observation for an event that's absent or that no book prices (§9.2). Not used.
    InvalidPrice,
    /// Observations of the deciding rank give different prices for one side of an event (§9.2).
    /// None is used, nor any lower rank: the value is unknown.
    ConflictingPrices,
    /// A fee naming a fact that isn't there (§9.4). It's paid as an expense at its own time.
    InvalidFee,
    /// A close naming a withdrawn period (§13). It closes nothing.
    InvalidClose,
    /// A fact recorded after a close that would change the closed books (§13). It's computed as
    /// if absent, until the period is reopened or the fact dismissed; later periods may change.
    HeldForReview,
    /// A dismissed fact (§13), folded at the end of the closed periods instead of at its time.
    CarriedForward,
    /// A reorganization's output fell between whole base units and was rounded down (§9.7):
    /// the cash in lieu is recorded on its own.
    FractionalOutput,
    /// A balance snapshot that differs from the balance the facts state (§12).
    UnexplainedBalanceChange,
    /// Snapshots of one scope at one time that disagree (§12). None is compared.
    ConflictingSnapshots,
}

impl DiagnosticKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shortfall => "shortfall",
            Self::UnknownBasis => "unknown_basis",
            Self::MissingPrice => "missing_price",
            Self::LeftTracking => "left_tracking",
            Self::InvalidLink => "invalid_link",
            Self::ConflictingLinks => "conflicting_links",
            Self::HifoUnknownBasis => "hifo_unknown_basis",
            Self::BlockedUpstream => "blocked_upstream",
            Self::RegimeViolation => "regime_violation",
            Self::PendingSelection => "pending_selection",
            Self::InvalidSelection => "invalid_selection",
            Self::ConflictingSelections => "conflicting_selections",
            Self::OverlappingPeriods => "overlapping_periods",
            Self::InvalidElection => "invalid_election",
            Self::InvalidDeclaration => "invalid_declaration",
            Self::ConflictingDeclarations => "conflicting_declarations",
            Self::InvalidPrice => "invalid_price",
            Self::ConflictingPrices => "conflicting_prices",
            Self::InvalidFee => "invalid_fee",
            Self::InvalidClose => "invalid_close",
            Self::HeldForReview => "held_for_review",
            Self::CarriedForward => "carried_forward",
            Self::FractionalOutput => "fractional_output",
            Self::UnexplainedBalanceChange => "unexplained_balance_change",
            Self::ConflictingSnapshots => "conflicting_snapshots",
        }
    }

    /// Whether the kind can block its scope from its event onward.
    pub fn blocks(self) -> bool {
        matches!(
            self,
            Self::HifoUnknownBasis
                | Self::BlockedUpstream
                | Self::PendingSelection
                | Self::InvalidSelection
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub kind: DiagnosticKind,
    pub severity: Severity,
    /// The fact it's about.
    pub at: FactId,
    pub scope: Option<Scope>,
    /// Base units of the scope's asset, when a quantity is involved.
    pub qty: Option<BigInt>,
}

impl Diagnostic {
    /// Whether this diagnostic blocked its scope: a blocking kind raised as an error.
    pub fn blocks(&self) -> bool {
        self.kind.blocks() && self.severity == Severity::Error && self.scope.is_some()
    }
}

/// The result of a computation (§15). Realizations and diagnostics are in fold order; open
/// holdings by scope, then in their method's order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComputeResult {
    /// Only those of the facts folded in this computation (after the checkpoint's cut).
    pub realizations: Vec<Realization>,
    /// Like realizations: only those of the facts folded in this computation.
    pub income: Vec<Income>,
    pub expenses: Vec<Expense>,
    pub open: Vec<Open>,
    /// Only those raised in this computation.
    pub diagnostics: Vec<Diagnostic>,
    /// One entry per balance snapshot folded in this computation (§12), like realizations.
    pub reconciliation: Vec<Reconciliation>,
    /// The fiscal periods this book is elected to file (§10.2), by period start: from every
    /// filing election folded, in this or an earlier computation.
    pub filing: Vec<FactId>,
    /// Every asset's scale, from the `asset_info` facts that count (§5): the decimals each
    /// quantity is written with. An aliased asset has none: the result names only its target.
    pub scales: BTreeMap<AssetId, u32>,
    /// The aliases applied (§5): each aliased asset, and the asset it was read as throughout.
    pub aliases: BTreeMap<AssetId, AssetId>,
    /// With `output: full`: the graph of the facts folded in this computation (§7, §15).
    pub graph: Option<Graph>,
    /// The state at the end, cut at the last fact folded (in this or an earlier computation), so
    /// the same facts give the same checkpoint however they were split.
    pub checkpoint: Checkpoint,
}

/// The part of the graph (§7) the facts folded in a computation made: every node they created,
/// every flow out of a node they spent, and every cost they restated. A node is written once, when
/// it's created, so the graphs of a computation cut anywhere and its resume append to the graph
/// of the whole. Each list is in fold order, and within one event by scope, then holding.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Graph {
    pub nodes: Vec<GraphNode>,
    pub flows: Vec<Flow>,
    pub restated: Vec<Restated>,
}

/// A node as it was created (§7.1): a lot-based node (an intake, a remainder, quantity carried
/// in, a shortfall), an AVG pool state, or a transit group. It's created by its ID's event: a
/// node's `event`, else its origin's fact (a shortfall's at its event); a pool state's; a transit
/// group's transfer out, named by the transfer in it goes to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphNode {
    pub event: FactId,
    /// A transit group's is the scope it's on its way to.
    pub scope: Scope,
    pub holding: Holding,
    /// Base units of the scope's asset.
    pub qty: BigInt,
    /// The reporting currency its cost is in, at its event.
    pub currency: AssetId,
    pub cost: Option<Money>,
    /// Absent for pool states.
    pub acquired_at: Option<Timestamp>,
    /// A remainder's: the node it's what's left of. A pool state's: the state before it, when
    /// that held anything.
    pub parent: Option<Holding>,
}

/// One spend's quantity out of a node (§7.2), and where its cost went: one or more destinations
/// share it (fees spread over several nodes, a reorganization's basis fractions). A node is spent
/// whole, exactly once: its flows are all at one event, their quantities add up to the node's, and
/// their exact costs to its cost (`qty` counts once however many destinations share it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Flow {
    pub event: FactId,
    pub scope: Scope,
    pub from: Holding,
    /// Base units of the scope's asset.
    pub qty: BigInt,
    /// The reporting currency its costs are in.
    pub currency: AssetId,
    /// By destination.
    pub to: Vec<Part>,
}

/// A destination's share of a flow's cost. `None` when unknown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub to: Destination,
    pub cost: Option<Money>,
}

/// Where a flow's cost goes. A realization, an expense or proceeds is the event's, in its scope.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Destination {
    /// A node, pool state or transit group the event created (or what's left of the node).
    Holding { scope: Scope, holding: Holding },
    /// The basis of the event's realization in this scope.
    Realization(Scope),
    /// Subtracted from the proceeds of the event's realization in this scope: a fee (§9.4).
    Proceeds(Scope),
    /// The cost of the event's expense in this scope (§9.4).
    Expense(Scope),
    /// Out of tracking: a dangling transfer out, or into a blocked scope (§7.1).
    Sink,
}

/// A cost restated at a change of reporting currency (§10.1): the holding keeps its ID, and costs
/// this from the event on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Restated {
    pub event: FactId,
    pub scope: Scope,
    pub holding: Holding,
    pub currency: AssetId,
    pub cost: Option<Money>,
}

/// A balance snapshot compared with the balance the facts state at it (§12).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reconciliation {
    pub snapshot: FactId,
    pub scope: Scope,
    /// Base units, negative for a balance owed.
    pub observed: BigInt,
    /// What the facts folded before it move into and out of the scope, in base units: negative
    /// when more left than came in.
    pub computed: BigInt,
    pub status: ReconciliationStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReconciliationStatus {
    Matched,
    /// `unexplained_balance_change`: observed − computed is what's unexplained.
    Differs,
    /// `conflicting_snapshots`: another snapshot of the scope at the same time disagrees; none
    /// is compared.
    Conflicting,
}

impl ReconciliationStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Matched => "matched",
            Self::Differs => "differs",
            Self::Conflicting => "conflicting",
        }
    }
}

/// Input the engine refuses as a whole: no partial result is produced from it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputError {
    pub at: Option<FactId>,
    pub message: String,
}
