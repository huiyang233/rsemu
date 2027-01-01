#![no_std]
#![no_main]

use esp32c3_wifi_net::{
    ETH_HDR_LEN, ETHERTYPE_IPV4, MgmtFrame, NetScratch, RESULT_SOFTAP_OK, StaticCell,
    WifiEthDevice, WifiMac, build_assoc_resp, build_auth, build_beacon, build_eth_ipv4_udp,
    build_probe_resp, data_to_ethernet, ethernet_to_from_ds, idle_forever, now_instant,
    parse_mgmt_frame, read_efuse_mac, spin_pause, systimer_ms, systimer_us, uart_puts,
    write_result,
};
use smoltcp::iface::{Config as IfaceConfig, Interface, SocketSet, SocketStorage};
use smoltcp::socket::tcp;
use smoltcp::wire::{EthernetAddress, HardwareAddress, IpCidr, Ipv4Address};

const SOFTAP_SSID: &[u8] = b"ESP32-SoftAP";
const CHANNEL: u8 = 1;
const BEACON_INTERVAL_MS: u64 = 100;

const AP_IP: [u8; 4] = [192, 168, 4, 1];
const STA_LEASE_IP: [u8; 4] = [192, 168, 4, 2];
const DHCP_MAGIC: [u8; 4] = [99, 130, 83, 99];
const BROADCAST_MAC: [u8; 6] = [0xFF; 6];

const HTTP_RESP: &[u8] =
    b"HTTP/1.0 200 OK\r\nContent-Type: text/plain\r\n\r\nHello from ESP32-C3 SoftAP!\n";

struct Buffers {
    scratch: NetScratch,
    sockets: [SocketStorage<'static>; 2],
    srv_rx: [u8; 1024],
    srv_tx: [u8; 512],
    http_req: [u8; 512],
    dhcp_payload: [u8; 320],
    dhcp_eth: [u8; 400],
    dhcp_80211: [u8; 512],
    tmp: [u8; 128],
}

impl Buffers {
    const fn new() -> Self {
        Self {
            scratch: NetScratch::new(),
            sockets: [SocketStorage::EMPTY; 2],
            srv_rx: [0u8; 1024],
            srv_tx: [0u8; 512],
            http_req: [0u8; 512],
            dhcp_payload: [0u8; 320],
            dhcp_eth: [0u8; 400],
            dhcp_80211: [0u8; 512],
            tmp: [0u8; 128],
        }
    }
}

static BUFS: StaticCell<Buffers> = StaticCell::new(Buffers::new());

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

fn find_dhcp_option<'a>(opts: &'a [u8], code: u8) -> Option<&'a [u8]> {
    let mut i = 0usize;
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

