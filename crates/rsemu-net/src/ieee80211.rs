//! Minimal IEEE 802.11 management/data framing, RSN/CCMP helpers, and L2-L4 packet helpers.

use crate::crypto::{self, RSN_IE_WPA2_CCMP};

pub const TYPE_MGMT: u8 = 0;
pub const TYPE_DATA: u8 = 2;

pub const SUBTYPE_ASSOC_REQ: u8 = 0;
pub const SUBTYPE_ASSOC_RESP: u8 = 1;
pub const SUBTYPE_PROBE_REQ: u8 = 4;
pub const SUBTYPE_PROBE_RESP: u8 = 5;
pub const SUBTYPE_BEACON: u8 = 8;
pub const SUBTYPE_AUTH: u8 = 11;
pub const SUBTYPE_DEAUTH: u8 = 12;

pub const SUBTYPE_DATA: u8 = 0;
pub const SUBTYPE_QOS_DATA: u8 = 8;

pub const CAPS_ESS: u16 = 0x0001;
pub const CAPS_PRIVACY: u16 = 0x0011;

pub const ETH_HDR_LEN: usize = 14;
pub const ETHERTYPE_IPV4: u16 = 0x0800;
pub const LLC_SNAP_HDR: [u8; 6] = [0xAA, 0xAA, 0x03, 0x00, 0x00, 0x00];
pub const BROADCAST_MAC: [u8; 6] = [0xFF; 6];
const SUPPORTED_RATES: [u8; 8] = [0x82, 0x84, 0x8B, 0x96, 0x0C, 0x12, 0x18, 0x24];

/// Basic 802.11 frame header fields (first 24 bytes).
#[derive(Debug, Clone, Copy)]
pub struct FrameHeader {
    pub frame_type: u8,
    pub subtype: u8,
    pub to_ds: bool,
    pub from_ds: bool,
    pub protected: bool,
    pub addr1: [u8; 6],
    pub addr2: [u8; 6],
    pub addr3: [u8; 6],
}

impl FrameHeader {
    pub fn parse(frame: &[u8]) -> Option<Self> {
        if frame.len() < 24 {
            return None;
        }
        let fc0 = frame[0];
        let fc1 = frame[1];
        Some(Self {
            frame_type: (fc0 >> 2) & 0x03,
            subtype: (fc0 >> 4) & 0x0F,
            to_ds: (fc1 & 0x01) != 0,
            from_ds: (fc1 & 0x02) != 0,
            protected: (fc1 & 0x40) != 0,
            addr1: read_mac(frame, 4)?,
            addr2: read_mac(frame, 10)?,
            addr3: read_mac(frame, 16)?,
        })
    }
}

/// Parsed 802.11 management frames relevant to virtual AP and STA state machines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedMgmtFrame {
    Beacon {
        bssid: [u8; 6],
        ssid: String,
        channel: Option<u8>,
    },
    ProbeReq {
        src: [u8; 6],
        dst: [u8; 6],
        bssid: [u8; 6],
        ssid: String,
    },
    ProbeResp {
        bssid: [u8; 6],
        ssid: String,
        channel: Option<u8>,
    },
    Auth {
        src: [u8; 6],
        dst: [u8; 6],
        bssid: [u8; 6],
        alg: u16,
        seq: u16,
        status: u16,
    },
    AssocReq {
        src: [u8; 6],
        dst: [u8; 6],
        bssid: [u8; 6],
        ssid: String,
    },
    AssocResp {
        src: [u8; 6],
        dst: [u8; 6],
        bssid: [u8; 6],
        status: u16,
        aid: u16,
    },
    Deauth {
        src: [u8; 6],
        dst: [u8; 6],
        bssid: [u8; 6],
        reason: u16,
    },
}

/// Ethernet II frame extracted from an 802.11 data frame.
#[derive(Debug, Clone)]
pub struct EthFrom80211 {
    pub eth: Vec<u8>,
    pub src_mac: [u8; 6],
    pub dst_mac: [u8; 6],
    pub bssid: [u8; 6],
    pub to_ds: bool,
    pub from_ds: bool,
}

#[inline]
fn read_mac(buf: &[u8], off: usize) -> Option<[u8; 6]> {
    let slice = buf.get(off..off + 6)?;
    let mut mac = [0u8; 6];
    mac.copy_from_slice(slice);
    Some(mac)
}

