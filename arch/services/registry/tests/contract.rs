// Generated from arch-scaffold template service/1 for registry. Edit freely: `arch-scaffold drift registry` compares it with the current template.
//! Consumer contract test (CLAUDE.md rule 11): what a consumer of the registry HTTP API expects, verified against the
//! provider in this process over real TCP. ARCH 35 moves expectations like these to a contract broker, where each
//! consumer publishes its own and the provider verifies them all.
#![forbid(unsafe_code)]

use std::rc::Rc;

use arch_chassis::{LISTEN_ENV, Options, start};
use arch_http::client::{ClientRequest, H1Client};
use crossdb_rt::{RealRuntime, RuntimeConfig};

/// One request a consumer sends and the response it relies on.
struct Expectation {
    path: &'static str,
    status: u16,
    content_type: &'static str,
    /// The exact body, or for a problem, a piece of it.
    body: &'static str,
}

const EXPECTATIONS: [Expectation; 2] = [
    Expectation {
        path: "/registry/v1/items/sample-1",
        status: 200,
        content_type: "application/json",
        body: r#"{"id":"sample-1","name":"Sample item 1"}"#,
    },
    Expectation {
        path: "/registry/v1/items/nope",
        status: 404,
        content_type: "application/problem+json",
        body: r#""code":"registry-item-missing""#,
    },
];

#[test]
fn the_provider_meets_every_consumer_expectation() {
    let config = RuntimeConfig {
        cores: 1,
        ..RuntimeConfig::default()
    };
    let failures = RealRuntime::block_on(config, |rt| async move {
        let options = Options {
            env: Rc::new(|k| (k == LISTEN_ENV).then(|| "127.0.0.1:0".to_string())),
            ..Options::default()
        };
        let service = registry::Service::new(registry::Items::sample());
        let running = start(&rt, service, options).expect("the service starts");
        let mut failures = Vec::new();
        for e in &EXPECTATIONS {
            let mut client = H1Client::connect(&rt, running.addr).await.expect("connect");
            let r = client
                .send(&ClientRequest::get(e.path, "registry"))
                .await
                .expect("a response");
            let body = String::from_utf8_lossy(&r.body).into_owned();
            let ok_body = if e.status < 400 {
                body == e.body
            } else {
                body.contains(e.body)
            };
            if r.status != e.status
                || r.headers.get_str("content-type") != Some(e.content_type)
                || !ok_body
            {
                failures.push(format!(
                    "GET {}: expected {} {} {}, got {} {:?} {body}",
                    e.path,
                    e.status,
                    e.content_type,
                    e.body,
                    r.status,
                    r.headers.get_str("content-type")
                ));
            }
        }
        running.stop().await.expect("the service stops");
        failures
    })
    .expect("the runtime runs");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn the_event_carries_the_created_item() {
    let item = contract_registry::Item {
        id: "sample-1".to_string(),
        name: "Sample item 1".to_string(),
    };
    assert_eq!(registry::item_created(&item).item, item);
}
