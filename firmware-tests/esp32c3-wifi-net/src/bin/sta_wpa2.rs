#![no_std]
#![no_main]

use esp32c3_wifi_net::crypto::{
    ETHERTYPE_EAPOL, KEY_INFO_ACK, KEY_INFO_MIC, KEY_INFO_SECURE, PBKDF2_DEFAULT_ITERATIONS, Ptk,
    RSN_IE_WPA2_CCMP_TLV, build_eapol_m2, build_eapol_m4, ccmp_decrypt, ccmp_encrypt, derive_ptk,
    parse_eapol_key, pbkdf2_hmac_sha1, verify_eapol_mic,
};
use esp32c3_wifi_net::{
    DMA_BUF_SIZE, FrameHeader, LLC_SNAP_HDR, MAX_ETH_LEN, MgmtFrame, NetScratch, RxFrameQueue,
    SUBTYPE_ASSOC_REQ, SUBTYPE_DATA, SUBTYPE_QOS_DATA, StaticCell, TYPE_DATA, TYPE_MGMT, WifiMac,
    build_auth, build_probe_req, idle_forever, now_instant, parse_mgmt_frame, read_efuse_mac,
    read_host_port, spin_pause, systimer_ms, systimer_ticks, uart_put_bytes_sanitized,
    uart_put_ipv4, uart_puts, write_result,
};
use smoltcp::iface::{Config as IfaceConfig, Interface, SocketSet, SocketStorage};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::{dhcpv4, tcp};
use smoltcp::time::Instant;
use smoltcp::wire::{EthernetAddress, HardwareAddress, IpAddress, IpCidr, Ipv4Address};

const TARGET_SSID: &[u8] = b"rsemu-wpa2";
const PASSPHRASE: &[u8] = b"secret123";
const CHANNEL: u8 = 1;
const RETRY_INTERVAL_MS: u64 = 50;

const RESULT_WPA2_OK: u32 = 0xCAFE_24A2;
const RESULT_WPA2_DEAUTH: u32 = 0xDEAD_24A2;

const SUPPORTED_RATES: [u8; 8] = [0x82, 0x84, 0x8B, 0x96, 0x0C, 0x12, 0x18, 0x24];
const HTTP_GET_REQ: &[u8] = b"GET / HTTP/1.0\r\nHost: localhost\r\n\r\n";
const HTTP_RESP: &[u8] =
    b"HTTP/1.0 200 OK\r\nContent-Type: text/plain\r\n\r\nHello from ESP32-C3 WPA2!\n";