#[inline]
fn read_u16_le(buf: &[u8], off: usize) -> Option<u16> {
    let slice = buf.get(off..off + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn push_mgmt_hdr(
    out: &mut Vec<u8>,
    subtype: u8,
    addr1: [u8; 6],
    addr2: [u8; 6],
    addr3: [u8; 6],
    seq_num: u16,
) {
    out.push((subtype << 4) | (TYPE_MGMT << 2));
    out.push(0x00);
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&addr1);
    out.extend_from_slice(&addr2);
    out.extend_from_slice(&addr3);
    out.extend_from_slice(&(seq_num << 4).to_le_bytes());
}

fn push_ie(out: &mut Vec<u8>, id: u8, data: &[u8]) {
    let len = data.len().min(u8::MAX as usize);
    out.push(id);
    out.push(len as u8);
    out.extend_from_slice(&data[..len]);
}

fn parse_ies(ies: &[u8]) -> (String, Option<u8>) {
    let mut ssid = String::new();
    let mut channel = None;
    let mut pos = 0usize;
    while pos + 2 <= ies.len() {
        let id = ies[pos];
        let len = ies[pos + 1] as usize;
        pos += 2;
        let Some(val) = ies.get(pos..pos + len) else {
            break;
        };
        match id {
            0 => ssid = String::from_utf8_lossy(val).into_owned(),
            3 if !val.is_empty() => channel = Some(val[0]),
            _ => {}
        }
        pos += len;
    }
    (ssid, channel)
}

/// Returns the tagged IE slice of a Beacon, ProbeResp, or AssocReq frame.
fn mgmt_ies(frame: &[u8]) -> Option<&[u8]> {
    let hdr = FrameHeader::parse(frame)?;
    if hdr.frame_type != TYPE_MGMT {
        return None;
    }
    let body = frame.get(24..)?;
    match hdr.subtype {
        SUBTYPE_BEACON | SUBTYPE_PROBE_RESP => body.get(12..),
        SUBTYPE_ASSOC_REQ => body.get(4..),
        _ => None,
    }
}

/// Returns the raw RSN IE TLV (Tag 48) inside a Beacon, ProbeResp, or AssocReq frame.
pub fn frame_rsn_ie(frame: &[u8]) -> Option<&[u8]> {
    let ies = mgmt_ies(frame)?;
    let mut pos = 0usize;
    while pos + 2 <= ies.len() {
        let id = ies[pos];
        let len = ies[pos + 1] as usize;
        let end = pos + 2 + len;
        if end > ies.len() {
            break;
        }
        if id == 48 {
            return Some(&ies[pos..end]);
        }
        pos = end;
    }
    None
}

/// Returns `true` if a Beacon, ProbeResp, or AssocReq contains an RSN IE (Tag 48).
pub fn frame_has_rsn_ie(frame: &[u8]) -> bool {
    frame_rsn_ie(frame).is_some()
}

/// Returns `true` if a Beacon/ProbeResp/AssocReq capability field has the Privacy bit set.
pub fn frame_has_privacy(frame: &[u8]) -> bool {
    let Some(hdr) = FrameHeader::parse(frame) else {
        return false;
    };
    if hdr.frame_type != TYPE_MGMT {
        return false;
    }
    let off = match hdr.subtype {
        SUBTYPE_BEACON | SUBTYPE_PROBE_RESP => 24 + 10,
        SUBTYPE_ASSOC_REQ => 24,
        _ => return false,
    };
    read_u16_le(frame, off).is_some_and(|caps| (caps & 0x0010) != 0)
}

/// Returns `true` if a Data frame has the 802.11 Protected bit (`0x40`) set.
pub fn is_data_protected(frame: &[u8]) -> bool {
    FrameHeader::parse(frame).is_some_and(|h| h.frame_type == TYPE_DATA && h.protected)
}

/// Parses an 802.11 management frame.
pub fn parse_mgmt_frame(frame: &[u8]) -> Option<ParsedMgmtFrame> {
    let hdr = FrameHeader::parse(frame)?;
    if hdr.frame_type != TYPE_MGMT {
        return None;
    }
    let body = frame.get(24..)?;
    match hdr.subtype {
        SUBTYPE_BEACON => {
            let (ssid, channel) = parse_ies(body.get(12..)?);
            Some(ParsedMgmtFrame::Beacon {
                bssid: hdr.addr3,
                ssid,
                channel,
            })
        }
        SUBTYPE_PROBE_REQ => {
            let (ssid, _) = parse_ies(body);
            Some(ParsedMgmtFrame::ProbeReq {
                src: hdr.addr2,
                dst: hdr.addr1,
                bssid: hdr.addr3,
                ssid,
            })
        }
        SUBTYPE_PROBE_RESP => {
            let (ssid, channel) = parse_ies(body.get(12..)?);
            Some(ParsedMgmtFrame::ProbeResp {
                bssid: hdr.addr3,
                ssid,
                channel,
            })
        }
        SUBTYPE_AUTH => Some(ParsedMgmtFrame::Auth {
            src: hdr.addr2,
            dst: hdr.addr1,
            bssid: hdr.addr3,
            alg: read_u16_le(body, 0)?,
            seq: read_u16_le(body, 2)?,
            status: read_u16_le(body, 4)?,
        }),
        SUBTYPE_ASSOC_REQ => {
            let (ssid, _) = parse_ies(body.get(4..)?);
            Some(ParsedMgmtFrame::AssocReq {
                src: hdr.addr2,
                dst: hdr.addr1,
                bssid: hdr.addr3,
                ssid,
            })
        }
        SUBTYPE_ASSOC_RESP => Some(ParsedMgmtFrame::AssocResp {
            src: hdr.addr2,
            dst: hdr.addr1,
            bssid: hdr.addr3,
            status: read_u16_le(body, 2)?,
            aid: read_u16_le(body, 4)? & 0x3FFF,
        }),
        SUBTYPE_DEAUTH => Some(ParsedMgmtFrame::Deauth {
            src: hdr.addr2,
            dst: hdr.addr1,
            bssid: hdr.addr3,
            reason: read_u16_le(body, 0)?,
        }),
        _ => None,
    }
}

/// Builds an 802.11 Beacon frame with optional WPA2-PSK RSN IE and Privacy capability bit.
pub fn build_beacon_rsn(
    bssid: [u8; 6],
    timestamp_us: u64,
    channel: u8,
    ssid: &str,
    seq_num: u16,
    wpa2: bool,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(90 + ssid.len());
    push_mgmt_hdr(
        &mut out,
        SUBTYPE_BEACON,
        BROADCAST_MAC,
        bssid,
        bssid,
        seq_num,
    );
    out.extend_from_slice(&timestamp_us.to_le_bytes());
    out.extend_from_slice(&100u16.to_le_bytes());
    out.extend_from_slice(&(if wpa2 { CAPS_PRIVACY } else { CAPS_ESS }).to_le_bytes());
    push_ie(&mut out, 0, ssid.as_bytes());
    push_ie(&mut out, 1, &SUPPORTED_RATES);
    push_ie(&mut out, 3, &[channel]);
    if wpa2 {
        push_ie(&mut out, 48, &RSN_IE_WPA2_CCMP);
    }
    out
}

pub fn build_beacon(
    bssid: [u8; 6],
    timestamp_us: u64,
    channel: u8,
    ssid: &str,
    seq_num: u16,
) -> Vec<u8> {
    build_beacon_rsn(bssid, timestamp_us, channel, ssid, seq_num, false)
}

pub fn build_probe_req(src: [u8; 6], ssid: &str, seq_num: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(48 + ssid.len());
    push_mgmt_hdr(
        &mut out,
        SUBTYPE_PROBE_REQ,
        BROADCAST_MAC,
        src,
        BROADCAST_MAC,
        seq_num,
    );
    push_ie(&mut out, 0, ssid.as_bytes());
    push_ie(&mut out, 1, &SUPPORTED_RATES);
    out
}

/// Builds an 802.11 Probe Response frame with optional WPA2-PSK RSN IE and Privacy bit.
pub fn build_probe_resp_rsn(
    dst: [u8; 6],
    bssid: [u8; 6],
    timestamp_us: u64,
    channel: u8,
    ssid: &str,
    seq_num: u16,
    wpa2: bool,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(90 + ssid.len());
    push_mgmt_hdr(&mut out, SUBTYPE_PROBE_RESP, dst, bssid, bssid, seq_num);
    out.extend_from_slice(&timestamp_us.to_le_bytes());
    out.extend_from_slice(&100u16.to_le_bytes());
    out.extend_from_slice(&(if wpa2 { CAPS_PRIVACY } else { CAPS_ESS }).to_le_bytes());
    push_ie(&mut out, 0, ssid.as_bytes());
    push_ie(&mut out, 1, &SUPPORTED_RATES);
    push_ie(&mut out, 3, &[channel]);
    if wpa2 {
        push_ie(&mut out, 48, &RSN_IE_WPA2_CCMP);
    }
    out
}

pub fn build_probe_resp(
    dst: [u8; 6],
    bssid: [u8; 6],
    timestamp_us: u64,
    channel: u8,
    ssid: &str,
    seq_num: u16,
) -> Vec<u8> {
    build_probe_resp_rsn(dst, bssid, timestamp_us, channel, ssid, seq_num, false)
}

pub fn build_auth(
    dst: [u8; 6],
    src: [u8; 6],
    bssid: [u8; 6],
    seq: u16,
    status: u16,
    seq_num: u16,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(32);
    push_mgmt_hdr(&mut out, SUBTYPE_AUTH, dst, src, bssid, seq_num);
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&status.to_le_bytes());
    out
}

