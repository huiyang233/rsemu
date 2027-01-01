#![no_std]
#![no_main]

use esp32c3_wifi_net::{
    MgmtFrame, NetScratch, RESULT_STA_OK, StaticCell, WifiEthDevice, WifiMac, build_assoc_req,
    build_auth, build_probe_req, data_to_ethernet, idle_forever, now_instant, parse_mgmt_frame,
    read_efuse_mac, read_host_port, spin_pause, systimer_ms, uart_put_bytes_sanitized,
    uart_put_ipv4, uart_puts, write_result,
};
use smoltcp::iface::{Config as IfaceConfig, Interface, SocketSet, SocketStorage};
use smoltcp::socket::{dhcpv4, tcp};
use smoltcp::wire::{EthernetAddress, HardwareAddress, IpAddress, IpCidr, Ipv4Address};

const TARGET_SSID: &[u8] = b"rsemu-wifi";
const CHANNEL: u8 = 1;
const RETRY_INTERVAL_MS: u64 = 50;

const HTTP_GET_REQ: &[u8] = b"GET / HTTP/1.0\r\nHost: localhost\r\n\r\n";
const HTTP_RESP: &[u8] =
    b"HTTP/1.0 200 OK\r\nContent-Type: text/plain\r\n\r\nHello from ESP32-C3 STA!\n";

struct Buffers {
    scratch: NetScratch,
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

fn associate(mac: &mut WifiMac, scratch: &mut NetScratch) -> [u8; 6] {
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
                AssocState::Associating => build_assoc_req(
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
                    )
                    | (
                        AssocState::Probing,
                        MgmtFrame::Beacon {
                            bssid: ap, ssid, ..
                        },
                    ) if ssid == TARGET_SSID => {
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

#[unsafe(no_mangle)]
pub extern "C" fn fw_main() -> ! {
    let target_port = read_host_port();
    run_sta(target_port)
}

#[inline(never)]
fn run_sta(target_port: u16) -> ! {
    let my_mac = read_efuse_mac();
    let bufs = unsafe { &mut *BUFS.get() };

    let mut mac = WifiMac::init(my_mac, CHANNEL);
    let bssid = associate(&mut mac, &mut bufs.scratch);
    uart_puts("STA:ASSOC_OK\n");

    let mut device = WifiEthDevice {
        mac: &mut mac,
        rx_queue: &mut bufs.scratch.rx_queue,
        bssid,
        to_ds: true,
        rx_active_buf: &mut bufs.scratch.rx_active_buf,
        tx_eth_buf: &mut bufs.scratch.tx_eth_buf,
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
        // Drain incoming 802.11 frames into the Ethernet RX queue.
        let mut got_rx = false;
        while let Some(frame) = device.mac.poll_rx_80211() {
            got_rx = true;
            if let Some(meta) = data_to_ethernet(frame, &mut bufs.scratch.eth_decode_buf)
                && meta.from_ds
                && meta.bssid == bssid
            {
                let _ = device
                    .rx_queue
                    .push(&bufs.scratch.eth_decode_buf[..meta.len]);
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
                        uart_puts("STA:DHCP=");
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
                            let target = (IpAddress::Ipv4(Ipv4Address::new(127, 0, 0, 1)), target_port);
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
                    if sock.can_send() && cli_req_sent < HTTP_GET_REQ.len() {
                        if let Ok(n) = sock.send_slice(&HTTP_GET_REQ[cli_req_sent..]) {
                            cli_req_sent += n;
                        }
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
                        uart_puts("STA:HTTP_RX=");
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
                            uart_puts("STA:HTTP_RX=");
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

            // Inbound HTTP server on TCP port 80 (via --net-fwd)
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
                        uart_puts("STA:SERVED_HTTP\n");
                        srv_state = ServerState::Done;
                    }
                }
                ServerState::Done => {}
            }

            if cli_state == ClientState::Done && srv_state == ServerState::Done {
                write_result(RESULT_STA_OK);
                idle_forever();
            }
        }

        if !got_rx {
            spin_pause(64);
        }
    }
}
