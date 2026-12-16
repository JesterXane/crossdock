//! The service registry (ARCH 11, JAM-678): one registry node on the ARCH service chassis (wiki ARCH-Registry-Format,
//! "A node", and ARCH-Chassis-HTTP-Format).
//!
//! - The node's rules are `arch-registry`'s sans-IO [`Node`]. This crate drives it: the rpc/1 service `Registry`
//!   (`contracts/registry.cxi`), forwarding to peer nodes, the startup sync, the timer for [`Node::due`], the admin
//!   view `GET /registry/v1/view` and the node's telemetry.
//! - The node holds its registry in memory (decision 5). Each change is also written to a [`Store`]; the only store
//!   today is [`MemoryStore`]. JAM-1143 (ARCH 11b) adds a CrossDB store, on the tables of `registry.cxs`
//!   (decision 41).
//! - One process is one node, on one core: state is in `Rc` and `RefCell`, never shared between threads.
#![forbid(unsafe_code)]

use std::cell::{OnceCell, RefCell};
use std::collections::BTreeMap;
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use arch_chassis::telemetry::{Counter, Gauge};
use arch_chassis::{Ctx, Descriptor, Json, ServiceModule, Setup, StoreDecl, descriptor};
use arch_json::Value;
use arch_registry::convert;
use arch_registry::{Call, ErrorCode, Event, Instance, Node, Override, Status};
use arch_resilience::{Metrics as PipelineMetrics, ResilientChannel};
use arch_rpc::RpcChannel;
use arch_topology::Timings;
use arch_wire::{CallContext, CallError, Failure};
use contract_kernel::Error;
use contract_registry as contract;
use contract_registry_wire::{RegistryClient, RegistryServer, RegistryService};
use crossdb_rt::Runtime;

/// The deadline of a call to a peer node (decision 38).
pub const PEER_DEADLINE: Duration = Duration::from_secs(1);

/// Where a node stands in its topology: read from the plan the host is started with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// Its position in the `registry:` block, from 0.
    pub index: u32,
    /// Every node's address, in the block's order, its own included.
    pub nodes: Vec<String>,
    pub timings: Timings,
}

impl Config {
    /// The node `unit` (an instance id such as `registry@127.0.0.1:8761`, or `registry` for a one-node block) of the
    /// manifest at `manifest`.
    pub fn from_manifest(manifest: &Path, unit: &str) -> Result<Config, String> {
        let t = arch_topology::read(manifest).map_err(|e| format!("{}:{e}", manifest.display()))?;
        let Some(registry) = &t.registry else {
            return Err(format!(
                "{} has no registry block (format {})",
                manifest.display(),
                t.format
            ));
        };
        let (service, inst) = arch_topology::find(&t, unit).map_err(|e| e.to_string())?;
        if service != arch_topology::REGISTRY_SERVICE {
            return Err(format!(
                "{unit} is a unit of {service}, not a registry node"
            ));
        }
        let index = registry
            .nodes
            .iter()
            .position(|n| n.id == inst.id)
            .ok_or_else(|| format!("{unit} is not in the registry block"))?;
        Ok(Config {
            index: index as u32,
            nodes: registry.nodes.iter().map(|n| n.listen.clone()).collect(),
            timings: registry.timings,
        })
    }

    /// Its own address.
    pub fn address(&self) -> &str {
        &self.nodes[self.index as usize]
    }
}

/// Where a node writes its changes (decisions 5 and 41). Leases are the node's own and are not stored.
pub trait Store {
    /// Stores a record and its override, replacing the one held for its id.
    fn put(&self, instance: &Instance);
    /// Removes the record of an id; its override stays.
    fn remove(&self, id: &str);
    /// Stores an override, set or cleared, for an id with or without a record.
    fn put_override(&self, id: &str, o: Override);
}

/// The in-memory store: the registry's rows, as `registry.cxs` declares them.
#[derive(Default)]
pub struct MemoryStore {
    instances: RefCell<BTreeMap<String, Instance>>,
    overrides: RefCell<BTreeMap<String, Override>>,
}

impl MemoryStore {
    /// Every stored record, in id order.
    pub fn instances(&self) -> Vec<Instance> {
        self.instances.borrow().values().cloned().collect()
    }

