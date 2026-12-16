//! Conversions between the core's records and the contract's (`contracts/registry.cxi`, wiki ARCH-Registry-Format,
//! "The contract"). The node service, the Rust client and the CLI use them.

use contract_kernel::Error;
use contract_registry as c;

use crate::model::{ErrorCode, Instance, Override, Status, Uuid};
use crate::node::{Delta, NodeStatus, Snapshot};

pub fn uuid_to_wire(u: Uuid) -> crossdb_types::uuid::Uuid {
    crossdb_types::uuid::Uuid(u.0)
}

pub fn uuid_from_wire(u: crossdb_types::uuid::Uuid) -> Uuid {
    Uuid(u.0)
}

pub fn status_to_wire(s: Status) -> c::InstanceStatus {
    match s {
        Status::Starting => c::InstanceStatus::Starting,
        Status::Up => c::InstanceStatus::Up,
        Status::Down => c::InstanceStatus::Down,
        Status::OutOfService => c::InstanceStatus::OutOfService,
    }
}

pub fn status_from_wire(s: c::InstanceStatus) -> Status {
    match s {
        c::InstanceStatus::Starting => Status::Starting,
        c::InstanceStatus::Up => Status::Up,
        c::InstanceStatus::Down => Status::Down,
        c::InstanceStatus::OutOfService => Status::OutOfService,
    }
}

pub fn override_to_wire(o: Override) -> c::Override {
    c::Override {
        out_of_service: o.out_of_service,
        revision: o.revision,
        node: o.node,
    }
}

pub fn override_from_wire(o: c::Override) -> Override {
    Override {
        out_of_service: o.out_of_service,
        revision: o.revision,
        node: o.node,
    }
}

pub fn instance_to_wire(i: &Instance) -> c::Instance {
    c::Instance {
        id: i.id.clone(),
        service_name: i.service.clone(),
        address: i.address.clone(),
        zone: i.zone.clone(),
        cell: i.cell.clone(),
        build: i.build.clone(),
        incarnation: uuid_to_wire(i.incarnation),
        revision: i.revision,
        status: status_to_wire(i.status),
        admin_override: i.override_.map(override_to_wire),
    }
}

pub fn instance_from_wire(i: c::Instance) -> Instance {
    Instance {
        id: i.id,
        service: i.service_name,
        address: i.address,
        zone: i.zone,
        cell: i.cell,
        build: i.build,
        incarnation: uuid_from_wire(i.incarnation),
        revision: i.revision,
        status: status_from_wire(i.status),
        override_: i.admin_override.map(override_from_wire),
    }
}

pub fn snapshot_to_wire(s: &Snapshot) -> c::Snapshot {
    c::Snapshot {
        instances: s.instances.iter().map(instance_to_wire).collect(),
        digest: s.digest,
    }
}

pub fn snapshot_from_wire(s: c::Snapshot) -> Snapshot {
    Snapshot {
        instances: s.instances.into_iter().map(instance_from_wire).collect(),
        digest: s.digest,
    }
}

pub fn delta_to_wire(d: &Delta) -> c::Delta {
    c::Delta {
        changed: d.changed.iter().map(instance_to_wire).collect(),
        removed: d.removed.clone(),
        digest: d.digest,
    }
}

pub fn delta_from_wire(d: c::Delta) -> Delta {
    Delta {
        changed: d.changed.into_iter().map(instance_from_wire).collect(),
        removed: d.removed,
        digest: d.digest,
    }
}

/// The contract's counts are `uint32`; a node never holds more instances than that, and larger values saturate.
pub fn node_status_to_wire(s: &NodeStatus) -> c::NodeStatus {
    let n = |v: u64| u32::try_from(v).unwrap_or(u32::MAX);
    c::NodeStatus {
        node: s.node,
        self_preservation: s.self_preservation,
        expected: n(s.expected),
        threshold: n(s.threshold),
        last_window_renewals: n(s.last_window_renewals),
        syncing: s.syncing,
    }
}

pub fn node_status_from_wire(s: c::NodeStatus) -> NodeStatus {
    NodeStatus {
        node: s.node,
        self_preservation: s.self_preservation,
        expected: s.expected.into(),
        threshold: s.threshold.into(),
        last_window_renewals: s.last_window_renewals.into(),
        syncing: s.syncing,
    }
}

pub fn error_code_to_wire(e: ErrorCode) -> c::RegistryErrorCode {
    match e {
        ErrorCode::NotFound => c::RegistryErrorCode::NotFound,
        ErrorCode::Superseded => c::RegistryErrorCode::Superseded,
        ErrorCode::Syncing => c::RegistryErrorCode::Syncing,
        ErrorCode::InvalidInstance => c::RegistryErrorCode::InvalidInstance,
    }
}

pub fn error_code_from_wire(e: c::RegistryErrorCode) -> ErrorCode {
    match e {
        c::RegistryErrorCode::NotFound => ErrorCode::NotFound,
        c::RegistryErrorCode::Superseded => ErrorCode::Superseded,
        c::RegistryErrorCode::Syncing => ErrorCode::Syncing,
        c::RegistryErrorCode::InvalidInstance => ErrorCode::InvalidInstance,
    }
}

/// The contract error for a code, with the message the wiki gives it.
pub fn error_to_wire(e: ErrorCode) -> Error<c::RegistryErrorCode> {
    let message = match e {
        ErrorCode::NotFound => {
            "the node holds no record of the instance, or an older one: register again"
        }
        ErrorCode::Superseded => "the node holds a newer version of the instance",
        ErrorCode::Syncing => {
            "the node started with an empty registry and is waiting for sync-empty-wait"
        }
        ErrorCode::InvalidInstance => "the record breaks a rule of ARCH-Registry-Format",
    };
    Error {
        code: error_code_to_wire(e),
        message: message.to_string(),
    }
}
