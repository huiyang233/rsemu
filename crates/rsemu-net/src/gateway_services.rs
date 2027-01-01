//! Stateless L3/L4 packet builders and gateway DHCPv4/DNS/ICMP responders.

use std::net::Ipv4Addr;

use crate::ieee80211::{BROADCAST_MAC, ETH_HDR_LEN, ETHERTYPE_IPV4};

const DHCP_MAGIC: [u8; 4] = [99, 130, 83, 99];

/// Computes RFC 1071 one's-complement Internet checksum.
pub fn inet_checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let (chunks, remainder) = data.as_chunks::<2>();
    for c in chunks {
        sum += u16::from_be_bytes(*c) as u32;
    }
    if let Some(&last) = remainder.first() {
        sum += (last as u32) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

pub fn udp_checksum(src_ip: [u8; 4], dst_ip: [u8; 4], udp_segment: &[u8]) -> u16 {
    let mut buf = Vec::with_capacity(12 + udp_segment.len());
    buf.extend_from_slice(&src_ip);
    buf.extend_from_slice(&dst_ip);
    buf.push(0);
    buf.push(17);
    buf.extend_from_slice(&(udp_segment.len() as u16).to_be_bytes());
    buf.extend_from_slice(udp_segment);
    let c = inet_checksum(&buf);
    if c == 0 { 0xFFFF } else { c }
}

fn push_eth_ipv4_hdr(
    out: &mut Vec<u8>,
    dst_mac: [u8; 6],
    src_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    proto: u8,
    payload_len: u16,
) {
    let total_len = 20 + payload_len;
    out.extend_from_slice(&dst_mac);
    out.extend_from_slice(&src_mac);
    out.extend_from_slice(&ETHERTYPE_IPV4.to_be_bytes());
    let ip_start = out.len();
    out.extend_from_slice(&[0x45, 0x00]);
    out.extend_from_slice(&total_len.to_be_bytes());
    out.extend_from_slice(&[0, 0, 0x40, 0, 64, proto, 0, 0]);
    out.extend_from_slice(&src_ip);
    out.extend_from_slice(&dst_ip);
    let cksum = inet_checksum(&out[ip_start..ip_start + 20]);
    out[ip_start + 10..ip_start + 12].copy_from_slice(&cksum.to_be_bytes());
}

pub fn build_eth_ipv4_udp(
    dst_mac: [u8; 6],
    src_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    payload: &[u8],
) -> Vec<u8> {
    let udp_len = (8 + payload.len()) as u16;
    let mut out = Vec::with_capacity(ETH_HDR_LEN + 20 + udp_len as usize);
    push_eth_ipv4_hdr(&mut out, dst_mac, src_mac, src_ip, dst_ip, 17, udp_len);
    let udp_start = out.len();
    out.extend_from_slice(&src_port.to_be_bytes());
    out.extend_from_slice(&dst_port.to_be_bytes());
    out.extend_from_slice(&udp_len.to_be_bytes());
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(payload);
    let u_cksum = udp_checksum(src_ip, dst_ip, &out[udp_start..]);
    out[udp_start + 6..udp_start + 8].copy_from_slice(&u_cksum.to_be_bytes());
    out
}

pub fn build_eth_ipv4_icmp(
    dst_mac: [u8; 6],
    src_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    icmp_bytes: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(ETH_HDR_LEN + 20 + icmp_bytes.len());
    push_eth_ipv4_hdr(
        &mut out,
        dst_mac,
        src_mac,
        src_ip,
        dst_ip,
        1,
        icmp_bytes.len() as u16,
    );
    out.extend_from_slice(icmp_bytes);
    out
}

pub(crate) struct DhcpReply {
    pub frame: Vec<u8>,
    pub leased_mac: Option<[u8; 6]>,
}

/// Converts a CIDR prefix length (`0..=32`) into an IPv4 subnet mask.
pub(crate) fn prefix_to_mask(prefix: u8) -> [u8; 4] {
    let mask = if prefix == 0 {
        0u32
    } else if prefix >= 32 {
        u32::MAX
    } else {
        u32::MAX << (32 - prefix)
    };
    mask.to_be_bytes()
}

pub(crate) fn build_dhcp_server_reply(
    gw_mac: [u8; 6],
    gw_ip: Ipv4Addr,
    subnet_prefix: u8,
    lease_ip: Ipv4Addr,
    src_mac: [u8; 6],
    src_ip: Ipv4Addr,
    pkt: &[u8],
) -> Option<DhcpReply> {
    if pkt.len() < 240 || pkt[0] != 1 || pkt[236..240] != DHCP_MAGIC {
        return None;
    }
    let flags = u16::from_be_bytes([pkt[10], pkt[11]]);
    let mut client_mac = src_mac;
    client_mac.copy_from_slice(&pkt[28..34]);
    let msg_type = find_dhcp_option(&pkt[240..], 53).and_then(|v| v.first().copied());
    let (reply_type, leased_mac) = match msg_type {
        Some(1) => (2u8, None),
        Some(3) => (5u8, Some(client_mac)),
        _ => return None,
    };

    let gw = gw_ip.octets();
    let mask = prefix_to_mask(subnet_prefix);
    let mut resp = vec![0u8; 240];
    resp[0] = 2;
    resp[1] = 1;
    resp[2] = 6;
    resp[4..8].copy_from_slice(&pkt[4..8]);
    resp[10..12].copy_from_slice(&flags.to_be_bytes());
    resp[16..20].copy_from_slice(&lease_ip.octets());
    resp[20..24].copy_from_slice(&gw);
    resp[28..34].copy_from_slice(&client_mac);
    resp[236..240].copy_from_slice(&DHCP_MAGIC);
    resp.extend_from_slice(&[53, 1, reply_type, 54, 4]);
    resp.extend_from_slice(&gw);
    resp.extend_from_slice(&[51, 4]);
    resp.extend_from_slice(&86_400u32.to_be_bytes());
    resp.extend_from_slice(&[1, 4]);
    resp.extend_from_slice(&mask);
    resp.extend_from_slice(&[3, 4]);
    resp.extend_from_slice(&gw);
    resp.extend_from_slice(&[6, 4]);
    resp.extend_from_slice(&gw);
    resp.push(255);

    let (dst_mac, dst_ip) = if (flags & 0x8000) != 0 || src_ip.is_unspecified() {
        (BROADCAST_MAC, [255, 255, 255, 255])
    } else {
        (client_mac, lease_ip.octets())
    };
    Some(DhcpReply {
        frame: build_eth_ipv4_udp(dst_mac, gw_mac, gw, dst_ip, 67, 68, &resp),
        leased_mac,
    })
}

fn find_dhcp_option(opts: &[u8], code: u8) -> Option<&[u8]> {
    let mut i = 0;
    while i < opts.len() {
        let opt = opts[i];
        if opt == 255 {
            break;
        }
        if opt == 0 {
            i += 1;
            continue;
        }
        let len = *opts.get(i + 1)? as usize;
        let val = opts.get(i + 2..i + 2 + len)?;
        if opt == code {
            return Some(val);
        }
        i += 2 + len;
    }
    None
}

pub(crate) fn parse_dns_question(dns: &[u8]) -> Option<(String, u16, u16, usize)> {
    if dns.len() < 12 || u16::from_be_bytes([dns[4], dns[5]]) == 0 {
        return None;
    }
    let mut pos = 12usize;
    let mut labels = Vec::new();
    loop {
        let len = *dns.get(pos)? as usize;
        pos += 1;
        if len == 0 {
            break;
        }
        labels.push(String::from_utf8_lossy(dns.get(pos..pos + len)?).into_owned());
        pos += len;
    }
    let qtype = u16::from_be_bytes([*dns.get(pos)?, *dns.get(pos + 1)?]);
    let qclass = u16::from_be_bytes([*dns.get(pos + 2)?, *dns.get(pos + 3)?]);
    Some((labels.join("."), qtype, qclass, pos + 4))
}

pub(crate) fn build_dns_response(dns: &[u8], qend: usize, resolved: Option<Ipv4Addr>) -> Vec<u8> {
    let mut resp = Vec::with_capacity(qend + 16);
    resp.extend_from_slice(&dns[0..2]);
    resp.extend_from_slice(&[0x85, 0x80, 0x00, 0x01, 0x00, u8::from(resolved.is_some())]);
    resp.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
    resp.extend_from_slice(&dns[12..qend]);
    if let Some(ip) = resolved {
        resp.extend_from_slice(&[0xC0, 0x0C, 0x00, 0x01, 0x00, 0x01]);
        resp.extend_from_slice(&60u32.to_be_bytes());
        resp.extend_from_slice(&4u16.to_be_bytes());
        resp.extend_from_slice(&ip.octets());
    }
    resp
}

pub(crate) fn build_icmp_echo_reply(
    gw_mac: [u8; 6],
    gw_ip: Ipv4Addr,
    src_mac: [u8; 6],
    src_ip: Ipv4Addr,
    icmp: &[u8],
) -> Option<Vec<u8>> {
    if icmp.len() < 8 || icmp[0] != 8 {
        return None;
    }
    let mut reply = icmp.to_vec();
    reply[0] = 0;
    reply[2] = 0;
    reply[3] = 0;
    let cksum = inet_checksum(&reply);
    reply[2..4].copy_from_slice(&cksum.to_be_bytes());
    Some(build_eth_ipv4_icmp(
        src_mac,
        gw_mac,
        gw_ip.octets(),
        src_ip.octets(),
        &reply,
    ))
}