    /// Every stored override, in id order.
    pub fn overrides(&self) -> Vec<(String, Override)> {
        self.overrides
            .borrow()
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect()
    }
}

impl Store for MemoryStore {
    fn put(&self, instance: &Instance) {
        let mut rec = instance.clone();
        if let Some(o) = rec.override_.take() {
            self.put_override(&rec.id, o);
        }
        self.instances.borrow_mut().insert(rec.id.clone(), rec);
    }

    fn remove(&self, id: &str) {
        self.instances.borrow_mut().remove(id);
    }

    fn put_override(&self, id: &str, o: Override) {
        self.overrides.borrow_mut().insert(id.to_string(), o);
    }
}

type PeerClient<R> = RegistryClient<ResilientChannel<R, RpcChannel<R>>>;

/// Another node, connected on first use and again after a connection fails.
struct Peer<R: Runtime> {
    address: String,
    client: RefCell<Option<Rc<PeerClient<R>>>>,
}

/// The node's telemetry (wiki "Telemetry"), each tagged `node`.
#[derive(Default)]
struct Metrics {
    registrations: Counter,
    renewals: Counter,
    cancels: Counter,
    evictions: Counter,
    sent: Counter,
    failed: Counter,
    self_preservation: Gauge,
    /// By [`STATUSES`]' order.
    instances: [Gauge; 4],
}

const STATUSES: [Status; 4] = [
    Status::Starting,
    Status::Up,
    Status::Down,
    Status::OutOfService,
];

struct Shared<R: Runtime> {
    rt: R,
    config: Config,
    node: RefCell<Node>,
    store: Rc<dyn Store>,
    peers: Vec<Peer<R>>,
    metrics: OnceCell<Metrics>,
}

/// One registry node: the chassis module and the rpc/1 server.
pub struct Service<R: Runtime> {
    shared: Rc<Shared<R>>,
}

impl<R: Runtime> Service<R> {
    /// A node for `config` on `rt`, writing to `store`. Its eviction shuffle is seeded from the runtime's random
    /// source. Until its startup sync ends, it answers fetches with `syncing` ([`Service::start_tasks`]).
    pub fn new(rt: R, config: Config, store: Rc<dyn Store>) -> Service<R> {
        let now = millis(&rt);
        let mut node = Node::new(config.timings, config.index, now, rt.random_u64());
        node.start_empty(now);
        let peers = config
            .nodes
            .iter()
            .enumerate()
            .filter(|(i, _)| *i as u32 != config.index)
            .map(|(_, a)| Peer {
                address: a.clone(),
                client: RefCell::new(None),
            })
            .collect();
        Service {
            shared: Rc::new(Shared {
                rt,
                config,
                node: RefCell::new(node),
                store,
                peers,
                metrics: OnceCell::new(),
            }),
        }
    }

    /// The node's state, for tests: its status and every record.
    pub fn snapshot(&self) -> (arch_registry::NodeStatus, Vec<Instance>) {
        let s = &self.shared;
        let now = millis(&s.rt);
        let mut node = s.node.borrow_mut();
        (node.status(now), node.instances())
    }
}

fn millis<R: Runtime>(rt: &R) -> u64 {
    rt.now().as_millis() as u64
}

impl<R: Runtime> Shared<R> {
    fn metrics(&self) -> &Metrics {
        self.metrics.get_or_init(Metrics::default)
    }

    /// Applies a write, stores what changed, counts it, and forwards it.
    fn write(self: &Rc<Self>, call: Call, replicated: bool) -> Result<bool, ErrorCode> {
        let now = millis(&self.rt);
        let id = match &call {
            Call::Register(i) => i.id.clone(),
            Call::Renew { id, .. } | Call::Cancel { id, .. } | Call::SetOverride { id, .. } => {
                id.clone()
            }
        };
        let (register, renew, cancel) = (
            matches!(call, Call::Register(_)),
            matches!(call, Call::Renew { .. }),
            matches!(call, Call::Cancel { .. }),
        );
        let reply = self.node.borrow_mut().handle(now, call, replicated)?;
        let m = self.metrics();
        if register {
            m.registrations.inc();
        } else if renew {
            m.renewals.inc();
        } else if cancel && reply.changed {
            m.cancels.inc();
        }
        if reply.changed {
            self.persist(&id);
        }
        if let Some(forward) = reply.forward {
            self.forward(forward);
        }
        Ok(reply.changed)
    }

