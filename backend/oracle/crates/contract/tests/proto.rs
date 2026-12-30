//! The event proto (`contract/proto/v1/events.proto`): it compiles from the include root, its
//! package is the one its path implies, every message it holds is an event type with a complete
//! catalog entry (`bus/contract/proto/v1/catalog.proto`), and every enum value says when it arrives,
//! no later than the release.

use prost_reflect::{DescriptorPool, ExtensionDescriptor, Value};
use zeretra_oracle_contract::{PROTO_ROOT, RELEASE_FILE, semver};

const EVENTS: &str = "oracle/contract/proto/v1/events.proto";

fn pool() -> DescriptorPool {
    protox::Compiler::new([PROTO_ROOT])
        .expect("the include root opens")
        .include_imports(true)
        .open_file(EVENTS)
        .unwrap_or_else(|e| panic!("{EVENTS} doesn't compile: {e}"))
        .descriptor_pool()
}

fn extension(pool: &DescriptorPool, name: &str) -> ExtensionDescriptor {
    pool.get_extension_by_name(name)
        .unwrap_or_else(|| panic!("{name} is defined"))
}

fn release() -> (u64, u64, u64) {
    let release: toml::Table = std::fs::read_to_string(RELEASE_FILE)
        .expect("release.toml is readable")
        .parse()
        .expect("release.toml parses");
    semver(release["release"].as_str().expect("release is a string"))
}

#[test]
fn the_package_is_the_one_its_path_implies() {
    let pool = pool();
    let file = pool
        .get_file_by_name(EVENTS)
        .expect("events.proto is in the pool");
    assert_eq!(file.package_name(), "zeretra.oracle.v1");
}

#[test]
fn every_message_is_an_event_type_with_a_complete_entry() {
    let pool = pool();
    let event = extension(&pool, "zeretra.bus.v1.event");
    let file = pool
        .get_file_by_name(EVENTS)
        .expect("events.proto is in the pool");
    let messages: Vec<_> = file.messages().collect();
    assert!(!messages.is_empty());
    for message in messages {
        let name = message.full_name().to_owned();
        let options = message.options();
        assert!(options.has_extension(&event), "{name} has no event option");
        let entry = options.get_extension(&event);
        let entry = entry.as_message().expect("the entry is a message");
        let text = |field: &str| -> String {
            entry
                .get_field_by_name(field)
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default()
        };
        let number = |field: &str| -> i32 {
            entry
                .get_field_by_name(field)
                .and_then(|v| v.as_enum_number())
                .unwrap_or_default()
        };

        let ty = text("type");
        let (base, major) = ty
            .rsplit_once(".v")
            .unwrap_or_else(|| panic!("{name}: type {ty} isn't name.vN"));
        assert!(
            !base.is_empty()
                && base.split('.').all(
                    |p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
                ),
            "{name}: type {ty} isn't lower-case dotted words"
        );
        let major: u64 = major
            .parse()
            .unwrap_or_else(|_| panic!("{name}: type {ty} has no major"));
        assert_eq!(
            semver(&text("version")).0,
            major,
            "{name}: version's major isn't the type's"
        );
        assert_eq!(
            format!("zeretra.oracle.v{major}"),
            file.package_name(),
            "{name}: a type's major is its package's"
        );
        assert_ne!(number("key_kind"), 0, "{name}: no key kind");
        assert_ne!(number("scope"), 0, "{name}: no scope");
        assert!(!text("meaning").is_empty(), "{name}: no meaning");
        assert!(
            semver(&text("arrives")) <= release(),
            "{name}: arrives after the release"
        );
    }
}

#[test]
fn prices_observed_is_global_and_keyed_by_price_series() {
    let pool = pool();
    let event = extension(&pool, "zeretra.bus.v1.event");
    let message = pool
        .get_message_by_name("zeretra.oracle.v1.PricesObserved")
        .expect("PricesObserved exists");
    let options = message.options();
    let entry = options.get_extension(&event);
    let entry = entry.as_message().expect("the entry is a message").clone();
    let value_name = |field: &str, enum_name: &str| {
        let number = entry
            .get_field_by_name(field)
            .and_then(|v| v.as_enum_number())
            .expect("an enum value");
        pool.get_enum_by_name(enum_name)
            .expect("the enum exists")
            .get_value(number)
            .expect("a known value")
            .name()
            .to_owned()
    };
    assert_eq!(
        entry.get_field_by_name("type").as_deref(),
        Some(&Value::String("prices.observed.v1".into()))
    );
    assert_eq!(value_name("scope", "zeretra.bus.v1.Scope"), "SCOPE_GLOBAL");
    assert_eq!(
        value_name("key_kind", "zeretra.bus.v1.KeyKind"),
        "KEY_KIND_PRICE_SERIES"
    );
}

/// Open enums (`docs/architecture.md` §4.1): every value but the zero one records its arrival.
#[test]
fn every_enum_value_arrives_no_later_than_the_release() {
    let pool = pool();
    let arrives = extension(&pool, "zeretra.bus.v1.arrives");
    let mut checked = 0;
    for file in pool.files() {
        if !file.package_name().starts_with("zeretra.") {
            continue;
        }
        for en in file.enums() {
            for value in en.values() {
                let name = value.full_name().to_owned();
                let options = value.options();
                if value.number() == 0 {
                    assert!(
                        name.ends_with("_UNSPECIFIED"),
                        "{name}: the zero value is UNSPECIFIED"
                    );
                    assert!(!options.has_extension(&arrives), "{name}: zero arrives");
                    continue;
                }
                assert!(options.has_extension(&arrives), "{name}: no arrival");
                let release_text = options.get_extension(&arrives);
                let text = release_text.as_str().expect("a release string");
                assert!(
                    semver(text) <= release(),
                    "{name}: arrives after the release"
                );
                checked += 1;
            }
        }
    }
    assert!(checked >= 3, "the oracle's and bus's enums were checked");
}