/// Builds an 802.11 Association Request frame with optional RSN IE body (20 bytes).
pub fn build_assoc_req_rsn(
    dst: [u8; 6],
    src: [u8; 6],
    bssid: [u8; 6],
    ssid: &str,
    seq_num: u16,
    rsn_ie_body: Option<&[u8]>,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(72 + ssid.len());
    push_mgmt_hdr(&mut out, SUBTYPE_ASSOC_REQ, dst, src, bssid, seq_num);
    let caps = if rsn_ie_body.is_some() {
        CAPS_PRIVACY
    } else {
        CAPS_ESS
    };
    out.extend_from_slice(&caps.to_le_bytes());
    out.extend_from_slice(&10u16.to_le_bytes());
    push_ie(&mut out, 0, ssid.as_bytes());
    push_ie(&mut out, 1, &SUPPORTED_RATES);
    if let Some(rsn) = rsn_ie_body {
        push_ie(&mut out, 48, rsn);
    }
    out
}

pub fn build_assoc_req(
    dst: [u8; 6],
    src: [u8; 6],
    bssid: [u8; 6],
    ssid: &str,
    seq_num: u16,
) -> Vec<u8> {
    build_assoc_req_rsn(dst, src, bssid, ssid, seq_num, None)
}

pub fn build_assoc_resp(
    dst: [u8; 6],
    src: [u8; 6],
    bssid: [u8; 6],
    status: u16,
    aid: u16,
    seq_num: u16,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(44);
    push_mgmt_hdr(&mut out, SUBTYPE_ASSOC_RESP, dst, src, bssid, seq_num);
    out.extend_from_slice(&CAPS_ESS.to_le_bytes());
    out.extend_from_slice(&status.to_le_bytes());
    out.extend_from_slice(&(0xC000u16 | (aid & 0x3FFF)).to_le_bytes());
    push_ie(&mut out, 1, &SUPPORTED_RATES);
    out
}

