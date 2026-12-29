//! 对外下载与回源探测共用的公网地址判定。

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    if ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_unspecified()
        || ip.is_documentation()
        || ip.is_multicast()
    {
        return false;
    }
    // 0.0.0.0/8（当前网络）
    if a == 0 {
        return false;
    }
    // 100.64.0.0/10（CGNAT 共享地址空间，RFC 6598）
    if a == 100 && (b & 0b1100_0000) == 64 {
        return false;
    }
    // 192.0.0.0/24（IETF 协议保留段）
    if a == 192 && b == 0 && c == 0 {
        return false;
    }
    // 198.18.0.0/15（基准测试网络，RFC 2544）
    if a == 198 && (b == 18 || b == 19) {
        return false;
    }
    // 240.0.0.0/4（保留地址段，含受限广播）
    if a >= 240 {
        return false;
    }
    true
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_ipv4(v4);
    }
    if let Some(v4) = ip.to_ipv4() {
        return is_public_ipv4(v4);
    }
    let segs = ip.segments();
    // NAT64 64:ff9b::/96：校验内嵌 IPv4 地址
    if segs[0] == 0x0064
        && segs[1] == 0xff9b
        && segs[2] == 0
        && segs[3] == 0
        && segs[4] == 0
        && segs[5] == 0
    {
        let v4 = Ipv4Addr::new(
            (segs[6] >> 8) as u8,
            segs[6] as u8,
            (segs[7] >> 8) as u8,
            segs[7] as u8,
        );
        return is_public_ipv4(v4);
    }
    // NAT64 局部使用段 64:ff9b:1::/48
    if segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0x0001 {
        return false;
    }
    // 6to4 2002::/16：校验内嵌 IPv4 地址
    if segs[0] == 0x2002 {
        let v4 = Ipv4Addr::new(
            (segs[1] >> 8) as u8,
            segs[1] as u8,
            (segs[2] >> 8) as u8,
            segs[2] as u8,
        );
        return is_public_ipv4(v4);
    }
    // Teredo 2001::/32
    if segs[0] == 0x2001 && segs[1] == 0 {
        return false;
    }
    // ULA fc00::/7
    if (segs[0] & 0xfe00) == 0xfc00 {
        return false;
    }
    // Link-local fe80::/10
    if (segs[0] & 0xffc0) == 0xfe80 {
        return false;
    }
    // Site-local fec0::/10
    if (segs[0] & 0xffc0) == 0xfec0 {
        return false;
    }
    // Documentation 2001:db8::/32
    if segs[0] == 0x2001 && segs[1] == 0x0db8 {
        return false;
    }
    // Discard 100::/64
    if segs[0] == 0x0100 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0 {
        return false;
    }
    true
}

pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => is_public_ipv6(v6),
    }
}
