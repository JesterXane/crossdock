//! rtnetlink requests for routed veth networking (JAM-727 decisions 14 and 65), built byte by byte from the kernel
//! UAPI headers: `linux/netlink.h` (`struct nlmsghdr`, `struct nlmsgerr`, attribute alignment), `linux/rtnetlink.h`
//! (`struct ifinfomsg`, `struct rtmsg`, `RTM_*`), `linux/if_addr.h` (`struct ifaddrmsg`, `IFA_*`), `linux/if_link.h`
//! (`IFLA_*`) and `linux/veth.h` (`VETH_INFO_PEER`). Netlink integers are in host byte order; IPv4 addresses are in
//! network byte order, as the kernel stores them (`man 7 rtnetlink`).
//!
//! The builders and [`parse_reply`] are plain bytes; [`Conn`] (Linux) sends them on a
//! `crossdb_sys::isolation::RouteSocket` and waits for each acknowledgement.

pub const NLMSG_ERROR: u16 = 2;
pub const RTM_NEWLINK: u16 = 16;
pub const RTM_DELLINK: u16 = 17;
pub const RTM_GETLINK: u16 = 18;
pub const RTM_NEWADDR: u16 = 20;
pub const RTM_NEWROUTE: u16 = 24;

const NLM_F_REQUEST: u16 = 0x1;
const NLM_F_ACK: u16 = 0x4;
const NLM_F_EXCL: u16 = 0x200;
const NLM_F_CREATE: u16 = 0x400;

const AF_UNSPEC: u8 = 0;
const AF_INET: u8 = 2;
const IFF_UP: u32 = 0x1;

const IFLA_IFNAME: u16 = 3;
const IFLA_LINKINFO: u16 = 18;
const IFLA_NET_NS_PID: u16 = 19;
const IFLA_INFO_KIND: u16 = 1;
const IFLA_INFO_DATA: u16 = 2;
const VETH_INFO_PEER: u16 = 1;
const NLA_F_NESTED: u16 = 1 << 15;

const IFA_ADDRESS: u16 = 1;
const IFA_LOCAL: u16 = 2;

const RTA_DST: u16 = 1;
const RTA_OIF: u16 = 4;
const RTA_GATEWAY: u16 = 5;
const RT_TABLE_MAIN: u8 = 254;
const RTPROT_STATIC: u8 = 4;
const RT_SCOPE_UNIVERSE: u8 = 0;
const RT_SCOPE_LINK: u8 = 253;
const RTN_UNICAST: u8 = 1;
/// `RTNH_F_ONLINK`: the gateway is reachable on the link even if no address of the link's subnet covers it, as in
/// a routed veth whose gateway is the host end.
const RTNH_F_ONLINK: u32 = 4;

/// The longest interface name: `IFNAMSIZ` (16) less the terminating NUL.
pub const MAX_IFNAME: usize = 15;

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

/// A netlink message under construction: the 16-byte header, a fixed family header, then attributes.
struct Msg {
    b: Vec<u8>,
    nests: Vec<usize>,
}

impl Msg {
    fn new(kind: u16, flags: u16, seq: u32) -> Msg {
        let mut b = Vec::with_capacity(128);
        b.extend_from_slice(&0u32.to_ne_bytes()); // length, set by finish
        b.extend_from_slice(&kind.to_ne_bytes());
        b.extend_from_slice(&(flags | NLM_F_REQUEST | NLM_F_ACK).to_ne_bytes());
        b.extend_from_slice(&seq.to_ne_bytes());
        b.extend_from_slice(&0u32.to_ne_bytes()); // port ID 0: the kernel fills in ours
        Msg {
            b,
            nests: Vec::new(),
        }
    }

    /// `struct ifinfomsg` (16 bytes): family, pad, type, index, flags, change.
    fn ifinfo(&mut self, index: i32, flags: u32, change: u32) {
        self.b.push(AF_UNSPEC);
        self.b.push(0);
        self.b.extend_from_slice(&0u16.to_ne_bytes());
        self.b.extend_from_slice(&index.to_ne_bytes());
        self.b.extend_from_slice(&flags.to_ne_bytes());
        self.b.extend_from_slice(&change.to_ne_bytes());
    }

