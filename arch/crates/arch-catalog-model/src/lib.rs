//! `arch-catalog-model`: the service catalog model. A [`ServiceDescriptor`] declares what one project is: a bounded
//! context's service, a shared library, a context's contract package, the Kernel, or a host that wires services
//! together. Its source format, `service.cxd`,
//! is specified on the wiki page ARCH-Service-Descriptor-Format and parsed by `arch-descriptor`.
//!
//! References to other descriptors (libraries, consumed services, contracts) keep their source position, so the
//! fitness functions can point at the line that declares them.
#![forbid(unsafe_code)]

use std::fmt;

pub use decl_lex::Pos;

/// The descriptor format versions this model can hold.
/// There is no format 2: a frozen format 1 golden file pins `format: 2` as unsupported (JAM-727 decision 38).
pub const FORMAT_VERSIONS: [u32; 2] = [1, 3];

/// One project's descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceDescriptor {
    /// The `format` entry.
    pub format: u32,
    /// Unique across the repository.
    pub name: Ref,
    pub owner: String,
    /// The `library` descriptors this project uses.
    pub libraries: Vec<Ref>,
    pub role: Role,
    /// How the process runner starts it (format 3's `run:` section; services and hosts only).
    pub run: Option<Run>,
}

/// A format 3 `run:` section: what `arch-artifact build` puts in an artifact's manifest (wiki
/// ARCH-Service-Descriptor-Format, "Schema, format 3").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub runtime: Runtime,
    pub entry: String,
    pub args: Vec<String>,
    /// Name and value, in the file's order; names distinct.
    pub env: Vec<(String, String)>,
    pub cpu_weight: u16,
    /// `None`: no CPU quota.
    pub cpu_quota: Option<Millis>,
    pub cpu_period: Millis,
    pub memory_bytes: u64,
    pub io_weight: u16,
    pub pids: u32,
    /// In the file's order; distinct.
    pub ports: Vec<(PortProtocol, u16)>,
    pub identity: String,
    /// Name and reason, in the file's order; names distinct.
    pub syscalls: Vec<(String, String)>,
}

/// Which runtime a unit is, and so which seccomp allow-list the runner applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Runtime {
    DotnetSelfContained,
    StaticNative,
}

impl Runtime {
    pub const ALL: [Runtime; 2] = [Runtime::DotnetSelfContained, Runtime::StaticNative];

    pub fn as_str(self) -> &'static str {
        match self {
            Runtime::DotnetSelfContained => "dotnet-self-contained",
            Runtime::StaticNative => "static-native",
        }
    }
}

/// The protocol of a declared port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PortProtocol {
    Tcp,
    Udp,
}

impl PortProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            PortProtocol::Tcp => "tcp",
            PortProtocol::Udp => "udp",
        }
    }
}

impl ServiceDescriptor {
    pub fn kind(&self) -> Kind {
        match self.role {
            Role::Service(_) => Kind::Service,
            Role::Library => Kind::Library,
            Role::Host { .. } => Kind::Host,
            Role::Contracts { .. } => Kind::Contracts,
            Role::Wire { .. } => Kind::Wire,
            Role::Kernel => Kind::Kernel,
            Role::KernelWire => Kind::KernelWire,
        }
    }

    pub fn service(&self) -> Option<&Service> {
        match &self.role {
            Role::Service(s) => Some(s),
            _ => None,
        }
    }

    /// Sets every source position to the default, so two descriptors compare by their facts alone (for example a
    /// parsed file and the same descriptor written and parsed again).
    pub fn clear_positions(&mut self) {
        let zero = Pos::default();
        self.name.pos = zero;
        for l in &mut self.libraries {
            l.pos = zero;
        }
        match &mut self.role {
            Role::Library | Role::Kernel | Role::KernelWire => {}
            Role::Contracts { context } | Role::Wire { context } => context.pos = zero,
            Role::Host { services } => services.iter_mut().for_each(|s| s.pos = zero),
            Role::Service(s) => {
                for c in &mut s.consumes {
                    c.from.pos = zero;
                    match &mut c.mode {
                        Mode::Sync(call) => call.api_pos = zero,
                        Mode::Async { events } => events.iter_mut().for_each(|(_, p)| *p = zero),
                    }
                }
            }
        }
    }
}

/// What a descriptor describes, from its `kind` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Service,
    Library,
    Host,
    Contracts,
    Wire,
    Kernel,
    KernelWire,
}

