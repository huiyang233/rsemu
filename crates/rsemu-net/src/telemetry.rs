//! Live network telemetry types, AP profiles, and 802.11/IP packet ring buffer.

use std::collections::VecDeque;
use std::net::Ipv4Addr;

use crate::crypto::{self, ETHERTYPE_EAPOL, KEY_INFO_ACK, KEY_INFO_MIC, KEY_INFO_SECURE};
use crate::ieee80211::{self, ETH_HDR_LEN, ETHERTYPE_IPV4, ParsedMgmtFrame};

pub const PACKET_RING_CAP: usize = 1024;

/// Wireless security mode advertised by a virtual Access Point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WifiSecurity {
    #[default]
    Open,
    Wpa2Psk,
}

/// Configuration for a single virtual Access Point hosted by [`crate::VirtualWifiMedium`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApProfile {
    pub ssid: String,
    pub bssid: [u8; 6],
    pub channel: u8,
    pub rssi: i8,
    pub security: WifiSecurity,
    pub password: String,
    pub enabled: bool,
}

/// Classified protocol for captured packet telemetry records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetProto {
    Mgmt80211,
    Eapol,
    Arp,
    Dhcp,
    Dns,
    Tcp,
    Udp,
    Icmp,
    Other,
}

/// Captured TX/RX packet summary stored in the telemetry ring buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetPacketRecord {
    pub seq: u64,
    pub time_us: u64,
    pub tx: bool,
    pub proto: NetProto,
    pub src: String,
    pub dst: String,
    pub summary: String,
    pub raw: Vec<u8>,
}

/// Active NAT or port-forwarded TCP session tracked by the gateway.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveTcpSession {
    pub id: u64,
    pub inbound: bool,
    pub local: String,
    pub remote: String,
    pub state: String,
    pub tx_bytes: u64,
    pub rx_bytes: u64,
}

/// Point-in-time snapshot of virtual Wi-Fi and gateway telemetry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiTelemetrySnapshot {
    pub mode: String,
    pub sta_associated: bool,
    pub softap_associated: bool,
    pub wpa2_authenticated: bool,
    pub connected_ssid: Option<String>,
    pub security: WifiSecurity,
    pub channel: u8,
    pub mcu_mac: Option<[u8; 6]>,
    pub mcu_ip: Option<Ipv4Addr>,
    pub gateway_ip: Ipv4Addr,
    pub subnet_prefix: u8,
    pub tx_frames: u64,
    pub rx_frames: u64,
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub offline_simulated: bool,
    pub capturing: bool,
    pub active_aps: Vec<ApProfile>,
    pub port_forwards: Vec<(u16, u16)>,
    pub active_sessions: Vec<ActiveTcpSession>,
    pub packets: Vec<NetPacketRecord>,
}

/// Bounded ring buffer capturing raw 802.11 frames and classified metadata.
pub(crate) struct PacketLog {
    next_seq: u64,
    tx_frames: u64,
    rx_frames: u64,
    tx_bytes: u64,
    rx_bytes: u64,
    capturing: bool,
    records: VecDeque<NetPacketRecord>,
}

impl PacketLog {
    pub fn new() -> Self {
        Self {
            next_seq: 1,
            tx_frames: 0,
            rx_frames: 0,
            tx_bytes: 0,
            rx_bytes: 0,
            capturing: true,
            records: VecDeque::with_capacity(PACKET_RING_CAP),
        }
    }

    pub fn set_capturing(&mut self, capturing: bool) {
        self.capturing = capturing;
    }

    pub fn is_capturing(&self) -> bool {
        self.capturing
    }

    pub fn record_frame(
        &mut self,
        time_us: u64,
        tx: bool,
        raw_80211: &[u8],
        decoded_eth: Option<&[u8]>,
    ) {
        if tx {
            self.tx_frames += 1;
            self.tx_bytes += raw_80211.len() as u64;
        } else {
            self.rx_frames += 1;
            self.rx_bytes += raw_80211.len() as u64;
        }
        if !self.capturing {
            return;
        }
        let (proto, src, dst, summary) = classify_frame(raw_80211, decoded_eth);
        let rec = NetPacketRecord {
            seq: self.next_seq,
            time_us,
            tx,
            proto,
            src,
            dst,
            summary,
            raw: raw_80211.to_vec(),
        };
        self.next_seq += 1;
        if self.records.len() >= PACKET_RING_CAP {
            self.records.pop_front();
        }
        self.records.push_back(rec);
    }

    pub fn clear(&mut self) {
        self.records.clear();
    }

    pub fn reset(&mut self) {
        self.next_seq = 1;
        self.tx_frames = 0;
        self.rx_frames = 0;
        self.tx_bytes = 0;
        self.rx_bytes = 0;
        self.records.clear();
    }

