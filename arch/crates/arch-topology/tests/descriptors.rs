//! The descriptor checks (wiki ARCH-Topology-Format, "Checks"): a unit's service is a `kind: service` descriptor
//! listed by exactly one `kind: host`, and every service it consumes has a unit in the same topology.
#![forbid(unsafe_code)]

use arch_catalog_model::ServiceDescriptor;
use arch_topology::{check_descriptors, code, parse};

fn desc(text: &str) -> ServiceDescriptor {
    arch_descriptor::parse(text.as_bytes()).unwrap_or_else(|e| panic!("{e}\n{text}"))
}

fn service(name: &str, consumes: &[&str]) -> ServiceDescriptor {
    let mut t = format!(
        "format: 1\nkind: service\nname: {name}\ncontext: {name}\nowner: crossdock-core\ntier: 1\n"
    );
    if !consumes.is_empty() {
        t.push_str("consumes:\n");
        for c in consumes {
            t.push_str(&format!(
                "  - from: {c}\n    mode: async\n    pattern: conformist\n    events: Happened v1\n"
            ));
        }
    }
    desc(&t)
}

fn host(name: &str, services: &[&str]) -> ServiceDescriptor {
    let mut t = format!("format: 1\nkind: host\nname: {name}\nowner: crossdock-core\nservices:\n");
    for s in services {
        t.push_str(&format!("  - {s}\n"));
    }
    desc(&t)
}

fn topology(units: &[&str]) -> arch_topology::Topology {
    let mut t = String::from("format: 1\nname: t\nrouter:\n  listen: 127.0.0.1:8080\nunits:\n");
    for (i, u) in units.iter().enumerate() {
        t.push_str(&format!(
            "  - service: {u}\n    listen: 127.0.0.1:{}\n",
            9000 + i
        ));
    }
    parse(t.as_bytes()).unwrap()
}

fn codes(errors: &[arch_topology::Error]) -> Vec<(&'static str, String)> {
    errors.iter().map(|e| (e.code, e.pos.to_string())).collect()
}

#[test]
fn a_complete_topology_passes() {
    let descs = [
        service("pim", &[]),
        service("orders", &["pim"]),
        host("pim-host", &["pim"]),
        host("orders-host", &["orders"]),
    ];
    assert!(check_descriptors(&topology(&["pim", "orders"]), &descs).is_empty());
}

#[test]
fn a_subset_without_the_consumers_passes() {
    let descs = [
        service("pim", &[]),
        service("orders", &["pim"]),
        host("h", &["pim"]),
    ];
    assert!(check_descriptors(&topology(&["pim"]), &descs).is_empty());
}

#[test]
fn a_missing_provider_names_both_services() {
    let descs = [
        service("pim", &[]),
        service("orders", &["pim"]),
        host("orders-host", &["orders"]),
    ];
    let errors = check_descriptors(&topology(&["orders"]), &descs);
    assert_eq!(
        codes(&errors),
        [(code::MISSING_PROVIDER, "6:14".to_string())]
    );
    assert_eq!(
        errors[0].message,
        "orders consumes pim, which has no unit in this topology"
    );
}

#[test]
fn an_unknown_service_and_a_non_service_are_refused() {
    let descs = [host("pim", &["x"])];
    let errors = check_descriptors(&topology(&["nope", "pim"]), &descs);
    assert_eq!(
        codes(&errors),
        [
            (code::UNKNOWN_SERVICE, "6:14".to_string()),
            (code::UNKNOWN_SERVICE, "8:14".to_string())
        ]
    );
}

#[test]
fn a_service_needs_exactly_one_host() {
    let none = check_descriptors(&topology(&["pim"]), &[service("pim", &[])]);
    assert_eq!(codes(&none), [(code::NO_HOST, "6:14".to_string())]);
    let many = check_descriptors(
        &topology(&["pim"]),
        &[
            service("pim", &[]),
            host("a", &["pim"]),
            host("b", &["pim"]),
        ],
    );
    assert_eq!(codes(&many), [(code::MANY_HOSTS, "6:14".to_string())]);
    assert_eq!(many[0].message, "pim is listed by more than one host: a, b");
}

fn topology_3(units: &[&str]) -> arch_topology::Topology {
    let mut t = String::from(
        "format: 3\nname: t\nrouter:\n  listen: 127.0.0.1:8080\nregistry:\n  nodes:\n    - 127.0.0.1:8761\nunits:\n",
    );
    for (i, u) in units.iter().enumerate() {
        t.push_str(&format!(
            "  - service: {u}\n    listen: 127.0.0.1:{}\n",
            9000 + i
        ));
    }
    parse(t.as_bytes()).unwrap()
}

#[test]
fn in_format_3_the_registry_block_provides_registry() {
    let descs = [
        service("registry", &[]),
        service("orders", &["registry"]),
        host("orders-host", &["orders"]),
    ];
    assert!(check_descriptors(&topology_3(&["orders"]), &descs).is_empty());
    // In format 1 there is no registry block, so the consumer needs a unit.
    let errors = check_descriptors(&topology(&["orders"]), &descs);
    assert_eq!(
        codes(&errors),
        [(code::MISSING_PROVIDER, "6:14".to_string())]
    );
}

#[test]
fn in_format_3_the_registry_needs_its_service_descriptor() {
    let descs = [service("orders", &[]), host("orders-host", &["orders"])];
    let errors = check_descriptors(&topology_3(&["orders"]), &descs);
    assert_eq!(codes(&errors), [(code::UNKNOWN_SERVICE, "7:7".to_string())]);
}