impl Kind {
    pub const ALL: [Kind; 7] = [
        Kind::Service,
        Kind::Library,
        Kind::Host,
        Kind::Contracts,
        Kind::Wire,
        Kind::Kernel,
        Kind::KernelWire,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Service => "service",
            Kind::Library => "library",
            Kind::Host => "host",
            Kind::Contracts => "contracts",
            Kind::Wire => "wire",
            Kind::Kernel => "kernel",
            Kind::KernelWire => "kernel-wire",
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The kind-specific part of a descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Role {
    /// A bounded context's service: a node on the context map.
    Service(Service),
    /// A shared technical project that is not a bounded context (Infrastructure, Eventing, Wire). Until ARCH 4 builds
    /// the Chassis, every library is a Chassis library.
    Library,
    /// A context's contract package, generated from `contracts/<package>.cxi`. `context` names the service whose
    /// package it is.
    Contracts { context: Ref },
    /// A context's wire package (`Crossdock.<Ctx>.Contracts.Wire`, ARCH 7): the codecs, client and server of its
    /// contract package, generated with it. `context` names the service whose package it is.
    Wire { context: Ref },
    /// The Kernel, `Crossdock.Kernel`: the few types every context shares. It is named `kernel` and uses nothing.
    Kernel,
    /// The Kernel's wire package, `Crossdock.Kernel.Wire` (ARCH 7, JAM-674 decision 55): the codecs of the Kernel's
    /// types. It is named `kernel-wire`, belongs to no context, and uses only the Kernel and libraries.
    KernelWire,
    /// A deployable that wires services together (`Crossdock.App`). `services` is checked against its references.
    Host { services: Vec<Ref> },
}

/// A name that refers to something, with where it was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ref {
    pub name: String,
    pub pos: Pos,
}

impl Ref {
    pub fn new(name: impl Into<String>, pos: Pos) -> Ref {
        Ref {
            name: name.into(),
            pos,
        }
    }
}

/// A service's facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    /// The bounded context, in words.
    pub context: String,
    pub tier: Tier,
    pub stores: Vec<Store>,
    pub publishes: Vec<Published>,
    pub consumes: Vec<Consumed>,
    pub slo: Option<Slo>,
}

/// How critical a service is. The definitions are on the wiki Services page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Tier {
    One = 1,
    Two = 2,
    Three = 3,
}

impl Tier {
    pub fn from_number(n: u32) -> Option<Tier> {
        match n {
            1 => Some(Tier::One),
            2 => Some(Tier::Two),
            3 => Some(Tier::Three),
            _ => None,
        }
    }

    pub fn number(self) -> u32 {
        self as u32
    }
}

impl fmt::Display for Tier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "tier {}", self.number())
    }
}

/// Data a service owns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Store {
    pub kind: StoreKind,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum StoreKind {
    Relational,
    Log,
    Files,
}

impl StoreKind {
    pub const ALL: [StoreKind; 3] = [StoreKind::Relational, StoreKind::Log, StoreKind::Files];

    pub fn as_str(self) -> &'static str {
        match self {
            StoreKind::Relational => "relational",
            StoreKind::Log => "log",
            StoreKind::Files => "files",
        }
    }
}

/// A contract name with its major version, such as `ItemCreated v1`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Versioned {
    pub name: String,
    /// 1 to 65535.
    pub version: u16,
}

impl fmt::Display for Versioned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} v{}", self.name, self.version)
    }
}

/// A contract a service publishes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Published {
    Event(Versioned),
    Api {
        contract: Versioned,
        protocol: Protocol,
    },
}

impl Published {
    pub fn contract(&self) -> &Versioned {
        match self {
            Published::Event(v) => v,
            Published::Api { contract, .. } => contract,
        }
    }

    pub fn is_event(&self) -> bool {
        matches!(self, Published::Event(_))
    }
}

/// An API's protocol. Format 1 knows only HTTP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Http,
}

impl Protocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Protocol::Http => "http",
        }
    }
}

/// A contract a service consumes from another service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Consumed {
    /// The service it consumes from.
    pub from: Ref,
    /// The context-map relationship.
    pub pattern: Pattern,
    pub mode: Mode,
}

/// The context-map relationship of a consumed contract (Evans, *Domain-Driven Design*, chapter 14).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Pattern {
    /// Anticorruption layer: the consumer translates the upstream model into its own.
    Acl,
    /// Open host service: the upstream offers a protocol for all consumers.
    Ohs,
    /// The consumer takes the upstream model as it is.
    Conformist,
    /// The two contexts plan and change together.
    Partnership,
    /// A documented shared language, such as a context's contract package (`Crossdock.Pim.Contracts`).
    PublishedLanguage,
}