    pub fn tx_frames(&self) -> u64 {
        self.tx_frames
    }
    pub fn rx_frames(&self) -> u64 {
        self.rx_frames
    }
    pub fn tx_bytes(&self) -> u64 {
        self.tx_bytes
    }
    pub fn rx_bytes(&self) -> u64 {
        self.rx_bytes
    }

    pub fn records(&self) -> Vec<NetPacketRecord> {
        self.records.iter().cloned().collect()
    }

    pub fn raw_packets(&self) -> Vec<(u64, &[u8])> {
        self.records
            .iter()
            .map(|r| (r.time_us, r.raw.as_slice()))
            .collect()
    }
}

fn fmt_mac(m: [u8; 6]) -> String {
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        m[0], m[1], m[2], m[3], m[4], m[5]
    )
}

fn classify_frame(raw: &[u8], decoded_eth: Option<&[u8]>) -> (NetProto, String, String, String) {
    if let Some(mgmt) = ieee80211::parse_mgmt_frame(raw) {
        return match mgmt {
            ParsedMgmtFrame::Beacon {
                bssid,
                ssid,
                channel,
            } => (
                NetProto::Mgmt80211,
                fmt_mac(bssid),
                "ff:ff:ff:ff:ff:ff".to_string(),
                format!(
                    "Beacon ssid=\"{ssid}\" ch={}{}",
                    channel.unwrap_or(0),
                    if ieee80211::frame_has_rsn_ie(raw) {
                        " [WPA2]"
                    } else {
                        " [Open]"
                    }
                ),
            ),
            ParsedMgmtFrame::ProbeReq { src, dst, ssid, .. } => (
                NetProto::Mgmt80211,
                fmt_mac(src),
                fmt_mac(dst),
                format!("ProbeReq ssid=\"{ssid}\""),
            ),
            ParsedMgmtFrame::ProbeResp {
                bssid,
                ssid,
                channel,
            } => (
                NetProto::Mgmt80211,
                fmt_mac(bssid),
                "sta".to_string(),
                format!("ProbeResp ssid=\"{ssid}\" ch={}", channel.unwrap_or(0)),
            ),
            ParsedMgmtFrame::Auth {
                src,
                dst,
                seq,
                status,
                ..
            } => (
                NetProto::Mgmt80211,
                fmt_mac(src),
                fmt_mac(dst),
                format!("Auth seq={seq} status={status}"),
            ),
            ParsedMgmtFrame::AssocReq { src, dst, ssid, .. } => (
                NetProto::Mgmt80211,
                fmt_mac(src),
                fmt_mac(dst),
                format!("AssocReq ssid=\"{ssid}\""),
            ),
            ParsedMgmtFrame::AssocResp {
                src,
                dst,
                status,
                aid,
                ..
            } => (
                NetProto::Mgmt80211,
                fmt_mac(src),
                fmt_mac(dst),
                format!("AssocResp status={status} aid={aid}"),
            ),
            ParsedMgmtFrame::Deauth {
                src, dst, reason, ..
            } => (
                NetProto::Mgmt80211,
                fmt_mac(src),
                fmt_mac(dst),
                format!("Deauth reason={reason}"),
            ),
        };
    }

    let eth_owned;
    let eth = if let Some(e) = decoded_eth {
        Some(e)
    } else {
        eth_owned = ieee80211::data_to_ethernet(raw).map(|d| d.eth);
        eth_owned.as_deref()
    };
    let Some(eth) = eth else {
        if ieee80211::is_data_protected(raw) {
            let hdr = ieee80211::FrameHeader::parse(raw);
            let (s, d) = hdr
                .map(|h| (fmt_mac(h.addr2), fmt_mac(h.addr1)))
                .unwrap_or_default();
            return (NetProto::Other, s, d, "CCMP Encrypted Data".to_string());
        }
        return (
            NetProto::Other,
            String::new(),
            String::new(),
            format!("802.11 ({}B)", raw.len()),
        );
    };
    classify_eth(eth, ieee80211::is_data_protected(raw))
}