struct Buffers {
    scratch: NetScratch,
    llc_buf: [u8; MAX_ETH_LEN],
    eapol_buf: [u8; 256],
    sockets: [SocketStorage<'static>; 4],
    cli_rx: [u8; 1024],
    cli_tx: [u8; 256],
    srv_rx: [u8; 1024],
    srv_tx: [u8; 512],
    http_rx_body: [u8; 512],
    http_srv_req: [u8; 512],
    tmp: [u8; 128],
}

impl Buffers {
    const fn new() -> Self {
        Self {
            scratch: NetScratch::new(),
            llc_buf: [0u8; MAX_ETH_LEN],
            eapol_buf: [0u8; 256],
            sockets: [SocketStorage::EMPTY; 4],
            cli_rx: [0u8; 1024],
            cli_tx: [0u8; 256],
            srv_rx: [0u8; 1024],
            srv_tx: [0u8; 512],
            http_rx_body: [0u8; 512],
            http_srv_req: [0u8; 512],
            tmp: [0u8; 128],
        }
    }
}

static BUFS: StaticCell<Buffers> = StaticCell::new(Buffers::new());

#[derive(Clone, Copy, PartialEq, Eq)]
enum AssocState {
    Probing,
    Authenticating,
    Associating,
    Associated,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClientState {
    Idle,
    Connecting,
    Done,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ServerState {
    Listening,
    Reading,
    Sending,
    Closing,
    Done,
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    if buf.len() < 4 {
        return None;
    }
    let mut i = 0;
    while i + 3 < buf.len() {
        if &buf[i..i + 4] == b"\r\n\r\n" {
            return Some(i + 4);
        }
        i += 1;
    }
    None
}

fn fail_deauth() -> ! {
    uart_puts("WPA2:DEAUTH\n");
    write_result(RESULT_WPA2_DEAUTH);
    idle_forever()
}

/// Checks whether a Probe Response frame advertises Tag 48 (RSN IE).
fn probe_resp_has_rsn(frame: &[u8]) -> bool {
    let Some(hdr) = FrameHeader::parse(frame) else {
        return false;
    };
    if hdr.frame_type != TYPE_MGMT || hdr.subtype != 5 {
        return false;
    }
    let Some(ies) = frame.get(24 + 12..) else {
        return false;
    };
    let mut pos = 0;
    while pos + 2 <= ies.len() {
        let id = ies[pos];
        let len = ies[pos + 1] as usize;
        pos += 2;
        if pos + len > ies.len() {
            break;
        }
        if id == 48 && len >= 20 {
            return true;
        }
        pos += len;
    }
    false
}

/// Builds an 802.11 Association Request carrying `RSN_IE_WPA2_CCMP_TLV`.
fn build_assoc_req_rsn(
    out: &mut [u8],
    dst: [u8; 6],
    src: [u8; 6],
    bssid: [u8; 6],
    ssid: &[u8],
    seq_num: u16,
) -> Option<usize> {
    let total = 24 + 4 + 2 + ssid.len() + 2 + SUPPORTED_RATES.len() + RSN_IE_WPA2_CCMP_TLV.len();
    if out.len() < total {
        return None;
    }
    let fc0 = (SUBTYPE_ASSOC_REQ << 4) | (TYPE_MGMT << 2);
    out[0..4].copy_from_slice(&[fc0, 0x00, 0x00, 0x00]);
    out[4..10].copy_from_slice(&dst);
    out[10..16].copy_from_slice(&src);
    out[16..22].copy_from_slice(&bssid);
    out[22..24].copy_from_slice(&(seq_num << 4).to_le_bytes());
    out[24..26].copy_from_slice(&0x0011u16.to_le_bytes()); // ESS | Privacy
    out[26..28].copy_from_slice(&10u16.to_le_bytes()); // listen interval
    let mut pos = 28;
    out[pos] = 0;
    out[pos + 1] = ssid.len() as u8;
    pos += 2;
    out[pos..pos + ssid.len()].copy_from_slice(ssid);
    pos += ssid.len();
    out[pos] = 1;
    out[pos + 1] = SUPPORTED_RATES.len() as u8;
    pos += 2;
    out[pos..pos + SUPPORTED_RATES.len()].copy_from_slice(&SUPPORTED_RATES);
    pos += SUPPORTED_RATES.len();
    out[pos..pos + RSN_IE_WPA2_CCMP_TLV.len()].copy_from_slice(&RSN_IE_WPA2_CCMP_TLV);
    pos += RSN_IE_WPA2_CCMP_TLV.len();
    Some(pos)
}

/// Extracts an unencrypted EAPOL-Key payload from a FromDS Data frame.
fn extract_eapol_from_ds(frame: &[u8], bssid: [u8; 6], my_mac: [u8; 6]) -> Option<&[u8]> {
    let hdr = FrameHeader::parse(frame)?;
    if hdr.frame_type != TYPE_DATA || !hdr.from_ds || hdr.to_ds || (frame[1] & 0x40) != 0 {
        return None;
    }
    if hdr.addr2 != bssid || hdr.addr1 != my_mac {
        return None;
    }
    let hdr_len = match hdr.subtype {
        SUBTYPE_DATA => 24,
        SUBTYPE_QOS_DATA => 26,
        _ => return None,
    };
    let payload = frame.get(hdr_len..)?;
    if payload.len() < 8 || payload[..6] != LLC_SNAP_HDR {
        return None;
    }
    if u16::from_be_bytes([payload[6], payload[7]]) != ETHERTYPE_EAPOL {
        return None;
    }
    Some(&payload[8..])
}

/// Sends an unencrypted EAPOL-Key payload wrapped in an 802.11 ToDS Data frame.
fn tx_eapol_to_ds(
    mac: &mut WifiMac,
    bssid: [u8; 6],
    eapol: &[u8],
    out: &mut [u8; DMA_BUF_SIZE],
) -> bool {
    let total = 24 + 8 + eapol.len();
    if total > out.len() {
        return false;
    }
    let src = mac.mac();
    let seq = mac.next_seq();
    out[0..4].copy_from_slice(&[(SUBTYPE_DATA << 4) | (TYPE_DATA << 2), 0x01, 0x00, 0x00]);
    out[4..10].copy_from_slice(&bssid);
    out[10..16].copy_from_slice(&src);
    out[16..22].copy_from_slice(&bssid);
    out[22..24].copy_from_slice(&(seq << 4).to_le_bytes());
    out[24..30].copy_from_slice(&LLC_SNAP_HDR);
    out[30..32].copy_from_slice(&ETHERTYPE_EAPOL.to_be_bytes());
    out[32..total].copy_from_slice(eapol);
    mac.tx_raw_80211(&out[..total])
}

/// Deterministic-but-varied SNonce derived from MAC + SYSTIMER ticks.
fn make_snonce(sta_mac: [u8; 6]) -> [u8; 32] {
    let t = systimer_ticks().to_le_bytes();
    let mut snonce = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        snonce[i] = sta_mac[i % 6] ^ t[i % 8] ^ (i as u8).wrapping_mul(0x5A).wrapping_add(0xC3);
        i += 1;
    }
    snonce
}

fn associate_rsn(mac: &mut WifiMac, scratch: &mut NetScratch) -> [u8; 6] {
    let my_mac = mac.mac();
    let mut state = AssocState::Probing;
    let mut bssid = [0u8; 6];
    let mut last_tx_ms: Option<u64> = None;

    while state != AssocState::Associated {
        let now_ms = systimer_ms();
        let should_tx = match last_tx_ms {
            None => true,
            Some(prev) => now_ms.saturating_sub(prev) >= RETRY_INTERVAL_MS,
        };
        if should_tx {
            let seq = mac.next_seq();
            let frame_len = match state {
                AssocState::Probing => {
                    build_probe_req(&mut scratch.mgmt_tx_buf, my_mac, TARGET_SSID, seq)
                }
                AssocState::Authenticating => {
                    build_auth(&mut scratch.mgmt_tx_buf, bssid, my_mac, bssid, 1, 0, seq)
                }
                AssocState::Associating => build_assoc_req_rsn(
                    &mut scratch.mgmt_tx_buf,
                    bssid,
                    my_mac,
                    bssid,
                    TARGET_SSID,
                    seq,
                ),
                AssocState::Associated => None,
            };
            if let Some(n) = frame_len {
                let _ = mac.tx_raw_80211(&scratch.mgmt_tx_buf[..n]);
                last_tx_ms = Some(now_ms);
            }
        }

        let mut handled_any = false;
        while let Some(frame) = mac.poll_rx_80211() {
            handled_any = true;
            if let Some(mgmt) = parse_mgmt_frame(frame) {
                match (state, mgmt) {
                    (
                        AssocState::Probing,
                        MgmtFrame::ProbeResp {
                            bssid: ap, ssid, ..
                        },
                    ) if ssid == TARGET_SSID && probe_resp_has_rsn(frame) => {
                        bssid = ap;
                        state = AssocState::Authenticating;
                        last_tx_ms = None;
                    }
                    (
                        AssocState::Authenticating,
                        MgmtFrame::Auth {
                            dst,
                            bssid: ap,
                            seq: auth_seq,
                            status,
                            ..
                        },
                    ) if ap == bssid && dst == my_mac && auth_seq == 2 && status == 0 => {
                        state = AssocState::Associating;
                        last_tx_ms = None;
                    }
                    (
                        AssocState::Associating,
                        MgmtFrame::AssocResp {
                            dst,
                            bssid: ap,
                            status,
                            ..
                        },
                    ) if ap == bssid && dst == my_mac && status == 0 => {
                        state = AssocState::Associated;
                    }
                    (_, MgmtFrame::Deauth { dst, bssid: ap, .. })
                        if ap == bssid && dst == my_mac =>
                    {
                        mac.release_rx_desc();
                        fail_deauth();
                    }
                    _ => {}
                }
            }
            mac.release_rx_desc();
            if state == AssocState::Associated {
                break;
            }
        }
        if !handled_any {
            spin_pause(64);
        }
    }

    bssid
}

fn wpa2_4way_handshake(mac: &mut WifiMac, bssid: [u8; 6], bufs: &mut Buffers) -> Ptk {
    let my_mac = mac.mac();

    // Stage 1: wait for EAPOL-Key M1 (or Deauth).
    let (anonce, m1_replay) = loop {
        let mut got = None;
        let mut saw_rx = false;
        while let Some(frame) = mac.poll_rx_80211() {
            saw_rx = true;
            if let Some(MgmtFrame::Deauth { dst, bssid: ap, .. }) = parse_mgmt_frame(frame)
                && ap == bssid
                && dst == my_mac
            {
                mac.release_rx_desc();
                fail_deauth();
            }
            if let Some(eapol_bytes) = extract_eapol_from_ds(frame, bssid, my_mac)
                && let Some(eapol) = parse_eapol_key(eapol_bytes)
            {
                let ack = (eapol.key_info & KEY_INFO_ACK) != 0;
                let mic = (eapol.key_info & KEY_INFO_MIC) != 0;
                let secure = (eapol.key_info & KEY_INFO_SECURE) != 0;
                if ack && !mic && !secure {
                    got = Some((eapol.nonce, eapol.replay_counter));
                }
            }
            mac.release_rx_desc();
            if got.is_some() {
                break;
            }
        }
        if let Some(res) = got {
            break res;
        }
        if !saw_rx {
            spin_pause(64);
        }
    };

    // Derive PMK (PBKDF2-HMAC-SHA1, 4096 iters) and PTK (PRF-384).
    let snonce = make_snonce(my_mac);
    let pmk = pbkdf2_hmac_sha1(PASSPHRASE, TARGET_SSID, PBKDF2_DEFAULT_ITERATIONS);
    let ptk = derive_ptk(&pmk, &bssid, &my_mac, &anonce, &snonce);

    // Stage 2: send EAPOL-Key M2 with MIC.
    let m2_len = build_eapol_m2(
        &ptk.kck,
        &snonce,
        m1_replay,
        &RSN_IE_WPA2_CCMP_TLV,
        &mut bufs.eapol_buf,
    )
    .unwrap_or_else(|| fail_deauth());
    let _ = tx_eapol_to_ds(
        mac,
        bssid,
        &bufs.eapol_buf[..m2_len],
        &mut bufs.scratch.tx_80211_buf,
    );

    // Stage 3: wait for EAPOL-Key M3 (verify MIC!) or Deauth (wrong passphrase).
    let m3_replay = loop {
        let mut got = None;
        let mut saw_rx = false;
        while let Some(frame) = mac.poll_rx_80211() {
            saw_rx = true;
            if let Some(MgmtFrame::Deauth { dst, bssid: ap, .. }) = parse_mgmt_frame(frame)
                && ap == bssid
                && dst == my_mac
            {
                mac.release_rx_desc();
                fail_deauth();
            }
            if let Some(eapol_bytes) = extract_eapol_from_ds(frame, bssid, my_mac)
                && let Some(eapol) = parse_eapol_key(eapol_bytes)
            {
                let ack = (eapol.key_info & KEY_INFO_ACK) != 0;
                let mic = (eapol.key_info & KEY_INFO_MIC) != 0;
                let secure = (eapol.key_info & KEY_INFO_SECURE) != 0;
                if ack && mic && secure {
                    if !verify_eapol_mic(&ptk.kck, &eapol_bytes[..eapol.total_len]) {
                        mac.release_rx_desc();
                        fail_deauth();
                    }
                    got = Some(eapol.replay_counter);
                }
            }
            mac.release_rx_desc();
            if got.is_some() {
                break;
            }
        }
        if let Some(replay) = got {
            break replay;
        }
        if !saw_rx {
            spin_pause(64);
        }
    };

    // Stage 4: send EAPOL-Key M4 with MIC.
    let m4_len =
        build_eapol_m4(&ptk.kck, m3_replay, &mut bufs.eapol_buf).unwrap_or_else(|| fail_deauth());
    let _ = tx_eapol_to_ds(
        mac,
        bssid,
        &bufs.eapol_buf[..m4_len],
        &mut bufs.scratch.tx_80211_buf,
    );

    ptk
}

/// Decrypts an incoming CCMP-protected FromDS 802.11 Data frame into Ethernet II bytes.
fn ccmp_from_ds_to_ethernet(
    frame: &[u8],
    bssid: [u8; 6],
    tk: &[u8; 16],
    llc_out: &mut [u8; MAX_ETH_LEN],
    eth_out: &mut [u8; MAX_ETH_LEN],
) -> Option<usize> {
    let hdr = FrameHeader::parse(frame)?;
    if hdr.frame_type != TYPE_DATA || !hdr.from_ds || hdr.to_ds || (frame[1] & 0x40) == 0 {
        return None;
    }
    if hdr.addr2 != bssid {
        return None;
    }
    let hdr_len = match hdr.subtype {
        SUBTYPE_DATA => 24,
        SUBTYPE_QOS_DATA => 26,
        _ => return None,
    };
    let ccmp_payload = frame.get(hdr_len..)?;
    let mut hdr24 = [0u8; 24];
    hdr24.copy_from_slice(&frame[..24]);
    let (_pn, plain_len) = ccmp_decrypt(tk, &hdr24, ccmp_payload, llc_out)?;
    if plain_len < 8 || llc_out[..6] != LLC_SNAP_HDR {
        return None;
    }
    let eth_len = 14 + (plain_len - 8);
    if eth_len > eth_out.len() {
        return None;
    }
    eth_out[0..6].copy_from_slice(&hdr.addr1); // dst
    eth_out[6..12].copy_from_slice(&hdr.addr3); // src
    eth_out[12..14].copy_from_slice(&llc_out[6..8]); // ethertype
    eth_out[14..eth_len].copy_from_slice(&llc_out[8..plain_len]);
    Some(eth_len)
}

/// Encrypts an outgoing Ethernet II frame as a CCMP-protected ToDS 802.11 Data frame.
fn ethernet_to_to_ds_ccmp(
    eth: &[u8],
    bssid: [u8; 6],
    seq_num: u16,
    tk: &[u8; 16],
    pn: u64,
    llc_buf: &mut [u8; MAX_ETH_LEN],
    out: &mut [u8; DMA_BUF_SIZE],
) -> Option<usize> {
    if eth.len() < 14 {
        return None;
    }
    let body_len = eth.len() - 14;
    let llc_len = 8 + body_len;
    if llc_len > llc_buf.len() {
        return None;
    }
    let mut hdr24 = [0u8; 24];
    hdr24[0] = (SUBTYPE_DATA << 4) | (TYPE_DATA << 2);
    hdr24[1] = 0x01 | 0x40; // ToDS | Protected
    hdr24[4..10].copy_from_slice(&bssid); // A1: BSSID
    hdr24[10..16].copy_from_slice(&eth[6..12]); // A2: STA SA
    hdr24[16..22].copy_from_slice(&eth[0..6]); // A3: DA
    hdr24[22..24].copy_from_slice(&(seq_num << 4).to_le_bytes());

    llc_buf[..6].copy_from_slice(&LLC_SNAP_HDR);
    llc_buf[6..8].copy_from_slice(&eth[12..14]);
    llc_buf[8..llc_len].copy_from_slice(&eth[14..]);

    out[..24].copy_from_slice(&hdr24);
    let enc_len = ccmp_encrypt(tk, &hdr24, pn, &llc_buf[..llc_len], &mut out[24..])?;
    Some(24 + enc_len)
}

struct CcmpWifiDevice<'a> {
    mac: &'a mut WifiMac,
    rx_queue: &'a mut RxFrameQueue,
    bssid: [u8; 6],
    tk: [u8; 16],
    tx_pn: &'a mut u64,
    rx_active_buf: &'a mut [u8; MAX_ETH_LEN],
    tx_eth_buf: &'a mut [u8; MAX_ETH_LEN],
    llc_buf: &'a mut [u8; MAX_ETH_LEN],
    tx_80211_buf: &'a mut [u8; DMA_BUF_SIZE],
}

struct CcmpRxToken<'a> {
    frame: &'a [u8],
}