pub fn build_deauth(
    dst: [u8; 6],
    src: [u8; 6],
    bssid: [u8; 6],
    reason: u16,
    seq_num: u16,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(28);
    push_mgmt_hdr(&mut out, SUBTYPE_DEAUTH, dst, src, bssid, seq_num);
    out.extend_from_slice(&reason.to_le_bytes());
    out
}

fn llc_to_eth(dst_mac: [u8; 6], src_mac: [u8; 6], payload: &[u8]) -> Option<Vec<u8>> {
    if payload.len() < 8 || payload[..6] != LLC_SNAP_HDR {
        return None;
    }
    let mut eth = Vec::with_capacity(ETH_HDR_LEN + payload.len() - 8);
    eth.extend_from_slice(&dst_mac);
    eth.extend_from_slice(&src_mac);
    eth.extend_from_slice(&payload[6..]);
    Some(eth)
}

/// Converts an unencrypted 802.11 Data/QoS-Data frame with LLC/SNAP into Ethernet II.
pub fn data_to_ethernet(frame: &[u8]) -> Option<EthFrom80211> {
    data_to_ethernet_ccmp(frame, None)
}

/// Converts an 802.11 Data/QoS-Data frame (unencrypted or CCMP when `tk` is `Some`) into Ethernet II.
pub fn data_to_ethernet_ccmp(frame: &[u8], tk: Option<&[u8; 16]>) -> Option<EthFrom80211> {
    let hdr = FrameHeader::parse(frame)?;
    if hdr.frame_type != TYPE_DATA {
        return None;
    }
    let hdr_len = match hdr.subtype {
        SUBTYPE_DATA => 24,
        SUBTYPE_QOS_DATA => 26,
        _ => return None,
    };
    let (bssid, src_mac, dst_mac) = match (hdr.to_ds, hdr.from_ds) {
        (true, false) => (hdr.addr1, hdr.addr2, hdr.addr3),
        (false, true) => (hdr.addr2, hdr.addr3, hdr.addr1),
        _ => return None,
    };
    let raw_payload = frame.get(hdr_len..)?;
    let eth = if hdr.protected {
        let key = tk?;
        let mut hdr24 = [0u8; 24];
        hdr24.copy_from_slice(&frame[..24]);
        let (_pn, plain) = crypto::ccmp_decrypt(key, &hdr24, raw_payload)?;
        llc_to_eth(dst_mac, src_mac, &plain)?
    } else {
        llc_to_eth(dst_mac, src_mac, raw_payload)?
    };
    Some(EthFrom80211 {
        eth,
        src_mac,
        dst_mac,
        bssid,
        to_ds: hdr.to_ds,
        from_ds: hdr.from_ds,
    })
}