    fn attr(&mut self, kind: u16, data: &[u8]) {
        let len = 4 + data.len();
        self.b.extend_from_slice(&(len as u16).to_ne_bytes());
        self.b.extend_from_slice(&kind.to_ne_bytes());
        self.b.extend_from_slice(data);
        self.b.resize(align4(self.b.len()), 0);
    }

    fn str_attr(&mut self, kind: u16, s: &str) {
        let mut d = s.as_bytes().to_vec();
        d.push(0);
        self.attr(kind, &d);
    }

    fn begin(&mut self, kind: u16) {
        self.nests.push(self.b.len());
        self.b.extend_from_slice(&0u16.to_ne_bytes());
        self.b
            .extend_from_slice(&(kind | NLA_F_NESTED).to_ne_bytes());
    }

    fn end(&mut self) {
        let at = self.nests.pop().expect("a nest was begun");
        let len = (self.b.len() - at) as u16;
        self.b[at..at + 2].copy_from_slice(&len.to_ne_bytes());
    }

    fn finish(mut self) -> Vec<u8> {
        assert!(self.nests.is_empty(), "every nest is ended");
        let len = self.b.len() as u32;
        self.b[0..4].copy_from_slice(&len.to_ne_bytes());
        self.b
    }
}

/// Whether `name` is a valid interface name: 1 to 15 bytes, no `/`, whitespace, NUL, or `.`/`..` (the kernel's
/// `dev_valid_name`).
pub fn ifname_ok(name: &str) -> bool {
    (1..=MAX_IFNAME).contains(&name.len())
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b > b' ' && b < 0x7f && b != b'/' && b != b':')
}

/// Asks for the link named `name` (`RTM_GETLINK`); the reply's `ifi_index` is its index ([`link_index`]).
pub fn get_link(seq: u32, name: &str) -> Vec<u8> {
    let mut m = Msg::new(RTM_GETLINK, 0, seq);
    m.ifinfo(0, 0, 0);
    m.str_attr(IFLA_IFNAME, name);
    m.finish()
}

/// Creates a veth pair `host` and `peer`, with `peer` placed straight into the network namespace of process `pid`.
pub fn new_veth(seq: u32, host: &str, peer: &str, pid: u32) -> Vec<u8> {
    let mut m = Msg::new(RTM_NEWLINK, NLM_F_CREATE | NLM_F_EXCL, seq);
    m.ifinfo(0, 0, 0);
    m.str_attr(IFLA_IFNAME, host);
    m.begin(IFLA_LINKINFO);
    m.str_attr(IFLA_INFO_KIND, "veth");
    m.begin(IFLA_INFO_DATA);
    m.begin(VETH_INFO_PEER);
    // The peer's attributes follow its own ifinfomsg inside VETH_INFO_PEER (linux/veth.h).
    m.ifinfo(0, 0, 0);
    m.str_attr(IFLA_IFNAME, peer);
    m.attr(IFLA_NET_NS_PID, &pid.to_ne_bytes());
    m.end();
    m.end();
    m.end();
    m.finish()
}

/// Deletes the link with this index (deleting one end of a veth pair deletes both).
pub fn del_link(seq: u32, index: i32) -> Vec<u8> {
    let mut m = Msg::new(RTM_DELLINK, 0, seq);
    m.ifinfo(index, 0, 0);
    m.finish()
}

/// Sets a link up.
pub fn link_up(seq: u32, index: i32) -> Vec<u8> {
    let mut m = Msg::new(RTM_NEWLINK, 0, seq);
    m.ifinfo(index, IFF_UP, IFF_UP);
    m.finish()
}

/// Adds an IPv4 address with this prefix length to a link.
pub fn add_addr(seq: u32, index: i32, addr: [u8; 4], prefix: u8) -> Vec<u8> {
    let mut m = Msg::new(RTM_NEWADDR, NLM_F_CREATE | NLM_F_EXCL, seq);
    // struct ifaddrmsg (8 bytes): family, prefixlen, flags, scope, index.
    m.b.push(AF_INET);
    m.b.push(prefix);
    m.b.push(0);
    m.b.push(RT_SCOPE_UNIVERSE);
    m.b.extend_from_slice(&(index as u32).to_ne_bytes());
    m.attr(IFA_LOCAL, &addr);
    m.attr(IFA_ADDRESS, &addr);
    m.finish()
}