    /// Writes the id's current record and override to the store.
    fn persist(&self, id: &str) {
        let node = self.node.borrow();
        match node.record(id) {
            Some(i) => self.store.put(&i),
            None => {
                self.store.remove(id);
                if let Some(o) = node.override_of(id) {
                    self.store.put_override(id, o);
                }
            }
        }
        drop(node);
        self.refresh_gauges();
    }

    fn refresh_gauges(&self) {
        let records = self.node.borrow().instances();
        let m = self.metrics();
        for (k, s) in STATUSES.iter().enumerate() {
            m.instances[k].set(records.iter().filter(|i| i.effective() == *s).count() as i64);
        }
    }

    /// Sends a call to every peer, best effort (wiki "Replication").
    fn forward(self: &Rc<Self>, call: Call) {
        for p in 0..self.peers.len() {
            let me = Rc::clone(self);
            let call = call.clone();
            self.rt.spawn(async move { me.forward_to(p, call).await });
        }
    }

    async fn forward_to(self: Rc<Self>, p: usize, call: Call) {
        let r = self.send(p, &call).await;
        let m = self.metrics();
        match r {
            Ok(()) => m.sent.inc(),
            Err(CallError::Contract(e)) => {
                m.sent.inc();
                // A peer that missed the registration gets the full record (wiki "Replication").
                if let (Call::Renew { id, .. }, contract::RegistryErrorCode::NotFound) =
                    (&call, e.code)
                {
                    let record = self.node.borrow().record(id);
                    if let Some(i) = record {
                        match self.send(p, &Call::Register(i)).await {
                            Ok(()) | Err(CallError::Contract(_)) => m.sent.inc(),
                            Err(CallError::Status(_)) => m.failed.inc(),
                        }
                    }
                }
            }
            Err(CallError::Status(_)) => m.failed.inc(),
        }
    }

    fn context(&self) -> CallContext {
        CallContext::new().with_deadline(self.rt.now() + PEER_DEADLINE)
    }

    async fn client(&self, p: usize) -> Result<Rc<PeerClient<R>>, Failure> {
        let peer = &self.peers[p];
        if let Some(c) = peer.client.borrow().as_ref() {
            return Ok(Rc::clone(c));
        }
        let addr =
            resolve(&peer.address).map_err(|e| Failure::new(arch_wire::Status::UNAVAILABLE, e))?;
        let channel =
            RpcChannel::connect(&self.rt, addr, &peer.address, arch_rpc::Options::default())
                .await
                .map_err(|e| {
                    Failure::new(
                        arch_wire::Status::UNAVAILABLE,
                        format!("cannot connect to the registry node {}: {e}", peer.address),
                    )
                })?;
        let channel = ResilientChannel::new(
            &self.rt,
            channel,
            "registry",
            &arch_resilience::policies::REGISTRY,
            PipelineMetrics::default(),
        );
        let c = Rc::new(RegistryClient::new(channel));
        *peer.client.borrow_mut() = Some(Rc::clone(&c));
        Ok(c)
    }

    /// Sends one forwarded write. A failure drops the connection, so the next call opens a new one.
    async fn send(
        &self,
        p: usize,
        call: &Call,
    ) -> Result<(), CallError<Error<contract::RegistryErrorCode>>> {
        let c = self.client(p).await?;
        let ctx = self.context();
        let r = match call.clone() {
            Call::Register(i) => c.register(&ctx, convert::instance_to_wire(&i), true).await,
            Call::Renew {
                id,
                incarnation,
                revision,
            } => {
                c.renew(&ctx, id, convert::uuid_to_wire(incarnation), revision, true)
                    .await
            }
            Call::Cancel { id, incarnation } => {
                c.cancel(&ctx, id, convert::uuid_to_wire(incarnation), true)
                    .await
            }
            Call::SetOverride {
                id,
                out_of_service,
                stamp,
            } => {
                c.set_override(
                    &ctx,
                    id,
                    out_of_service,
                    stamp.map(convert::override_to_wire),
                    true,
                )
                .await
            }
        };
        if matches!(r, Err(CallError::Status(_))) {
            self.peers[p].client.borrow_mut().take();
        }
        r.map(|_| ())
    }