fn build_data_frame(
    eth: &[u8],
    bssid: [u8; 6],
    seq_num: u16,
    from_ds: bool,
    ccmp: Option<(&[u8; 16], u64)>,
) -> Option<Vec<u8>> {
    let dst = read_mac(eth, 0)?;
    let src = read_mac(eth, 6)?;
    let ethertype = eth.get(12..14)?;
    let body = eth.get(14..)?;
    let mut hdr24 = [0u8; 24];
    hdr24[0] = (SUBTYPE_DATA << 4) | (TYPE_DATA << 2);
    hdr24[1] = if from_ds { 0x02 } else { 0x01 } | if ccmp.is_some() { 0x40 } else { 0x00 };
    if from_ds {
        hdr24[4..10].copy_from_slice(&dst);
        hdr24[10..16].copy_from_slice(&bssid);
        hdr24[16..22].copy_from_slice(&src);
    } else {
        hdr24[4..10].copy_from_slice(&bssid);
        hdr24[10..16].copy_from_slice(&src);
        hdr24[16..22].copy_from_slice(&dst);
    }
    hdr24[22..24].copy_from_slice(&(seq_num << 4).to_le_bytes());

    let mut llc = Vec::with_capacity(8 + body.len());
    llc.extend_from_slice(&LLC_SNAP_HDR);
    llc.extend_from_slice(ethertype);
    llc.extend_from_slice(body);

    let mut out = Vec::with_capacity(24 + llc.len() + 16);
    out.extend_from_slice(&hdr24);
    if let Some((tk, pn)) = ccmp {
        out.extend_from_slice(&crypto::ccmp_encrypt(tk, &hdr24, pn, &llc));
    } else {
        out.extend_from_slice(&llc);
    }
    Some(out)
}

pub fn ethernet_to_from_ds(eth: &[u8], bssid: [u8; 6], seq_num: u16) -> Option<Vec<u8>> {
    build_data_frame(eth, bssid, seq_num, true, None)
}

pub fn ethernet_to_from_ds_ccmp(
    eth: &[u8],
    bssid: [u8; 6],
    seq_num: u16,
    tk: &[u8; 16],
    pn: u64,
) -> Option<Vec<u8>> {
    build_data_frame(eth, bssid, seq_num, true, Some((tk, pn)))
}

pub fn ethernet_to_to_ds(eth: &[u8], bssid: [u8; 6], seq_num: u16) -> Option<Vec<u8>> {
    build_data_frame(eth, bssid, seq_num, false, None)
}

pub fn ethernet_to_to_ds_ccmp(
    eth: &[u8],
    bssid: [u8; 6],
    seq_num: u16,
    tk: &[u8; 16],
    pn: u64,
) -> Option<Vec<u8>> {
    build_data_frame(eth, bssid, seq_num, false, Some((tk, pn)))
}

pub use crate::gateway_services::{
    build_eth_ipv4_icmp, build_eth_ipv4_udp, inet_checksum, udp_checksum,
};
