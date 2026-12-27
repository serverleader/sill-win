use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Loopback,
    Lan,
    Tailnet,
    Public,
}

fn v4(ip: Ipv4Addr) -> Origin {
    let o = ip.octets();
    if ip.is_loopback() {
        Origin::Loopback
    } else if o[0] == 100 && (64..128).contains(&o[1]) {
        Origin::Tailnet
    } else if ip.is_private() || ip.is_link_local() {
        Origin::Lan
    } else {
        Origin::Public
    }
}

fn v6(ip: Ipv6Addr) -> Origin {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return v4(mapped);
    }
    let s = ip.segments();
    if ip.is_loopback() {
        Origin::Loopback
    } else if s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0 {
        Origin::Tailnet
    } else if (s[0] & 0xffc0) == 0xfe80 || (s[0] & 0xfe00) == 0xfc00 {
        Origin::Lan
    } else {
        Origin::Public
    }
}

pub fn classify(ip: IpAddr) -> Origin {
    match ip {
        IpAddr::V4(a) => v4(a),
        IpAddr::V6(a) => v6(a),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Door {
    Loopback,
    Lan,
    Tailnet,
}

impl Door {
    pub fn for_bind(ip: IpAddr) -> Option<Door> {
        if ip.is_unspecified() {
            return None;
        }
        match classify(ip) {
            Origin::Loopback => Some(Door::Loopback),
            Origin::Lan => Some(Door::Lan),
            Origin::Tailnet => Some(Door::Tailnet),
            Origin::Public => None,
        }
    }

    pub fn admits(self, peer: IpAddr) -> bool {
        let origin = classify(peer);
        match self {
            Door::Loopback => origin == Origin::Loopback,
            Door::Lan => origin == Origin::Lan,
            Door::Tailnet => origin == Origin::Tailnet,
        }
    }

    pub fn allows_pairing(self) -> bool {
        matches!(self, Door::Loopback | Door::Lan)
    }
}