struct CcmpTxToken<'a> {
    mac: &'a mut WifiMac,
    bssid: [u8; 6],
    tk: [u8; 16],
    tx_pn: &'a mut u64,
    tx_eth_buf: &'a mut [u8; MAX_ETH_LEN],
    llc_buf: &'a mut [u8; MAX_ETH_LEN],
    tx_80211_buf: &'a mut [u8; DMA_BUF_SIZE],
}

impl RxToken for CcmpRxToken<'_> {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(self.frame)
    }
}

impl TxToken for CcmpTxToken<'_> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let bounded = len.min(self.tx_eth_buf.len());
        let buf = &mut self.tx_eth_buf[..bounded];
        let result = f(buf);
        let seq = self.mac.next_seq();
        let pn = *self.tx_pn;
        *self.tx_pn = self.tx_pn.wrapping_add(1);
        if let Some(frame_len) = ethernet_to_to_ds_ccmp(
            buf,
            self.bssid,
            seq,
            &self.tk,
            pn,
            self.llc_buf,
            self.tx_80211_buf,
        ) {
            let _ = self.mac.tx_raw_80211(&self.tx_80211_buf[..frame_len]);
        }
        result
    }
}

impl Device for CcmpWifiDevice<'_> {
    type RxToken<'a>
        = CcmpRxToken<'a>
    where
        Self: 'a;
    type TxToken<'a>
        = CcmpTxToken<'a>
    where
        Self: 'a;

    fn receive(&mut self, _timestamp: Instant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let len = self.rx_queue.pop_into(self.rx_active_buf)?;
        Some((
            CcmpRxToken {
                frame: &self.rx_active_buf[..len],
            },
            CcmpTxToken {
                mac: &mut *self.mac,
                bssid: self.bssid,
                tk: self.tk,
                tx_pn: &mut *self.tx_pn,
                tx_eth_buf: &mut *self.tx_eth_buf,
                llc_buf: &mut *self.llc_buf,
                tx_80211_buf: &mut *self.tx_80211_buf,
            },
        ))
    }

    fn transmit(&mut self, _timestamp: Instant) -> Option<Self::TxToken<'_>> {
        Some(CcmpTxToken {
            mac: &mut *self.mac,
            bssid: self.bssid,
            tk: self.tk,
            tx_pn: &mut *self.tx_pn,
            tx_eth_buf: &mut *self.tx_eth_buf,
            llc_buf: &mut *self.llc_buf,
            tx_80211_buf: &mut *self.tx_80211_buf,
        })
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = 1514;
        caps.max_burst_size = Some(4);
        caps
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn fw_main() -> ! {
    let target_port = read_host_port();
    run_sta_wpa2(target_port)
}

