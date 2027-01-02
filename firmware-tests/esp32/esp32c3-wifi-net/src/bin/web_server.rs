#![no_std]
#![no_main]

use core::ptr::{read_volatile, write_volatile};

use esp32c3_wifi_net::{
    MgmtFrame, NetScratch, StaticCell, WifiEthDevice, WifiMac, build_assoc_req, build_auth,
    build_probe_req, data_to_ethernet, now_instant, parse_mgmt_frame, read_efuse_mac, spin_pause,
    systimer_ms, uart_put_ipv4, uart_puts,
};
use smoltcp::iface::{Config as IfaceConfig, Interface, SocketHandle, SocketSet, SocketStorage};
use smoltcp::socket::{dhcpv4, tcp};
use smoltcp::wire::{EthernetAddress, HardwareAddress, IpCidr};

const TARGET_SSID: &[u8] = b"rsemu-wifi";
const CHANNEL: u8 = 1;
const RETRY_INTERVAL_MS: u64 = 50;

const GPIO_OUT_REG: usize = 0x6000_4004;
const GPIO_ENABLE_REG: usize = 0x6000_4020;
const LED_BIT: u32 = 1 << 8;

const HTTP_RESP_204: &[u8] = b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n";
const HTTP_RESP_302: &[u8] =
    b"HTTP/1.1 302 Found\r\nLocation: /\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

struct BufWriter<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl<'a> BufWriter<'a> {
    fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn push_bytes(&mut self, data: &[u8]) {
        let avail = self.buf.len().saturating_sub(self.pos);
        let n = data.len().min(avail);
        self.buf[self.pos..self.pos + n].copy_from_slice(&data[..n]);
        self.pos += n;
    }

    fn push_str(&mut self, s: &str) {
        self.push_bytes(s.as_bytes());
    }

    fn push_u64(&mut self, mut v: u64) {
        let mut digits = [0u8; 20];
        let mut i = 0usize;
        if v == 0 {
            self.push_bytes(b"0");
            return;
        }
        while v > 0 {
            digits[i] = b'0' + (v % 10) as u8;
            v /= 10;
            i += 1;
        }
        while i > 0 {
            i -= 1;
            self.push_bytes(&[digits[i]]);
        }
    }

    fn push_ipv4(&mut self, ip: [u8; 4]) {
        for (idx, oct) in ip.iter().enumerate() {
            if idx > 0 {
                self.push_bytes(b".");
            }
            self.push_u64(u64::from(*oct));
        }
    }

    fn len(&self) -> usize {
        self.pos
    }
}