    /// The startup sync (wiki "Startup"): the first peer, in the block's order, whose `fetch_full` answers.
    async fn startup(self: Rc<Self>) {
        for p in 0..self.peers.len() {
            let Ok(c) = self.client(p).await else {
                continue;
            };
            let ctx = self.context();
            // arch-chatty: allow one call per peer node in turn, until one answers (wiki "Startup")
            if let Ok(s) = c.fetch_full(&ctx).await {
                let snapshot = convert::snapshot_from_wire(s);
                let now = millis(&self.rt);
                self.node.borrow_mut().sync(now, &snapshot);
                for i in self.node.borrow().instances() {
                    self.store.put(&i);
                }
                self.refresh_gauges();
                eprintln!(
                    "registry node {}: synced {} instance(s) from {}",
                    self.config.index,
                    snapshot.instances.len(),
                    self.peers[p].address
                );
                return;
            }
            self.peers[p].client.borrow_mut().take();
        }
        eprintln!(
            "registry node {}: no peer answered; fetches answer syncing for {} ms",
            self.config.index, self.config.timings.sync_empty_wait
        );
    }

    /// Runs the node's due work on time, for as long as the process runs.
    async fn timer(self: Rc<Self>) {
        loop {
            let now = millis(&self.rt);
            let next = self.node.borrow().next_due();
            if next > now {
                self.rt.sleep(Duration::from_millis(next - now)).await;
                continue;
            }
            let events = self.node.borrow_mut().due(now);
            let m = self.metrics();
            for e in events {
                match e {
                    Event::Evicted(id) => {
                        m.evictions.inc();
                        self.persist(&id);
                        eprintln!("registry node {}: evicted {id}", self.config.index);
                    }
                    Event::SelfPreservation(on) => {
                        m.self_preservation.set(i64::from(on));
                        eprintln!(
                            "registry node {}: self-preservation {}",
                            self.config.index,
                            if on { "on" } else { "off" }
                        );
                    }
                }
            }
        }
    }
}

/// The first socket address of a topology address (`host:port`).
pub fn resolve(address: &str) -> Result<SocketAddr, String> {
    address
        .to_socket_addrs()
        .map_err(|e| format!("cannot resolve {address}: {e}"))?
        .next()
        .ok_or_else(|| format!("{address} resolves to no address"))
}

type Answer<T> = Result<T, CallError<Error<contract::RegistryErrorCode>>>;

fn refused(e: ErrorCode) -> CallError<Error<contract::RegistryErrorCode>> {
    CallError::Contract(convert::error_to_wire(e))
}

/// The rpc/1 server: the node's side of `contracts/registry.cxi`.
pub struct Server<R: Runtime>(Rc<Shared<R>>);

impl<R: Runtime> RegistryServer for Server<R> {
    async fn register(
        &self,
        _: &CallContext,
        instance: contract::Instance,
        replicated: bool,
    ) -> Answer<bool> {
        self.0
            .write(
                Call::Register(convert::instance_from_wire(instance)),
                replicated,
            )
            .map_err(refused)
    }

    async fn renew(
        &self,
        _: &CallContext,
        id: String,
        incarnation: crossdb_types::uuid::Uuid,
        revision: u64,
        replicated: bool,
    ) -> Answer<bool> {
        let call = Call::Renew {
            id,
            incarnation: convert::uuid_from_wire(incarnation),
            revision,
        };
        self.0.write(call, replicated).map_err(refused)
    }

    async fn cancel(
        &self,
        _: &CallContext,
        id: String,
        incarnation: crossdb_types::uuid::Uuid,
        replicated: bool,
    ) -> Answer<bool> {
        let call = Call::Cancel {
            id,
            incarnation: convert::uuid_from_wire(incarnation),
        };
        self.0.write(call, replicated).map_err(refused)
    }

    async fn set_override(
        &self,
        _: &CallContext,
        id: String,
        out_of_service: bool,
        stamp: Option<contract::Override>,
        replicated: bool,
    ) -> Answer<bool> {
        let call = Call::SetOverride {
            id,
            out_of_service,
            stamp: stamp.map(convert::override_from_wire),
        };
        self.0.write(call, replicated).map_err(refused)
    }

