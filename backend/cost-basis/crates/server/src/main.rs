//! The cost-basis service (`docs/architecture.md` §7): a thin layer that joins the bus (through
//! `sdk/rust`), reads book inputs by reference, runs the core, and publishes results. Not
//! implemented yet: it only starts and exits.

fn main() {
    println!(
        "cost-basis engine {}: not implemented yet",
        zeretra_cost_basis_core::ENGINE_VERSION
    );
}