/// Intercepts DHCPv4 UDP 68->67 Discover/Request frames and replies with Offer/Ack over 802.11 FromDS.
/// Returns `true` if the frame was a DHCPv4 request and has been consumed.
fn maybe_handle_dhcp(
    eth: &[u8],
    mac: &mut WifiMac,
    ap_mac: [u8; 6],
    dhcp_payload: &mut [u8; 320],
    dhcp_eth: &mut [u8; 400],
    dhcp_80211: &mut [u8; 512],
) -> bool {
    if eth.len() < ETH_HDR_LEN + 20 + 8 {
        return false;
    }
    let ethertype = u16::from_be_bytes([eth[12], eth[13]]);
    if ethertype != ETHERTYPE_IPV4 {
        return false;
    }
    let ip = &eth[ETH_HDR_LEN..];
    if (ip[0] >> 4) != 4 || ip[9] != 17 {
        return false;
    }
    let ihl = ((ip[0] & 0x0F) as usize) * 4;
    let total = u16::from_be_bytes([ip[2], ip[3]]) as usize;
    if ihl < 20 || total < ihl + 8 || ip.len() < total {
        return false;
    }
    let l4 = &ip[ihl..total];
    let src_port = u16::from_be_bytes([l4[0], l4[1]]);
    let dst_port = u16::from_be_bytes([l4[2], l4[3]]);
    if src_port != 68 || dst_port != 67 {
        return false;
    }
    let pkt = &l4[8..];
    if pkt.len() < 240 || pkt[0] != 1 || pkt[236..240] != DHCP_MAGIC {
        return false;
    }
    let msg_type = find_dhcp_option(&pkt[240..], 53).and_then(|v| v.first().copied());
    let reply_type = match msg_type {
        Some(1) => 2u8, // Discover -> Offer
        Some(3) => 5u8, // Request -> Ack
        _ => return true,
    };

    let flags = u16::from_be_bytes([pkt[10], pkt[11]]);
    let mut client_mac = [0u8; 6];
    client_mac.copy_from_slice(&pkt[28..34]);
    let src_ip = [ip[12], ip[13], ip[14], ip[15]];

    dhcp_payload.fill(0);
    dhcp_payload[0] = 2; // BOOTREPLY
    dhcp_payload[1] = 1; // Ethernet
    dhcp_payload[2] = 6; // MAC len
    dhcp_payload[4..8].copy_from_slice(&pkt[4..8]); // xid
    dhcp_payload[10..12].copy_from_slice(&flags.to_be_bytes());
    dhcp_payload[16..20].copy_from_slice(&STA_LEASE_IP); // yiaddr
    dhcp_payload[20..24].copy_from_slice(&AP_IP); // siaddr
    dhcp_payload[28..34].copy_from_slice(&client_mac); // chaddr
    dhcp_payload[236..240].copy_from_slice(&DHCP_MAGIC);

    let mut pos = 240usize;
    let opts: &[u8] = &[
        53, 1, reply_type, // DHCP Message Type
        54, 4, AP_IP[0], AP_IP[1], AP_IP[2], AP_IP[3], // Server Identifier
        51, 4, 0x00, 0x01, 0x51, 0x80, // Lease Time: 86400s
        1, 4, 255, 255, 255, 0, // Subnet Mask
        3, 4, AP_IP[0], AP_IP[1], AP_IP[2], AP_IP[3], // Router
        6, 4, AP_IP[0], AP_IP[1], AP_IP[2], AP_IP[3], // DNS
        255, // End
    ];
    dhcp_payload[pos..pos + opts.len()].copy_from_slice(opts);
    pos += opts.len();

    let (dst_mac, dst_ip) = if (flags & 0x8000) != 0 || src_ip == [0, 0, 0, 0] {
        (BROADCAST_MAC, [255, 255, 255, 255])
    } else {
        (client_mac, STA_LEASE_IP)
    };

    if let Some(eth_len) = build_eth_ipv4_udp(
        dhcp_eth,
        dst_mac,
        ap_mac,
        AP_IP,
        dst_ip,
        67,
        68,
        &dhcp_payload[..pos],
    ) {
        let seq = mac.next_seq();
        if let Some(frame_len) = ethernet_to_from_ds(&dhcp_eth[..eth_len], ap_mac, seq, dhcp_80211)
        {
            let _ = mac.tx_raw_80211(&dhcp_80211[..frame_len]);
        }
    }
    true
}