#[inline(never)]
fn run_sta_wpa2(target_port: u16) -> ! {
    let my_mac = read_efuse_mac();
    let bufs = unsafe { &mut *BUFS.get() };

    let mut mac = WifiMac::init(my_mac, CHANNEL);
    let bssid = associate_rsn(&mut mac, &mut bufs.scratch);
    let ptk = wpa2_4way_handshake(&mut mac, bssid, bufs);
    uart_puts("WPA2:4WAY_OK\n");

    let mut tx_pn = 1u64;
    let mut device = CcmpWifiDevice {
        mac: &mut mac,
        rx_queue: &mut bufs.scratch.rx_queue,
        bssid,
        tk: ptk.tk,
        tx_pn: &mut tx_pn,
        rx_active_buf: &mut bufs.scratch.rx_active_buf,
        tx_eth_buf: &mut bufs.scratch.tx_eth_buf,
        llc_buf: &mut bufs.llc_buf,
        tx_80211_buf: &mut bufs.scratch.tx_80211_buf,
    };

    let config = IfaceConfig::new(HardwareAddress::Ethernet(EthernetAddress(my_mac)));
    let mut iface = Interface::new(config, &mut device, now_instant());
    let mut sockets = SocketSet::new(&mut bufs.sockets[..]);

    let dhcp_handle = sockets.add(dhcpv4::Socket::new());
    let cli_handle = sockets.add(tcp::Socket::new(
        tcp::SocketBuffer::new(&mut bufs.cli_rx[..]),
        tcp::SocketBuffer::new(&mut bufs.cli_tx[..]),
    ));
    let srv_handle = sockets.add(tcp::Socket::new(
        tcp::SocketBuffer::new(&mut bufs.srv_rx[..]),
        tcp::SocketBuffer::new(&mut bufs.srv_tx[..]),
    ));

    let mut dhcp_configured = false;
    let mut cli_state = ClientState::Idle;
    let mut cli_req_sent = 0usize;
    let mut cli_rx_len = 0usize;
    let mut cli_retry_after_ms = 0u64;

    let mut srv_state = ServerState::Listening;
    let mut srv_rx_len = 0usize;
    let mut srv_first_byte_ms: Option<u64> = None;
    let mut srv_tx_sent = 0usize;
    let mut srv_close_start_ms = 0u64;

    loop {
        let mut got_rx = false;
        while let Some(frame) = device.mac.poll_rx_80211() {
            got_rx = true;
            if let Some(MgmtFrame::Deauth { dst, bssid: ap, .. }) = parse_mgmt_frame(frame)
                && ap == bssid
                && dst == my_mac
            {
                device.mac.release_rx_desc();
                fail_deauth();
            }
            if let Some(eth_len) = ccmp_from_ds_to_ethernet(
                frame,
                bssid,
                &device.tk,
                device.llc_buf,
                &mut bufs.scratch.eth_decode_buf,
            ) {
                let _ = device
                    .rx_queue
                    .push(&bufs.scratch.eth_decode_buf[..eth_len]);
            }
            device.mac.release_rx_desc();
        }

        let now = now_instant();
        let now_ms = now.total_millis() as u64;
        iface.poll(now, &mut device, &mut sockets);

        if let Some(event) = sockets.get_mut::<dhcpv4::Socket>(dhcp_handle).poll() {
            match event {
                dhcpv4::Event::Configured(cfg) => {
                    iface.update_ip_addrs(|addrs| {
                        addrs.clear();
                        let _ = addrs.push(IpCidr::Ipv4(cfg.address));
                    });
                    iface.routes_mut().remove_default_ipv4_route();
                    if let Some(router) = cfg.router {
                        let _ = iface.routes_mut().add_default_ipv4_route(router);
                    }
                    if !dhcp_configured {
                        dhcp_configured = true;
                        uart_puts("WPA2:DHCP=");
                        uart_put_ipv4(cfg.address.address().octets());
                        uart_puts("\n");
                    }
                }
                dhcpv4::Event::Deconfigured => {
                    iface.update_ip_addrs(|addrs| addrs.clear());
                    iface.routes_mut().remove_default_ipv4_route();
                    dhcp_configured = false;
                }
            }
        }

        if dhcp_configured {
            // Outbound HTTP client -> 127.0.0.1:<target_port>
            match cli_state {
                ClientState::Idle => {
                    if now_ms >= cli_retry_after_ms {
                        let sock = sockets.get_mut::<tcp::Socket>(cli_handle);
                        if !sock.is_open() {
                            let target =
                                (IpAddress::Ipv4(Ipv4Address::new(127, 0, 0, 1)), target_port);
                            if sock.connect(iface.context(), target, 49152).is_ok() {
                                cli_req_sent = 0;
                                cli_rx_len = 0;
                                cli_state = ClientState::Connecting;
                            } else {
                                cli_retry_after_ms = now_ms + 50;
                            }
                        }
                    }
                }
                ClientState::Connecting => {
                    let sock = sockets.get_mut::<tcp::Socket>(cli_handle);
                    if sock.can_send()
                        && cli_req_sent < HTTP_GET_REQ.len()
                        && let Ok(n) = sock.send_slice(&HTTP_GET_REQ[cli_req_sent..])
                    {
                        cli_req_sent += n;
                    }
                    while sock.can_recv() {
                        match sock.recv_slice(&mut bufs.tmp) {
                            Ok(n) if n > 0 => {
                                let avail = bufs.http_rx_body.len().saturating_sub(cli_rx_len);
                                let copy = n.min(avail);
                                bufs.http_rx_body[cli_rx_len..cli_rx_len + copy]
                                    .copy_from_slice(&bufs.tmp[..copy]);
                                cli_rx_len += copy;
                            }
                            _ => break,
                        }
                    }
                    if cli_rx_len > 0 && !sock.may_recv() {
                        let resp = &bufs.http_rx_body[..cli_rx_len];
                        let body = match find_header_end(resp) {
                            Some(idx) => &resp[idx..],
                            None => resp,
                        };
                        uart_puts("WPA2:HTTP_RX=");
                        uart_put_bytes_sanitized(body);
                        uart_puts("\n");
                        sock.close();
                        cli_state = ClientState::Done;
                    } else if sock.state() == tcp::State::Closed {
                        if cli_rx_len > 0 {
                            let resp = &bufs.http_rx_body[..cli_rx_len];
                            let body = match find_header_end(resp) {
                                Some(idx) => &resp[idx..],
                                None => resp,
                            };
                            uart_puts("WPA2:HTTP_RX=");
                            uart_put_bytes_sanitized(body);
                            uart_puts("\n");
                            cli_state = ClientState::Done;
                        } else {
                            cli_retry_after_ms = now_ms + 50;
                            cli_state = ClientState::Idle;
                        }
                    }
                }
                ClientState::Done => {}
            }

            // Inbound HTTP server on TCP port 80
            let sock = sockets.get_mut::<tcp::Socket>(srv_handle);
            match srv_state {
                ServerState::Listening => {
                    if !sock.is_open() {
                        let _ = sock.listen(80);
                    }
                    if sock.is_active() && (sock.can_recv() || sock.can_send()) {
                        srv_rx_len = 0;
                        srv_first_byte_ms = None;
                        srv_tx_sent = 0;
                        srv_state = ServerState::Reading;
                    }
                }
                ServerState::Reading => {
                    while sock.can_recv() {
                        match sock.recv_slice(&mut bufs.tmp) {
                            Ok(n) if n > 0 => {
                                if srv_first_byte_ms.is_none() {
                                    srv_first_byte_ms = Some(now_ms);
                                }
                                let avail = bufs.http_srv_req.len().saturating_sub(srv_rx_len);
                                let copy = n.min(avail);
                                bufs.http_srv_req[srv_rx_len..srv_rx_len + copy]
                                    .copy_from_slice(&bufs.tmp[..copy]);
                                srv_rx_len += copy;
                            }
                            _ => break,
                        }
                    }
                    let got_headers = find_header_end(&bufs.http_srv_req[..srv_rx_len]).is_some();
                    let timed_out =
                        srv_first_byte_ms.is_some_and(|t| now_ms.saturating_sub(t) >= 50);
                    if got_headers || timed_out {
                        srv_state = ServerState::Sending;
                    } else if sock.state() == tcp::State::Closed {
                        srv_state = ServerState::Listening;
                    }
                }
                ServerState::Sending => {
                    if sock.can_send()
                        && srv_tx_sent < HTTP_RESP.len()
                        && let Ok(n) = sock.send_slice(&HTTP_RESP[srv_tx_sent..])
                    {
                        srv_tx_sent += n;
                    }
                    if srv_tx_sent >= HTTP_RESP.len() {
                        sock.close();
                        srv_close_start_ms = now_ms;
                        srv_state = ServerState::Closing;
                    } else if sock.state() == tcp::State::Closed {
                        srv_state = ServerState::Listening;
                    }
                }
                ServerState::Closing => {
                    let st = sock.state();
                    let drained = sock.send_queue() == 0;
                    let timeout = now_ms.saturating_sub(srv_close_start_ms) >= 200;
                    if st == tcp::State::Closed
                        || st == tcp::State::TimeWait
                        || (drained && timeout)
                    {
                        uart_puts("WPA2:SERVED_HTTP\n");
                        srv_state = ServerState::Done;
                    }
                }
                ServerState::Done => {}
            }

            if cli_state == ClientState::Done && srv_state == ServerState::Done {
                write_result(RESULT_WPA2_OK);
                idle_forever();
            }
        }

        if !got_rx {
            spin_pause(64);
        }
    }
}
