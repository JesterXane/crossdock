//! The binding table (ARCH 8, decision 11; wiki ARCH-Contract-IDL-Format, "Location transparency"): for each service
//! a host calls, whether the call goes to the implementation in the same process or to an address over HTTP/2. A
//! generated `<Service>Binding` trait reads it and gives the `<Service>Caller`. A service with no binding is a
//! startup error (decision 26). The `native` binding is C# only (decision 1), so it has no Rust form. ARCH 9 will
//! fill the table from the topology manifest, and ARCH 11 will replace fixed addresses with discovery.
//!
//! The table lives here, beside the call model, because the generated wire packages that read it sit on the
//! foundation layer; `arch-rpc` re-exports it.

use std::collections::BTreeMap;
use std::fmt;

use crate::frame::Failure;

/// How calls to one service are made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Binding {
    /// The in-process adapter over the implementation registered in the same host.
    Local,
    /// The generated client over HTTP/2 to this address (`host:port`; the loopback in monolith mode).
    Remote(String),
}

/// A host's binding table, keyed by service name: the IDL package and service, for example `pim.ItemCatalog`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bindings {
    entries: BTreeMap<String, Binding>,
}

impl Bindings {
    pub fn new() -> Bindings {
        Bindings::default()
    }

    /// Binds `service` to its implementation in this host. A later binding of the same service replaces it.
    pub fn local(mut self, service: &str) -> Bindings {
        self.entries.insert(service.to_owned(), Binding::Local);
        self
    }

    /// Binds `service` to `address` over HTTP/2.
    pub fn remote(mut self, service: &str, address: &str) -> Bindings {
        self.entries
            .insert(service.to_owned(), Binding::Remote(address.to_owned()));
        self
    }

    /// The binding of `service`, or the startup error of a missing one.
    pub fn get(&self, service: &str) -> Result<&Binding, BindingError> {
        self.entries.get(service).ok_or_else(|| BindingError {
            service: service.to_owned(),
            problem: BindingProblem::Missing,
        })
    }

    /// Checks at startup that every service in `services` has a binding; the first missing one is the error.
    pub fn require(&self, services: &[&str]) -> Result<(), BindingError> {
        services.iter().try_for_each(|s| self.get(s).map(|_| ()))
    }

    /// Every binding, by service name.
    pub fn entries(&self) -> impl Iterator<Item = (&str, &Binding)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v))
    }
}

/// A service the host calls can't be bound at startup (decision 26).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingError {
    pub service: String,
    pub problem: BindingProblem,
}

/// Why a service can't be bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindingProblem {
    /// The table has no binding for it.
    Missing,
    /// Its remote address could not be connected.
    Connect { address: String, failure: Failure },
}

impl BindingError {
    /// The startup error of a remote binding whose address could not be connected.
    pub fn connect(service: &str, address: &str, failure: Failure) -> BindingError {
        BindingError {
            service: service.to_owned(),
            problem: BindingProblem::Connect {
                address: address.to_owned(),
                failure,
            },
        }
    }
}

impl fmt::Display for BindingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.problem {
            BindingProblem::Missing => write!(
                f,
                "no binding for service `{}`: add it to the host's binding table as local or remote",
                self.service
            ),
            BindingProblem::Connect { address, failure } => write!(
                f,
                "service `{}` is bound to {address}, which could not be connected: {failure}",
                self.service
            ),
        }
    }
}

impl std::error::Error for BindingError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_binding_is_an_error_that_names_the_service() {
        let b = Bindings::new()
            .local("pim.ItemCatalog")
            .remote("orders.Orders", "127.0.0.1:7001");
        assert_eq!(b.get("pim.ItemCatalog"), Ok(&Binding::Local));
        assert_eq!(
            b.get("orders.Orders"),
            Ok(&Binding::Remote("127.0.0.1:7001".into()))
        );
        let e = b
            .require(&["pim.ItemCatalog", "billing.Billing"])
            .unwrap_err();
        assert_eq!(e.service, "billing.Billing");
        assert!(e.to_string().contains("`billing.Billing`"));
        assert!(b.require(&["pim.ItemCatalog", "orders.Orders"]).is_ok());
        // A later binding replaces an earlier one.
        let b = b.remote("pim.ItemCatalog", "127.0.0.1:7002");
        assert_eq!(
            b.get("pim.ItemCatalog"),
            Ok(&Binding::Remote("127.0.0.1:7002".into()))
        );
    }
}