#[unsafe(no_mangle)]
pub extern "C" fn fw_main() -> ! {
    let ap_mac = read_efuse_mac();
    let bufs = unsafe { &mut *BUFS.get() };

    let mut mac = WifiMac::init(ap_mac, CHANNEL);

    let mut device = WifiEthDevice {
        mac: &mut mac,
        rx_queue: &mut bufs.scratch.rx_queue,
        bssid: ap_mac,
        to_ds: false,
        rx_active_buf: &mut bufs.scratch.rx_active_buf,
        tx_eth_buf: &mut bufs.scratch.tx_eth_buf,
        tx_80211_buf: &mut bufs.scratch.tx_80211_buf,
    };

    let config = IfaceConfig::new(HardwareAddress::Ethernet(EthernetAddress(ap_mac)));
    let mut iface = Interface::new(config, &mut device, now_instant());
    iface.update_ip_addrs(|addrs| {
        let _ = addrs.push(IpCidr::new(
            Ipv4Address::new(AP_IP[0], AP_IP[1], AP_IP[2], AP_IP[3]).into(),
            24,
        ));
    });

    let mut sockets = SocketSet::new(&mut bufs.sockets[..]);
    let srv_handle = sockets.add(tcp::Socket::new(
        tcp::SocketBuffer::new(&mut bufs.srv_rx[..]),
        tcp::SocketBuffer::new(&mut bufs.srv_tx[..]),
    ));

    let mut sta_associated = false;
    let mut next_beacon_ms = 0u64;
    let mut srv_state = ServerState::Listening;
    let mut srv_rx_len = 0usize;
    let mut srv_first_byte_ms: Option<u64> = None;
    let mut srv_tx_sent = 0usize;
    let mut srv_close_start_ms = 0u64;

    loop {
        let now_ms = systimer_ms();

        // Broadcast 802.11 Beacon every 100 ms until a STA associates.
        if !sta_associated && now_ms >= next_beacon_ms {
            let seq = device.mac.next_seq();
            if let Some(len) = build_beacon(
                &mut bufs.scratch.mgmt_tx_buf,
                ap_mac,
                systimer_us(),
                CHANNEL,
                SOFTAP_SSID,
                seq,
            ) {
                let _ = device.mac.tx_raw_80211(&bufs.scratch.mgmt_tx_buf[..len]);
            }
            next_beacon_ms = now_ms + BEACON_INTERVAL_MS;
        }

        // Service incoming 802.11 management frames, DHCPv4 requests, and Data frames.
        let mut got_rx = false;
        while let Some(frame) = device.mac.poll_rx_80211() {
            got_rx = true;
            if let Some(mgmt) = parse_mgmt_frame(frame) {
                match mgmt {
                    MgmtFrame::ProbeReq { src, ssid, .. } => {
                        if ssid.is_empty() || ssid == SOFTAP_SSID {
                            let seq = device.mac.next_seq();
                            if let Some(len) = build_probe_resp(
                                &mut bufs.scratch.mgmt_tx_buf,
                                src,
                                ap_mac,
                                systimer_us(),
                                CHANNEL,
                                SOFTAP_SSID,
                                seq,
                            ) {
                                let _ = device.mac.tx_raw_80211(&bufs.scratch.mgmt_tx_buf[..len]);
                            }
                        }
                    }
                    MgmtFrame::Auth {
                        src,
                        bssid,
                        alg,
                        seq: auth_seq,
                        ..
                    } => {
                        if (bssid == ap_mac || bssid == BROADCAST_MAC)
                            && alg == 0
                            && auth_seq == 1
                        {
                            let seq = device.mac.next_seq();
                            if let Some(len) = build_auth(
                                &mut bufs.scratch.mgmt_tx_buf,
                                src,
                                ap_mac,
                                ap_mac,
                                2,
                                0,
                                seq,
                            ) {
                                let _ = device.mac.tx_raw_80211(&bufs.scratch.mgmt_tx_buf[..len]);
                            }
                        }
                    }
                    MgmtFrame::AssocReq {
                        src, bssid, ssid, ..
                    } => {
                        if (bssid == ap_mac || bssid == BROADCAST_MAC)
                            && (ssid.is_empty() || ssid == SOFTAP_SSID)
                        {
                            let seq = device.mac.next_seq();
                            if let Some(len) = build_assoc_resp(
                                &mut bufs.scratch.mgmt_tx_buf,
                                src,
                                ap_mac,
                                ap_mac,
                                0,
                                1,
                                seq,
                            ) {
                                let _ = device.mac.tx_raw_80211(&bufs.scratch.mgmt_tx_buf[..len]);
                            }
                            if !sta_associated {
                                sta_associated = true;
                                uart_puts("SOFTAP:STA_JOINED\n");
                            }
                        }
                    }
                    MgmtFrame::Deauth { bssid, .. }
                        if bssid == ap_mac || bssid == BROADCAST_MAC =>
                    {
                        sta_associated = false;
                        next_beacon_ms = now_ms;
                    }
                    _ => {}
                }
            } else if let Some(meta) =
                data_to_ethernet(frame, &mut bufs.scratch.eth_decode_buf)
                && meta.to_ds
                && meta.bssid == ap_mac
            {
                let eth = &bufs.scratch.eth_decode_buf[..meta.len];
                if !maybe_handle_dhcp(
                    eth,
                    device.mac,
                    ap_mac,
                    &mut bufs.dhcp_payload,
                    &mut bufs.dhcp_eth,
                    &mut bufs.dhcp_80211,
                ) {
                    let _ = device.rx_queue.push(eth);
                }
            }
            device.mac.release_rx_desc();
        }

        let now = now_instant();
        iface.poll(now, &mut device, &mut sockets);

        // HTTP server on TCP port 80 (192.168.4.1:80 via --net-fwd)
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
                            let avail = bufs.http_req.len().saturating_sub(srv_rx_len);
                            let copy = n.min(avail);
                            bufs.http_req[srv_rx_len..srv_rx_len + copy]
                                .copy_from_slice(&bufs.tmp[..copy]);
                            srv_rx_len += copy;
                        }
                        _ => break,
                    }
                }
                let got_headers = find_header_end(&bufs.http_req[..srv_rx_len]).is_some();
                let timed_out = srv_first_byte_ms
                    .is_some_and(|t| now_ms.saturating_sub(t) >= 50);
                if got_headers || timed_out {
                    srv_state = ServerState::Sending;
                } else if sock.state() == tcp::State::Closed {
                    srv_state = ServerState::Listening;
                }
            }
            ServerState::Sending => {
                if sock.can_send() && srv_tx_sent < HTTP_RESP.len() {
                    if let Ok(n) = sock.send_slice(&HTTP_RESP[srv_tx_sent..]) {
                        srv_tx_sent += n;
                    }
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
                    uart_puts("SOFTAP:SERVED_HTTP\n");
                    srv_state = ServerState::Done;
                }
            }
            ServerState::Done => {
                write_result(RESULT_SOFTAP_OK);
                idle_forever();
            }
        }

        if !got_rx {
            spin_pause(64);
        }
    }
}