/// `struct rtmsg` (12 bytes) for an IPv4 unicast route in the main table.
fn rtmsg(m: &mut Msg, dst_len: u8, scope: u8, flags: u32) {
    m.b.extend_from_slice(&[
        AF_INET,
        dst_len,
        0,
        0,
        RT_TABLE_MAIN,
        RTPROT_STATIC,
        scope,
        RTN_UNICAST,
    ]);
    m.b.extend_from_slice(&flags.to_ne_bytes());
}

/// Adds the default route through `gateway` on link `index`, marked on-link.
pub fn add_default_route(seq: u32, index: i32, gateway: [u8; 4]) -> Vec<u8> {
    let mut m = Msg::new(RTM_NEWROUTE, NLM_F_CREATE | NLM_F_EXCL, seq);
    rtmsg(&mut m, 0, RT_SCOPE_UNIVERSE, RTNH_F_ONLINK);
    m.attr(RTA_GATEWAY, &gateway);
    m.attr(RTA_OIF, &index.to_ne_bytes());
    m.finish()
}

/// Adds a host route (`/32`) to `dst` out of link `index`, as the host does for each instance's address.
pub fn add_host_route(seq: u32, index: i32, dst: [u8; 4]) -> Vec<u8> {
    let mut m = Msg::new(RTM_NEWROUTE, NLM_F_CREATE | NLM_F_EXCL, seq);
    rtmsg(&mut m, 32, RT_SCOPE_LINK, 0);
    m.attr(RTA_DST, &dst);
    m.attr(RTA_OIF, &index.to_ne_bytes());
    m.finish()
}

/// The result of one request: the kernel's acknowledgement (`NLMSG_ERROR` with error 0) or its error number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    Ack,
    /// A positive `errno` value.
    Error(i32),
    /// An `RTM_NEWLINK` reply to [`get_link`]: the link's index.
    Link(i32),
}

/// Reads the first message of a reply datagram for request `seq`.
pub fn parse_reply(b: &[u8], seq: u32) -> Result<Reply, &'static str> {
    if b.len() < 16 {
        return Err("short netlink message");
    }
    let len = u32::from_ne_bytes(b[0..4].try_into().unwrap()) as usize;
    let kind = u16::from_ne_bytes(b[4..6].try_into().unwrap());
    let got_seq = u32::from_ne_bytes(b[8..12].try_into().unwrap());
    if len < 16 || len > b.len() {
        return Err("bad netlink length");
    }
    if got_seq != seq {
        return Err("reply to another request");
    }
    match kind {
        NLMSG_ERROR if len >= 20 => {
            let e = i32::from_ne_bytes(b[16..20].try_into().unwrap());
            Ok(if e == 0 { Reply::Ack } else { Reply::Error(-e) })
        }
        RTM_NEWLINK if len >= 32 => Ok(Reply::Link(i32::from_ne_bytes(
            b[20..24].try_into().unwrap(),
        ))),
        _ => Err("unexpected netlink reply"),
    }
}

/// A netlink connection in the caller's network namespace that numbers its requests and waits for each answer.
#[cfg(target_os = "linux")]
#[derive(Debug)]
pub struct Conn {
    sock: crossdb_sys::isolation::RouteSocket,
    seq: u32,
}

/// `ENODEV` (`asm-generic/errno-base.h`): no such device.
#[cfg(target_os = "linux")]
const ENODEV: i32 = 19;

#[cfg(target_os = "linux")]
impl Conn {
    pub fn open() -> std::io::Result<Conn> {
        Ok(Conn {
            sock: crossdb_sys::isolation::RouteSocket::open()?,
            seq: 0,
        })
    }

    fn next(&mut self) -> u32 {
        self.seq += 1;
        self.seq
    }