fn classify_eth(eth: &[u8], encrypted: bool) -> (NetProto, String, String, String) {
    if eth.len() < ETH_HDR_LEN {
        return (
            NetProto::Other,
            String::new(),
            String::new(),
            "short eth".into(),
        );
    }
    let dst_mac = [eth[0], eth[1], eth[2], eth[3], eth[4], eth[5]];
    let src_mac = [eth[6], eth[7], eth[8], eth[9], eth[10], eth[11]];
    let ethertype = u16::from_be_bytes([eth[12], eth[13]]);
    let enc_tag = if encrypted { " [CCMP]" } else { "" };

    match ethertype {
        ETHERTYPE_EAPOL => {
            let label = match crypto::parse_eapol_key(&eth[ETH_HDR_LEN..]) {
                Some(k) => {
                    let ack = (k.key_info & KEY_INFO_ACK) != 0;
                    let mic = (k.key_info & KEY_INFO_MIC) != 0;
                    let sec = (k.key_info & KEY_INFO_SECURE) != 0;
                    match (ack, mic, sec) {
                        (true, false, _) => "EAPOL-Key M1",
                        (false, true, false) => "EAPOL-Key M2",
                        (true, true, _) => "EAPOL-Key M3",
                        (false, true, true) => "EAPOL-Key M4",
                        _ => "EAPOL-Key",
                    }
                }
                None => "EAPOL",
            };
            (
                NetProto::Eapol,
                fmt_mac(src_mac),
                fmt_mac(dst_mac),
                label.into(),
            )
        }
        0x0806 => {
            let op = eth
                .get(ETH_HDR_LEN + 6..ETH_HDR_LEN + 8)
                .map(|b| u16::from_be_bytes([b[0], b[1]]))
                .unwrap_or(0);
            let s = match op {
                1 => format!("ARP Request{enc_tag}"),
                2 => format!("ARP Reply{enc_tag}"),
                _ => format!("ARP op={op}{enc_tag}"),
            };
            (NetProto::Arp, fmt_mac(src_mac), fmt_mac(dst_mac), s)
        }
        ETHERTYPE_IPV4 => classify_ipv4(&eth[ETH_HDR_LEN..], enc_tag),
        _ => (
            NetProto::Other,
            fmt_mac(src_mac),
            fmt_mac(dst_mac),
            format!("EtherType 0x{ethertype:04x}{enc_tag}"),
        ),
    }
}

fn classify_ipv4(ip: &[u8], enc_tag: &str) -> (NetProto, String, String, String) {
    if ip.len() < 20 || (ip[0] >> 4) != 4 {
        return (
            NetProto::Other,
            String::new(),
            String::new(),
            "bad IPv4".into(),
        );
    }
    let ihl = ((ip[0] & 0x0F) as usize) * 4;
    let total = (u16::from_be_bytes([ip[2], ip[3]]) as usize).min(ip.len());
    let src_ip = Ipv4Addr::new(ip[12], ip[13], ip[14], ip[15]).to_string();
    let dst_ip = Ipv4Addr::new(ip[16], ip[17], ip[18], ip[19]).to_string();
    let Some(l4) = ip.get(ihl..total) else {
        return (NetProto::Other, src_ip, dst_ip, format!("IPv4{enc_tag}"));
    };
    match ip[9] {
        1 => {
            let t = l4.first().copied().unwrap_or(0);
            let name = match t {
                8 => "Echo Request",
                0 => "Echo Reply",
                _ => "ICMP",
            };
            (NetProto::Icmp, src_ip, dst_ip, format!("{name}{enc_tag}"))
        }
        6 if l4.len() >= 20 => {
            let sp = u16::from_be_bytes([l4[0], l4[1]]);
            let dp = u16::from_be_bytes([l4[2], l4[3]]);
            let fl = l4[13];
            let mut flags = Vec::new();
            if (fl & 0x02) != 0 {
                flags.push("SYN");
            }
            if (fl & 0x10) != 0 {
                flags.push("ACK");
            }
            if (fl & 0x01) != 0 {
                flags.push("FIN");
            }
            if (fl & 0x04) != 0 {
                flags.push("RST");
            }
            if (fl & 0x08) != 0 {
                flags.push("PSH");
            }
            let dlen = l4
                .len()
                .saturating_sub((((l4[12] >> 4) as usize) * 4).max(20));
            (
                NetProto::Tcp,
                format!("{src_ip}:{sp}"),
                format!("{dst_ip}:{dp}"),
                format!("TCP [{}] len={dlen}{enc_tag}", flags.join(",")),
            )
        }
        17 if l4.len() >= 8 => {
            let sp = u16::from_be_bytes([l4[0], l4[1]]);
            let dp = u16::from_be_bytes([l4[2], l4[3]]);
            let len = l4.len() - 8;
            if matches!((sp, dp), (67, 68) | (68, 67)) {
                (
                    NetProto::Dhcp,
                    format!("{src_ip}:{sp}"),
                    format!("{dst_ip}:{dp}"),
                    format!("DHCP ({len}B){enc_tag}"),
                )
            } else if sp == 53 || dp == 53 {
                (
                    NetProto::Dns,
                    format!("{src_ip}:{sp}"),
                    format!("{dst_ip}:{dp}"),
                    format!("DNS ({len}B){enc_tag}"),
                )
            } else {
                (
                    NetProto::Udp,
                    format!("{src_ip}:{sp}"),
                    format!("{dst_ip}:{dp}"),
                    format!("UDP len={len}{enc_tag}"),
                )
            }
        }
        p => (
            NetProto::Other,
            src_ip,
            dst_ip,
            format!("IP proto={p}{enc_tag}"),
        ),
    }
}