    async fn fetch_full(&self, _: &CallContext) -> Answer<contract::Snapshot> {
        let now = millis(&self.0.rt);
        let s = self.0.node.borrow().fetch_full(now).map_err(refused)?;
        Ok(convert::snapshot_to_wire(&s))
    }

    async fn fetch_delta(&self, _: &CallContext) -> Answer<contract::Delta> {
        let now = millis(&self.0.rt);
        let d = self.0.node.borrow_mut().fetch_delta(now).map_err(refused)?;
        Ok(convert::delta_to_wire(&d))
    }

    async fn node_status(&self, _: &CallContext) -> Result<contract::NodeStatus, Failure> {
        let now = millis(&self.0.rt);
        let s = self.0.node.borrow_mut().status(now);
        Ok(convert::node_status_to_wire(&s))
    }
}

fn num(n: u64) -> Value {
    Value::Number(n.into())
}

fn text(s: &str) -> Value {
    Value::String(s.to_string())
}

/// One instance in the admin view (wiki "The admin view").
pub fn instance_json(i: &Instance) -> Value {
    let o = match i.override_ {
        None => Value::Null,
        Some(o) => Value::Object(vec![
            ("outOfService".into(), Value::Bool(o.out_of_service)),
            ("revision".into(), num(o.revision)),
            ("node".into(), num(o.node.into())),
        ]),
    };
    Value::Object(vec![
        ("id".into(), text(&i.id)),
        ("service".into(), text(&i.service)),
        ("address".into(), text(&i.address)),
        ("zone".into(), text(&i.zone)),
        ("cell".into(), text(&i.cell)),
        ("build".into(), text(&i.build)),
        ("incarnation".into(), text(&i.incarnation.to_string())),
        ("revision".into(), num(i.revision)),
        ("status".into(), text(i.status.name())),
        ("override".into(), o),
        ("effectiveStatus".into(), text(i.effective().name())),
    ])
}

/// The admin view of a node (wiki "The admin view").
pub fn view_json(s: &arch_registry::NodeStatus, instances: &[Instance]) -> Value {
    Value::Object(vec![
        ("node".into(), num(s.node.into())),
        ("selfPreservation".into(), Value::Bool(s.self_preservation)),
        ("expected".into(), num(s.expected)),
        ("threshold".into(), num(s.threshold)),
        ("lastWindowRenewals".into(), num(s.last_window_renewals)),
        ("syncing".into(), Value::Bool(s.syncing)),
        (
            "instances".into(),
            Value::Array(instances.iter().map(instance_json).collect()),
        ),
    ])
}

impl<R: Runtime> ServiceModule for Service<R> {
    fn descriptor(&self) -> Descriptor {
        descriptor!("../service.cxd")
    }

    fn stores(&self) -> Vec<StoreDecl> {
        vec![StoreDecl::relational("registry")]
    }

    fn configure(&self, setup: &mut Setup) {
        let s = &self.shared;
        let node = s.config.index.to_string();
        let n = ("node", node.as_str());
        let mut instances: [Gauge; 4] = Default::default();
        for (k, st) in STATUSES.iter().enumerate() {
            instances[k] = setup.gauge_with("registry.instances", &[n, ("status", st.name())]);
        }
        let metrics = Metrics {
            registrations: setup.counter_with("registry.registrations", &[n]),
            renewals: setup.counter_with("registry.renewals", &[n]),
            cancels: setup.counter_with("registry.cancels", &[n]),
            evictions: setup.counter_with("registry.evictions", &[n]),
            sent: setup.counter_with("registry.replications", &[n, ("result", "sent")]),
            failed: setup.counter_with("registry.replications", &[n, ("result", "failed")]),
            self_preservation: setup.gauge_with("registry.self-preservation", &[n]),
            instances,
        };
        if s.metrics.set(metrics).is_err() {
            eprintln!("registry: configure ran twice; the first telemetry is kept");
        }
        setup.rpc(Rc::new(RegistryService(Server(Rc::clone(s)))));
        let view = Rc::clone(s);
        setup.route("GET", "/registry/v1/view", move |_: Ctx| {
            let now = millis(&view.rt);
            let mut node = view.node.borrow_mut();
            let body = view_json(&node.status(now), &node.instances());
            async move { Json(200, body) }
        });
        s.rt.spawn(Rc::clone(s).startup());
        s.rt.spawn(Rc::clone(s).timer());
    }
}