    /// The next reply to `seq`, kernel errors included.
    fn receive_any(&self, seq: u32, what: &str) -> std::io::Result<Reply> {
        let mut buf = vec![0u8; 8192];
        let n = self.sock.recv(&mut buf)?;
        parse_reply(&buf[..n], seq).map_err(|e| std::io::Error::other(format!("{what}: {e}")))
    }

    /// The next reply to `seq`; a kernel error becomes an `io::Error` that keeps its errno in the message.
    fn receive(&self, seq: u32, what: &str) -> std::io::Result<Reply> {
        match self.receive_any(seq, what)? {
            Reply::Error(e) => {
                let os = std::io::Error::from_raw_os_error(e);
                Err(std::io::Error::new(os.kind(), format!("{what}: {os}")))
            }
            r => Ok(r),
        }
    }

    /// Sends the request `build` makes for the next sequence number and waits for its acknowledgement.
    pub fn request(
        &mut self,
        what: &str,
        build: impl FnOnce(u32) -> Vec<u8>,
    ) -> std::io::Result<()> {
        let seq = self.next();
        self.sock.send(&build(seq))?;
        match self.receive(seq, what)? {
            Reply::Ack => Ok(()),
            other => Err(std::io::Error::other(format!(
                "{what}: unexpected reply {other:?}"
            ))),
        }
    }

    /// Deletes link `index`; `false` if it was already gone (`ENODEV`). A veth pair also goes by itself when the
    /// network namespace holding one end is destroyed, which the kernel does asynchronously after its last process
    /// exits, so a link found a moment ago can be gone by the time the delete arrives.
    pub fn delete(&mut self, index: i32, what: &str) -> std::io::Result<bool> {
        let seq = self.next();
        self.sock.send(&del_link(seq, index))?;
        match self.receive_any(seq, what)? {
            Reply::Ack => Ok(true),
            Reply::Error(ENODEV) => Ok(false),
            Reply::Error(e) => {
                let os = std::io::Error::from_raw_os_error(e);
                Err(std::io::Error::new(os.kind(), format!("{what}: {os}")))
            }
            other => Err(std::io::Error::other(format!(
                "{what}: unexpected reply {other:?}"
            ))),
        }
    }

    /// A link's index, or `None` if there is no such link (`ENODEV`). The kernel answers with the link, then the
    /// acknowledgement `NLM_F_ACK` asked for; for a missing link the error is the only answer.
    pub fn find(&mut self, name: &str) -> std::io::Result<Option<i32>> {
        let what = format!("find {name}");
        let seq = self.next();
        self.sock.send(&get_link(seq, name))?;
        let index = match self.receive_any(seq, &what)? {
            Reply::Link(i) => i,
            Reply::Error(ENODEV) => return Ok(None),
            Reply::Error(e) => {
                let os = std::io::Error::from_raw_os_error(e);
                return Err(std::io::Error::new(os.kind(), format!("{what}: {os}")));
            }
            Reply::Ack => {
                return Err(std::io::Error::other(format!(
                    "{what}: no link in the reply"
                )));
            }
        };
        match self.receive(seq, &what)? {
            Reply::Ack => Ok(Some(index)),
            other => Err(std::io::Error::other(format!(
                "{what}: unexpected reply {other:?}"
            ))),
        }
    }