impl Pattern {
    pub const ALL: [Pattern; 5] = [
        Pattern::Acl,
        Pattern::Ohs,
        Pattern::Conformist,
        Pattern::Partnership,
        Pattern::PublishedLanguage,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Pattern::Acl => "acl",
            Pattern::Ohs => "ohs",
            Pattern::Conformist => "conformist",
            Pattern::Partnership => "partnership",
            Pattern::PublishedLanguage => "published-language",
        }
    }

    /// The label on the context map.
    pub fn label(self) -> &'static str {
        match self {
            Pattern::Acl => "ACL",
            Pattern::Ohs => "OHS",
            Pattern::Conformist => "Conformist",
            Pattern::Partnership => "Partnership",
            Pattern::PublishedLanguage => "Published language",
        }
    }
}

/// How a contract is consumed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// A synchronous call (rule 10: it needs a reason, a deadline, a policy and a fallback or a reason for none).
    Sync(SyncCall),
    /// Events delivered through the outbox and the broker.
    Async { events: Vec<(Versioned, Pos)> },
}

impl Mode {
    pub fn is_sync(&self) -> bool {
        matches!(self, Mode::Sync(_))
    }
}

/// The rule 10 facts of a synchronous call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncCall {
    pub api: Versioned,
    pub api_pos: Pos,
    /// Why the call is synchronous.
    pub reason: String,
    pub deadline: Millis,
    /// A policy name; `arch-fitness` checks it is in the policy catalog `contracts/policies.cxr` (ARCH 13).
    pub policy: String,
    pub fallback: Fallback,
}

/// What happens when a synchronous call fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fallback {
    /// The fallback, in words.
    Fallback(String),
    /// Why there is none.
    NoFallback(String),
}

/// A duration in whole milliseconds, from 1 ms to one hour. Durations are plain integers: no clock is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Millis(pub u32);

impl Millis {
    pub const MAX: Millis = Millis(3_600_000);
}

impl fmt::Display for Millis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_multiple_of(1000) {
            write!(f, "{}s", self.0 / 1000)
        } else {
            write!(f, "{}ms", self.0)
        }
    }
}

/// A percentage in ten-thousandths of a percent: `99.9%` is 999,000 and `100%` is 1,000,000. No floating point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Percent(pub u32);

impl Percent {
    pub const SCALE: u32 = 10_000;
    pub const HUNDRED: Percent = Percent(100 * Percent::SCALE);
}

impl fmt::Display for Percent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let whole = self.0 / Percent::SCALE;
        let frac = self.0 % Percent::SCALE;
        if frac == 0 {
            write!(f, "{whole}%")
        } else {
            let digits = format!("{frac:04}");
            write!(f, "{whole}.{}%", digits.trim_end_matches('0'))
        }
    }
}

/// A latency percentile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Percentile {
    P50,
    P90,
    P95,
    P99,
    P999,
}

impl Percentile {
    pub const ALL: [Percentile; 5] = [
        Percentile::P50,
        Percentile::P90,
        Percentile::P95,
        Percentile::P99,
        Percentile::P999,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Percentile::P50 => "p50",
            Percentile::P90 => "p90",
            Percentile::P95 => "p95",
            Percentile::P99 => "p99",
            Percentile::P999 => "p99.9",
        }
    }
}

/// Service-level objectives. At least one is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slo {
    pub availability: Option<Percent>,
    pub latency: Option<(Percentile, Millis)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_print_as_written() {
        assert_eq!(Percent(999_000).to_string(), "99.9%");
        assert_eq!(Percent(999_900).to_string(), "99.99%");
        assert_eq!(Percent::HUNDRED.to_string(), "100%");
        assert_eq!(Percent(5).to_string(), "0.0005%");
        assert_eq!(Millis(200).to_string(), "200ms");
        assert_eq!(Millis(2000).to_string(), "2s");
        assert_eq!(Tier::from_number(2).unwrap().to_string(), "tier 2");
        assert_eq!(Tier::from_number(4), None);
        let v = Versioned {
            name: "ItemCreated".into(),
            version: 1,
        };
        assert_eq!(v.to_string(), "ItemCreated v1");
        assert_eq!(Pattern::PublishedLanguage.as_str(), "published-language");
        assert_eq!(Percentile::P999.as_str(), "p99.9");
    }
}