struct Buffers {
    scratch: NetScratch,
    sockets: [SocketStorage<'static>; 4],
    srv_rx: [[u8; 1024]; 2],
    srv_tx: [[u8; 1536]; 2],
    req_buf: [[u8; 512]; 2],
    resp_buf: [[u8; 1536]; 2],
    body_buf: [u8; 1024],
    tmp: [u8; 128],
}

impl Buffers {
    const fn new() -> Self {
        Self {
            scratch: NetScratch::new(),
            sockets: [SocketStorage::EMPTY; 4],
            srv_rx: [[0u8; 1024]; 2],
            srv_tx: [[0u8; 1536]; 2],
            req_buf: [[0u8; 512]; 2],
            resp_buf: [[0u8; 1536]; 2],
            body_buf: [0u8; 1024],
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
enum ConnState {
    Listening,
    Reading,
    Sending,
    Closing,
}

struct ConnSlot {
    handle: SocketHandle,
    state: ConnState,
    rx_len: usize,
    first_byte_ms: Option<u64>,
    tx_len: usize,
    tx_sent: usize,
    close_start_ms: u64,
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

fn request_path(req: &[u8]) -> &[u8] {
    let mut i = 0usize;
    while i < req.len() && req[i] != b' ' {
        i += 1;
    }
    while i < req.len() && req[i] == b' ' {
        i += 1;
    }
    let start = i;
    while i < req.len() && req[i] != b' ' && req[i] != b'\r' && req[i] != b'\n' {
        i += 1;
    }
    &req[start..i]
}

fn gpio8_init() {
    unsafe {
        let en = read_volatile(GPIO_ENABLE_REG as *const u32);
        write_volatile(GPIO_ENABLE_REG as *mut u32, en | LED_BIT);
    }
}

fn gpio8_set(on: bool) {
    unsafe {
        let cur = read_volatile(GPIO_OUT_REG as *const u32);
        let next = if on { cur | LED_BIT } else { cur & !LED_BIT };
        write_volatile(GPIO_OUT_REG as *mut u32, next);
    }
}

fn build_http_response(
    route: &[u8],
    ip: [u8; 4],
    led_on: bool,
    hits: u64,
    uptime_ms: u64,
    body_buf: &mut [u8; 1024],
    resp_buf: &mut [u8; 1536],
) -> usize {
    if route == b"/favicon.ico" {
        let n = HTTP_RESP_204.len();
        resp_buf[..n].copy_from_slice(HTTP_RESP_204);
        return n;
    }
    if route == b"/toggle" {
        let n = HTTP_RESP_302.len();
        resp_buf[..n].copy_from_slice(HTTP_RESP_302);
        return n;
    }
    let (content_type, body_len) = if route == b"/api/status" {
        let mut bw = BufWriter::new(body_buf);
        bw.push_str(r#"{"soc":"esp32c3","ip":""#);
        bw.push_ipv4(ip);
        bw.push_str(r#"","led":"#);
        bw.push_str(if led_on { "true" } else { "false" });
        bw.push_str(r#","hits":"#);
        bw.push_u64(hits);
        bw.push_str(r#","uptime_ms":"#);
        bw.push_u64(uptime_ms);
        bw.push_str("}");
        ("application/json", bw.len())
    } else {
        let mut bw = BufWriter::new(body_buf);
        bw.push_str("<!DOCTYPE html><html><head><meta charset='utf-8'>");
        bw.push_str("<title>ESP32-C3 rsemu</title></head>");
        bw.push_str("<body style='font-family:monospace;padding:24px;background:#0f1522;color:#edf2fa'>");
        bw.push_str("<h2 style='color:#38bdf8'>ESP32-C3 Virtual Wi-Fi Web Server</h2>");
        bw.push_str("<p>IP: ");
        bw.push_ipv4(ip);
        bw.push_str("</p><p>Uptime: ");
        bw.push_u64(uptime_ms);
        bw.push_str(" ms</p><p>Requests: ");
        bw.push_u64(hits);
        bw.push_str("</p><p>LED1 (GPIO8): <b style='color:");
        bw.push_str(if led_on { "#34d399'>ON" } else { "#f87171'>OFF" });
        bw.push_str("</b></p><p><a style='color:#38bdf8' href='/toggle'>Toggle LED1</a>");
        bw.push_str(" | <a style='color:#38bdf8' href='/api/status'>/api/status</a></p>");
        bw.push_str("</body></html>\n");
        ("text/html; charset=utf-8", bw.len())
    };

    let mut rw = BufWriter::new(resp_buf);
    rw.push_str("HTTP/1.1 200 OK\r\nContent-Type: ");
    rw.push_str(content_type);
    rw.push_str("\r\nContent-Length: ");
    rw.push_u64(body_len as u64);
    rw.push_str("\r\nConnection: close\r\n\r\n");
    rw.push_bytes(&body_buf[..body_len]);
    rw.len()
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
    run_web_server()
}

#[inline(never)]
fn run_web_server() -> ! {
    gpio8_init();
    gpio8_set(false);
    let my_mac = read_efuse_mac();
    let bufs = unsafe { &mut *BUFS.get() };

    let mut mac = WifiMac::init(my_mac, CHANNEL);
    let bssid = associate(&mut mac, &mut bufs.scratch);
    uart_puts("WEB:ASSOC_OK\n");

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
    let [rx0, rx1] = &mut bufs.srv_rx;
    let [tx0, tx1] = &mut bufs.srv_tx;
    let h0 = sockets.add(tcp::Socket::new(
        tcp::SocketBuffer::new(&mut rx0[..]),
        tcp::SocketBuffer::new(&mut tx0[..]),
    ));
    let h1 = sockets.add(tcp::Socket::new(
        tcp::SocketBuffer::new(&mut rx1[..]),
        tcp::SocketBuffer::new(&mut tx1[..]),
    ));

    let mut conns = [
        ConnSlot {
            handle: h0,
            state: ConnState::Listening,
            rx_len: 0,
            first_byte_ms: None,
            tx_len: 0,
            tx_sent: 0,
            close_start_ms: 0,
        },
        ConnSlot {
            handle: h1,
            state: ConnState::Listening,
            rx_len: 0,
            first_byte_ms: None,
            tx_len: 0,
            tx_sent: 0,
            close_start_ms: 0,
        },
    ];

    let mut dhcp_configured = false;
    let mut my_ip = [0u8; 4];
    let mut led_on = false;
    let mut hits = 0u64;

    loop {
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
                    my_ip = cfg.address.address().octets();
                    if !dhcp_configured {
                        dhcp_configured = true;
                        uart_puts("WEB:DHCP=");
                        uart_put_ipv4(my_ip);
                        uart_puts("\nWEB:HTTP_READY http://127.0.0.1:18080/\n");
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
            for (idx, slot) in conns.iter_mut().enumerate() {
                let sock = sockets.get_mut::<tcp::Socket>(slot.handle);
                match slot.state {
                    ConnState::Listening => {
                        if !sock.is_open() {
                            let _ = sock.listen(80);
                        }
                        if sock.is_active() && (sock.can_recv() || sock.can_send()) {
                            slot.rx_len = 0;
                            slot.first_byte_ms = None;
                            slot.tx_len = 0;
                            slot.tx_sent = 0;
                            slot.state = ConnState::Reading;
                        }
                    }
                    ConnState::Reading => {
                        while sock.can_recv() {
                            match sock.recv_slice(&mut bufs.tmp) {
                                Ok(n) if n > 0 => {
                                    if slot.first_byte_ms.is_none() {
                                        slot.first_byte_ms = Some(now_ms);
                                    }
                                    let avail = bufs.req_buf[idx].len().saturating_sub(slot.rx_len);
                                    let copy = n.min(avail);
                                    bufs.req_buf[idx][slot.rx_len..slot.rx_len + copy]
                                        .copy_from_slice(&bufs.tmp[..copy]);
                                    slot.rx_len += copy;
                                }
                                _ => break,
                            }
                        }
                        let got_headers =
                            find_header_end(&bufs.req_buf[idx][..slot.rx_len]).is_some();
                        let timed_out = slot
                            .first_byte_ms
                            .is_some_and(|t| now_ms.saturating_sub(t) >= 100);
                        if got_headers || timed_out {
                            let path = request_path(&bufs.req_buf[idx][..slot.rx_len]);
                            if path == b"/toggle" {
                                led_on = !led_on;
                                gpio8_set(led_on);
                                uart_puts(if led_on {
                                    "WEB:LED=ON\n"
                                } else {
                                    "WEB:LED=OFF\n"
                                });
                            }
                            if path != b"/favicon.ico" {
                                hits = hits.saturating_add(1);
                            }
                            slot.tx_len = build_http_response(
                                path,
                                my_ip,
                                led_on,
                                hits,
                                now_ms,
                                &mut bufs.body_buf,
                                &mut bufs.resp_buf[idx],
                            );
                            slot.tx_sent = 0;
                            slot.state = ConnState::Sending;
                        } else if sock.state() == tcp::State::Closed {
                            slot.state = ConnState::Listening;
                        }
                    }
                    ConnState::Sending => {
                        if sock.can_send() && slot.tx_sent < slot.tx_len {
                            if let Ok(n) =
                                sock.send_slice(&bufs.resp_buf[idx][slot.tx_sent..slot.tx_len])
                            {
                                slot.tx_sent += n;
                            }
                        }
                        if slot.tx_sent >= slot.tx_len {
                            sock.close();
                            slot.close_start_ms = now_ms;
                            slot.state = ConnState::Closing;
                        } else if sock.state() == tcp::State::Closed {
                            slot.state = ConnState::Listening;
                        }
                    }
                    ConnState::Closing => {
                        let st = sock.state();
                        if st == tcp::State::Closed
                            || st == tcp::State::TimeWait
                            || (sock.send_queue() == 0
                                && now_ms.saturating_sub(slot.close_start_ms) >= 100)
                        {
                            sock.abort();
                            slot.state = ConnState::Listening;
                        }
                    }
                }
            }
        }

        if !got_rx {
            spin_pause(64);
        }
    }
}