    /// A link's index; a missing link is an error.
    pub fn index_of(&mut self, name: &str) -> std::io::Result<i32> {
        self.find(name)?.ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("no link named {name}"),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u16_at(b: &[u8], at: usize) -> u16 {
        u16::from_ne_bytes(b[at..at + 2].try_into().unwrap())
    }

    #[test]
    fn link_up_is_a_header_and_an_ifinfomsg() {
        let b = link_up(7, 3);
        assert_eq!(b.len(), 32);
        assert_eq!(u32::from_ne_bytes(b[0..4].try_into().unwrap()), 32);
        assert_eq!(u16_at(&b, 4), RTM_NEWLINK);
        assert_eq!(u16_at(&b, 6), NLM_F_REQUEST | NLM_F_ACK);
        assert_eq!(u32::from_ne_bytes(b[8..12].try_into().unwrap()), 7);
        assert_eq!(i32::from_ne_bytes(b[20..24].try_into().unwrap()), 3);
        assert_eq!(&b[24..32], &[1, 0, 0, 0, 1, 0, 0, 0]);
    }

    #[test]
    fn attributes_are_padded_to_four_bytes() {
        let b = get_link(1, "eth0");
        // header 16 + ifinfomsg 16 + attribute (4 + "eth0\0" = 9, padded to 12)
        assert_eq!(b.len(), 44);
        assert_eq!(u16_at(&b, 32), 9);
        assert_eq!(u16_at(&b, 34), IFLA_IFNAME);
        assert_eq!(&b[36..41], b"eth0\0");
        assert_eq!(&b[41..44], &[0, 0, 0]);
    }

    #[test]
    fn a_veth_request_nests_the_peer_with_its_own_ifinfomsg() {
        let b = new_veth(2, "cxh0", "eth0", 4242);
        assert_eq!(
            u32::from_ne_bytes(b[0..4].try_into().unwrap()) as usize,
            b.len()
        );
        let at = 32 + 12; // after the host IFLA_IFNAME ("cxh0\0" padded to 12)
        assert_eq!(u16_at(&b, at + 2), IFLA_LINKINFO | NLA_F_NESTED);
        let linkinfo_len = u16_at(&b, at) as usize;
        assert_eq!(at + linkinfo_len, b.len(), "the link info runs to the end");
        // The peer nest holds a 16-byte ifinfomsg, the peer's name and the namespace pid.
        // Link info header (4), IFLA_INFO_KIND "veth\0" (4 + 5, padded to 12), IFLA_INFO_DATA header (4).
        let peer = at + 4 + 12 + 4;
        assert_eq!(u16_at(&b, peer + 2), VETH_INFO_PEER | NLA_F_NESTED);
        assert_eq!(u16_at(&b, peer) as usize, 4 + 16 + 12 + 8);
        assert_eq!(&b[b.len() - 4..], &4242u32.to_ne_bytes());
    }

    #[test]
    fn routes_and_addresses_carry_network_order_addresses() {
        let b = add_addr(3, 2, [10, 200, 0, 2], 24);
        assert_eq!(&b[16..20], &[AF_INET, 24, 0, 0]);
        assert_eq!(&b[28..32], &[10, 200, 0, 2]);
        let r = add_default_route(4, 2, [169, 254, 0, 1]);
        assert_eq!(r[17], 0, "default route: dst_len 0");
        assert_eq!(
            u32::from_ne_bytes(r[24..28].try_into().unwrap()),
            RTNH_F_ONLINK
        );
        assert_eq!(&r[32..36], &[169, 254, 0, 1]);
        let h = add_host_route(5, 9, [10, 200, 0, 2]);
        assert_eq!((h[17], h[22]), (32, RT_SCOPE_LINK));
    }

    #[test]
    fn replies_are_read_and_checked() {
        let mut ack = vec![0u8; 36];
        ack[0..4].copy_from_slice(&36u32.to_ne_bytes());
        ack[4..6].copy_from_slice(&NLMSG_ERROR.to_ne_bytes());
        ack[8..12].copy_from_slice(&5u32.to_ne_bytes());
        assert_eq!(parse_reply(&ack, 5), Ok(Reply::Ack));
        ack[16..20].copy_from_slice(&(-17i32).to_ne_bytes());
        assert_eq!(parse_reply(&ack, 5), Ok(Reply::Error(17)));
        assert!(parse_reply(&ack, 6).is_err());
        assert!(parse_reply(&ack[..10], 5).is_err());
    }

    #[test]
    fn interface_names_follow_the_kernel_rules() {
        assert!(ifname_ok("eth0") && ifname_ok("cx0123456789abc"));
        assert!(
            !ifname_ok("")
                && !ifname_ok("cx0123456789abcd")
                && !ifname_ok("a/b")
                && !ifname_ok("a b")
        );
        assert!(!ifname_ok(".") && !ifname_ok(".."));
    }
}
