//! Instance slots (JAM-727 decisions 13, 68, 69 and 71): each instance holds the lowest free slot until it is
//! removed, and the slot gives its host uid range and its address. Addresses skip the subnet's first and last
//! addresses (decision 79).

use std::collections::BTreeSet;

/// Host user IDs per instance (decision 13).
pub const UIDS_PER_INSTANCE: u64 = 65_536;
/// The gateway every instance routes through: the same link-local address on every host veth (decision 68).
pub const GATEWAY: [u8; 4] = [169, 254, 1, 1];
/// The interface name inside every instance (decision 69).
pub const INNER_INTERFACE: &str = "eth0";

/// The host end of an instance's veth pair: `cx` plus its slot in decimal (decision 69, amended 2026-12-11). A slot
/// is held by one instance from its start until it is removed and is kept in its state file, so the name is unique
/// on the node and the same after a runner restart. The node agent picks instance IDs freely (decision 47), so a
/// name from the ID's first digits could clash. `cx` and at most 10 digits fit IFNAMSIZ.
pub fn host_interface(slot: u32) -> String {
    format!("cx{slot}")
}

/// An IPv4 subnet, `a.b.c.d/p`, with no host bits set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Subnet {
    pub base: u32,
    pub prefix: u8,
}

impl Subnet {
    pub fn parse(s: &str) -> Result<Subnet, String> {
        let (addr, prefix) = s.split_once('/').ok_or("expected a.b.c.d/prefix")?;
        let prefix: u8 = prefix
            .parse()
            .ok()
            .filter(|p| *p <= 32)
            .ok_or("prefix must be 0 to 32")?;
        let parts: Vec<u8> = addr
            .split('.')
            .map(|p| p.parse::<u8>())
            .collect::<Result<_, _>>()
            .map_err(|_| "bad address")?;
        let [a, b, c, d] = parts[..] else {
            return Err("bad address".into());
        };
        let base = u32::from_be_bytes([a, b, c, d]);
        let mask = if prefix == 0 {
            0
        } else {
            u32::MAX << (32 - prefix)
        };
        if base & !mask != 0 {
            return Err(format!("{s} has host bits set"));
        }
        Ok(Subnet { base, prefix })
    }

    /// How many addresses the subnet has.
    pub fn size(&self) -> u64 {
        1u64 << (32 - self.prefix)
    }

    /// How many addresses instances may use: all but the first and the last (decision 79).
    pub fn usable(&self) -> u64 {
        self.size().saturating_sub(2)
    }
}

/// The node's slot settings, checked at `serve` start (decision 71).
#[derive(Clone, Copy, Debug)]
pub struct Plan {
    pub first_uid: u32,
    pub subnet: Subnet,
    pub max: u32,
}

impl Plan {
    /// Checks that `max` slots fit in the 32-bit uid space (uid 4294967295 is reserved as -1) and in the subnet.
    pub fn new(first_uid: u32, subnet: Subnet, max: u32) -> Result<Plan, String> {
        if max == 0 {
            return Err("--max-instances must be at least 1".into());
        }
        let last_uid = first_uid as u64 + max as u64 * UIDS_PER_INSTANCE - 1;
        if last_uid >= u32::MAX as u64 {
            return Err(format!(
                "{max} instances from uid {first_uid} pass the last usable uid"
            ));
        }
        if max as u64 > subnet.usable() {
            return Err(format!(
                "{max} instances need more addresses than a /{} gives ({} after skipping its first and last)",
                subnet.prefix,
                subnet.usable()
            ));
        }
        Ok(Plan {
            first_uid,
            subnet,
            max,
        })
    }

    /// The first host uid of a slot's range: uid 0 inside maps to it.
    pub fn uid_base(&self, slot: u32) -> u32 {
        self.first_uid + slot * UIDS_PER_INSTANCE as u32
    }

    /// A slot's address: the subnet's address number `slot + 1`, so the first address is never used and
    /// `Plan::new` keeps the last one free.
    pub fn address(&self, slot: u32) -> [u8; 4] {
        (self.subnet.base + slot + 1).to_be_bytes()
    }
}

/// Which slots are held.
#[derive(Debug, Default)]
pub struct Slots {
    used: BTreeSet<u32>,
}

impl Slots {
    /// Takes the lowest free slot below `max`.
    pub fn take(&mut self, max: u32) -> Option<u32> {
        let slot = (0..max).find(|s| !self.used.contains(s))?;
        self.used.insert(slot);
        Some(slot)
    }

    /// Marks a slot held by an instance found at a runner restart.
    pub fn hold(&mut self, slot: u32) -> bool {
        self.used.insert(slot)
    }

    pub fn release(&mut self, slot: u32) {
        self.used.remove(&slot);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subnets_parse_and_refuse_host_bits() {
        assert_eq!(
            Subnet::parse("10.200.0.0/24").unwrap(),
            Subnet {
                base: 0x0ac8_0000,
                prefix: 24
            }
        );
        assert!(Subnet::parse("10.200.0.1/24").is_err());
        assert!(Subnet::parse("10.200.0/24").is_err());
        assert!(Subnet::parse("10.200.0.0/33").is_err());
    }

    #[test]
    fn the_plan_fits_uids_and_addresses() {
        let s = Subnet::parse("10.200.0.0/24").unwrap();
        let p = Plan::new(100_000, s, 200).unwrap();
        assert_eq!(p.uid_base(0), 100_000);
        assert_eq!(p.uid_base(2), 100_000 + 2 * 65_536);
        assert_eq!(p.address(0), [10, 200, 0, 1]);
        assert_eq!(p.address(5), [10, 200, 0, 6]);
        let full = Plan::new(100_000, s, 254).unwrap();
        assert_eq!(
            full.address(253),
            [10, 200, 0, 254],
            "the last address stays free"
        );
        assert!(Plan::new(100_000, s, 255).is_err(), "a /24 gives 254");
        let tiny = Subnet::parse("10.200.0.0/31").unwrap();
        assert_eq!(tiny.usable(), 0);
        assert!(Plan::new(100_000, tiny, 1).is_err());
        assert!(
            Plan::new(u32::MAX - 65_536, s, 1).is_ok(),
            "the range ends at 4294967294"
        );
        assert!(
            Plan::new(u32::MAX - 65_535, s, 1).is_err(),
            "uid 4294967295 is -1, reserved"
        );
        assert!(Plan::new(0, s, 0).is_err());
    }

    #[test]
    fn slots_are_the_lowest_free_and_kept_until_released() {
        let mut s = Slots::default();
        assert_eq!(
            (s.take(3), s.take(3), s.take(3), s.take(3)),
            (Some(0), Some(1), Some(2), None)
        );
        s.release(1);
        assert_eq!(s.take(3), Some(1));
        let mut r = Slots::default();
        assert!(r.hold(2) && !r.hold(2));
        assert_eq!(r.take(3), Some(0));
    }

    #[test]
    fn host_interface_names_fit_ifnamsiz() {
        assert_eq!(host_interface(0), "cx0");
        let n = host_interface(u32::MAX);
        assert_eq!(n, "cx4294967295");
        assert!(crate::rtnl::ifname_ok(&n));
    }

    // Scene 7 of the demo started c000…0005 and c000…0006 side by side; when the name came from the ID's first 13
    // hex digits, both got `cxc000000000000` and the second start failed with EEXIST.
    #[test]
    fn instances_whose_ids_share_a_prefix_get_different_host_interfaces() {
        let mut s = Slots::default();
        let a = s.take(4).expect("a free slot");
        let b = s.take(4).expect("a second free slot");
        assert_ne!(host_interface(a), host_interface(b));
    }
}
