use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::time::{Duration, Instant as WallInstant};

use rsemu_core::{SimTimePs, WifiMedium};
use rsemu_net::crypto::{
    self, ETHERTYPE_EAPOL, PBKDF2_DEFAULT_ITERATIONS, RSN_IE_WPA2_CCMP, RSN_IE_WPA2_CCMP_TLV,
};
use rsemu_net::ieee80211::{
    self, ETH_HDR_LEN, ParsedMgmtFrame, build_assoc_req, build_assoc_req_rsn, build_assoc_resp,
    build_auth, build_beacon, build_eth_ipv4_icmp, build_eth_ipv4_udp, build_probe_req,
    data_to_ethernet, data_to_ethernet_ccmp, ethernet_to_to_ds, ethernet_to_to_ds_ccmp,
};
use rsemu_net::virtual_ap::BEACON_INTERVAL_PS;
use rsemu_net::{ApProfile, NetProto, PortForward, VirtualWifiMedium, WifiConfig, WifiSecurity};
use smoltcp::iface::{Config as IfaceConfig, Interface, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::{dhcpv4, tcp};
use smoltcp::time::Instant;
use smoltcp::wire::{EthernetAddress, HardwareAddress, IpAddress, IpCidr, Ipv4Address};

const STA_MAC: [u8; 6] = [0x02, 0xAA, 0xBB, 0xCC, 0xDD, 0x01];
const AP_BSSID: [u8; 6] = [0x02, 0x52, 0x53, 0x45, 0x4D, 0x55];
const AP_SSID: &str = "rsemu-wifi";
const AP_CH: u8 = 1;

struct TestEthDevice {
    rx: VecDeque<Vec<u8>>,
    tx: VecDeque<Vec<u8>>,
}

impl TestEthDevice {
    fn new() -> Self {
        Self {
            rx: VecDeque::new(),
            tx: VecDeque::new(),
        }
    }
}

struct TestRx(Vec<u8>);
impl RxToken for TestRx {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(&self.0)
    }
}

struct TestTx<'a>(&'a mut VecDeque<Vec<u8>>);
impl<'a> TxToken for TestTx<'a> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut buf = vec![0u8; len];
        let r = f(&mut buf);
        self.0.push_back(buf);
        r
    }
}

impl Device for TestEthDevice {
    type RxToken<'a>
        = TestRx
    where
        Self: 'a;
    type TxToken<'a>
        = TestTx<'a>
    where
        Self: 'a;

    fn receive(&mut self, _ts: Instant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let frame = self.rx.pop_front()?;
        Some((TestRx(frame), TestTx(&mut self.tx)))
    }

    fn transmit(&mut self, _ts: Instant) -> Option<Self::TxToken<'_>> {
        Some(TestTx(&mut self.tx))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = 1514;
        caps
    }
}

fn associate_sta(medium: &mut VirtualWifiMedium, now_ps: SimTimePs) {
    medium.tx_frame(AP_CH, &build_auth(AP_BSSID, STA_MAC, AP_BSSID, 1, 0, 1));
    let auth_resp = medium.poll_rx(now_ps).expect("expected Auth response");
    match ieee80211::parse_mgmt_frame(&auth_resp.data) {
        Some(ParsedMgmtFrame::Auth {
            seq: 2, status: 0, ..
        }) => {}
        other => panic!("unexpected auth resp: {other:?}"),
    }

    medium.tx_frame(
        AP_CH,
        &build_assoc_req(AP_BSSID, STA_MAC, AP_BSSID, AP_SSID, 2),
    );
    let assoc_resp = medium.poll_rx(now_ps).expect("expected Assoc response");
    match ieee80211::parse_mgmt_frame(&assoc_resp.data) {
        Some(ParsedMgmtFrame::AssocResp {
            status: 0, aid: 1, ..
        }) => {}
        other => panic!("unexpected assoc resp: {other:?}"),
    }
    assert!(medium.sta_associated());
}

fn pump_pair(
    medium: &mut VirtualWifiMedium,
    sta_iface: &mut Interface,
    sta_dev: &mut TestEthDevice,
    sta_sockets: &mut SocketSet<'_>,
    now_ps: SimTimePs,
) {
    let ts = Instant::from_micros((now_ps / 1_000_000) as i64);
    sta_iface.poll(ts, sta_dev, sta_sockets);
    while let Some(eth) = sta_dev.tx.pop_front() {
        let frame = ethernet_to_to_ds(&eth, AP_BSSID, 1).expect("eth->ToDS");
        medium.tx_frame(AP_CH, &frame);
    }
    while let Some(rx) = medium.poll_rx(now_ps) {
        if let Some(eth_data) = data_to_ethernet(&rx.data) {
            sta_dev.rx.push_back(eth_data.eth);
        }
    }
    sta_iface.poll(ts, sta_dev, sta_sockets);
}

fn new_sta_stack() -> (Interface, TestEthDevice, SocketSet<'static>) {
    let mut dev = TestEthDevice::new();
    let cfg = IfaceConfig::new(HardwareAddress::Ethernet(EthernetAddress(STA_MAC)));
    let iface = Interface::new(cfg, &mut dev, Instant::from_micros(0));
    let sockets = SocketSet::new(vec![]);
    (iface, dev, sockets)
}

fn acquire_dhcp(
    medium: &mut VirtualWifiMedium,
    sta_iface: &mut Interface,
    sta_dev: &mut TestEthDevice,
    sta_sockets: &mut SocketSet<'static>,
    now_ps: &mut SimTimePs,
) -> Ipv4Address {
    let dhcp_h = sta_sockets.add(dhcpv4::Socket::new());
    for _ in 0..50 {
        pump_pair(medium, sta_iface, sta_dev, sta_sockets, *now_ps);
        if let Some(dhcpv4::Event::Configured(cfg)) =
            sta_sockets.get_mut::<dhcpv4::Socket>(dhcp_h).poll()
        {
            let ip = cfg.address.address();
            sta_iface.update_ip_addrs(|addrs| {
                addrs.clear();
                let _ = addrs.push(IpCidr::new(IpAddress::Ipv4(ip), cfg.address.prefix_len()));
            });
            if let Some(router) = cfg.router {
                let _ = sta_iface.routes_mut().add_default_ipv4_route(router);
            }
            sta_sockets.remove(dhcp_h);
            return ip;
        }
        *now_ps += 10_000_000_000; // 10 ms
    }
    panic!("DHCPv4 lease timed out");
}

#[test]
fn virtual_ap_beacon_probe_auth_assoc() {
    let mut medium = VirtualWifiMedium::new(WifiConfig::default()).expect("create medium");

    // First poll at t=0 emits initial beacon.
    let b1 = medium.poll_rx(0).expect("initial beacon");
    assert_eq!(b1.channel, AP_CH);
    match ieee80211::parse_mgmt_frame(&b1.data) {
        Some(ParsedMgmtFrame::Beacon {
            bssid,
            ssid,
            channel,
        }) => {
            assert_eq!(bssid, AP_BSSID);
            assert_eq!(ssid, AP_SSID);
            assert_eq!(channel, Some(AP_CH));
        }
        other => panic!("expected Beacon, got {other:?}"),
    }

    // No beacon before 102.4 ms.
    assert!(medium.poll_rx(BEACON_INTERVAL_PS - 1).is_none());

    // Beacon emitted at 102.4 ms.
    let b2 = medium
        .poll_rx(BEACON_INTERVAL_PS)
        .expect("second beacon at 102.4ms");
    assert!(matches!(
        ieee80211::parse_mgmt_frame(&b2.data),
        Some(ParsedMgmtFrame::Beacon { .. })
    ));

    // Probe request matching SSID and wildcard.
    medium.tx_frame(AP_CH, &build_probe_req(STA_MAC, AP_SSID, 10));
    let pr1 = medium.poll_rx(BEACON_INTERVAL_PS).expect("probe resp 1");
    assert!(matches!(
        ieee80211::parse_mgmt_frame(&pr1.data),
        Some(ParsedMgmtFrame::ProbeResp { ref ssid, .. }) if ssid == AP_SSID
    ));

    medium.tx_frame(AP_CH, &build_probe_req(STA_MAC, "", 11));
    let pr2 = medium.poll_rx(BEACON_INTERVAL_PS).expect("probe resp 2");
    assert!(matches!(
        ieee80211::parse_mgmt_frame(&pr2.data),
        Some(ParsedMgmtFrame::ProbeResp { .. })
    ));

    // Non-matching SSID is ignored.
    medium.tx_frame(AP_CH, &build_probe_req(STA_MAC, "other-net", 12));
    assert!(medium.poll_rx(BEACON_INTERVAL_PS).is_none());

    // Open Auth + Assoc.
    associate_sta(&mut medium, BEACON_INTERVAL_PS);
    assert!(medium.sta_associated());
}

#[test]
fn sta_dhcpv4_handshake_and_dns_override() {
    let mut dns_overrides = HashMap::new();
    dns_overrides.insert("api.local.test".to_string(), Ipv4Addr::new(10, 20, 30, 40));
    let cfg = WifiConfig {
        dns_overrides,
        ..Default::default()
    };
    let mut medium = VirtualWifiMedium::new(cfg).expect("create medium");
    let mut now_ps = 1_000_000_000u64;
    // Consume initial beacon
    let _ = medium.poll_rx(now_ps);
    associate_sta(&mut medium, now_ps);

    let (mut sta_iface, mut sta_dev, mut sta_sockets) = new_sta_stack();
    let ip = acquire_dhcp(
        &mut medium,
        &mut sta_iface,
        &mut sta_dev,
        &mut sta_sockets,
        &mut now_ps,
    );
    assert_eq!(ip, Ipv4Address::new(10, 10, 0, 2));
    assert_eq!(medium.mcu_ip(), Some(Ipv4Addr::new(10, 10, 0, 2)));
    assert_eq!(medium.gateway_ip(), Ipv4Addr::new(10, 10, 0, 1));

    // Query DNS override for api.local.test
    let mut dns_q = vec![
        0x12, 0x34, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];
    for label in ["api", "local", "test"] {
        dns_q.push(label.len() as u8);
        dns_q.extend_from_slice(label.as_bytes());
    }
    dns_q.extend_from_slice(&[0x00, 0x00, 0x01, 0x00, 0x01]);
    let eth = build_eth_ipv4_udp(
        [0x02, 0x52, 0x53, 0x45, 0x4D, 0x01],
        STA_MAC,
        [10, 10, 0, 2],
        [10, 10, 0, 1],
        55555,
        53,
        &dns_q,
    );
    let tx80211 = ethernet_to_to_ds(&eth, AP_BSSID, 5).expect("eth->ToDS");
    medium.tx_frame(AP_CH, &tx80211);

    let mut found_ip = None;
    for _ in 0..10 {
        if let Some(rx) = medium.poll_rx(now_ps)
            && let Some(eth_in) = data_to_ethernet(&rx.data)
            && eth_in.eth.len() >= 14 + 20 + 8 + 12 + 4
        {
            let tail = &eth_in.eth[eth_in.eth.len() - 4..];
            found_ip = Some(Ipv4Addr::new(tail[0], tail[1], tail[2], tail[3]));
            break;
        }
    }
    assert_eq!(found_ip, Some(Ipv4Addr::new(10, 20, 30, 40)));
}

#[test]
fn outbound_tcp_nat_to_local_server() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind echo server");
    let server_port = listener.local_addr().expect("local addr").port();
    let server_thread = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut req = [0u8; 128];
        let n = stream.read(&mut req).expect("read");
        assert_eq!(&req[..n], b"GET /hello HTTP/1.0\r\n\r\n");
        stream
            .write_all(b"HTTP/1.0 200 OK\r\n\r\nhi-from-host")
            .expect("write");
    });

    let mut medium = VirtualWifiMedium::new(WifiConfig::default()).expect("create medium");
    let mut now_ps = 1_000_000_000u64;
    let _ = medium.poll_rx(now_ps);
    associate_sta(&mut medium, now_ps);

    let (mut sta_iface, mut sta_dev, mut sta_sockets) = new_sta_stack();
    let _ip = acquire_dhcp(
        &mut medium,
        &mut sta_iface,
        &mut sta_dev,
        &mut sta_sockets,
        &mut now_ps,
    );

    let rx_buf = tcp::SocketBuffer::new(vec![0u8; 4096]);
    let tx_buf = tcp::SocketBuffer::new(vec![0u8; 4096]);
    let mut client = tcp::Socket::new(rx_buf, tx_buf);
    client.set_ack_delay(None);
    client
        .connect(
            sta_iface.context(),
            (Ipv4Address::new(127, 0, 0, 1), server_port),
            49152,
        )
        .expect("tcp connect");
    let client_h = sta_sockets.add(client);

    let mut sent = false;
    let mut received = Vec::new();
    let deadline = WallInstant::now() + Duration::from_secs(5);
    while WallInstant::now() < deadline {
        pump_pair(
            &mut medium,
            &mut sta_iface,
            &mut sta_dev,
            &mut sta_sockets,
            now_ps,
        );
        let sock = sta_sockets.get_mut::<tcp::Socket>(client_h);
        if !sent && sock.can_send() {
            sock.send_slice(b"GET /hello HTTP/1.0\r\n\r\n")
                .expect("send");
            sent = true;
        }
        if sock.can_recv() {
            let mut tmp = [0u8; 256];
            let n = sock.recv_slice(&mut tmp).expect("recv");
            received.extend_from_slice(&tmp[..n]);
            if received.ends_with(b"hi-from-host") {
                break;
            }
        }
        now_ps += 2_000_000_000; // 2 ms virtual time
        std::thread::sleep(Duration::from_millis(2));
    }

    assert_eq!(received, b"HTTP/1.0 200 OK\r\n\r\nhi-from-host");
    server_thread.join().expect("server thread");
}

#[test]
fn inbound_tcp_port_forward_bidirectional_echo() {
    let cfg = WifiConfig {
        port_forwards: vec![PortForward {
            host_port: 0,
            mcu_port: 80,
        }],
        ..Default::default()
    };
    let mut medium = VirtualWifiMedium::new(cfg).expect("create medium");
    let fwd_port = medium.local_forward_ports()[0];
    let mut now_ps = 1_000_000_000u64;
    let _ = medium.poll_rx(now_ps);
    associate_sta(&mut medium, now_ps);

    let (mut sta_iface, mut sta_dev, mut sta_sockets) = new_sta_stack();
    let _ip = acquire_dhcp(
        &mut medium,
        &mut sta_iface,
        &mut sta_dev,
        &mut sta_sockets,
        &mut now_ps,
    );

    let rx_buf = tcp::SocketBuffer::new(vec![0u8; 4096]);
    let tx_buf = tcp::SocketBuffer::new(vec![0u8; 4096]);
    let mut mcu_server = tcp::Socket::new(rx_buf, tx_buf);
    mcu_server.set_ack_delay(None);
    mcu_server.listen(80).expect("mcu listen 80");
    let server_h = sta_sockets.add(mcu_server);

    let host_thread = std::thread::spawn(move || {
        let mut stream = TcpStream::connect(("127.0.0.1", fwd_port)).expect("host connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        stream.write_all(b"ping-mcu-80").expect("host write");
        let mut resp = [0u8; 64];
        let n = stream.read(&mut resp).expect("host read");
        resp[..n].to_vec()
    });

    let mut echoed = false;
    let deadline = WallInstant::now() + Duration::from_secs(5);
    while WallInstant::now() < deadline && !host_thread.is_finished() {
        pump_pair(
            &mut medium,
            &mut sta_iface,
            &mut sta_dev,
            &mut sta_sockets,
            now_ps,
        );
        let sock = sta_sockets.get_mut::<tcp::Socket>(server_h);
        if !echoed && sock.can_recv() {
            let mut tmp = [0u8; 64];
            let n = sock.recv_slice(&mut tmp).expect("mcu recv");
            if n > 0 {
                let mut reply = b"echo:".to_vec();
                reply.extend_from_slice(&tmp[..n]);
                sock.send_slice(&reply).expect("mcu send");
                echoed = true;
            }
        }
        now_ps += 2_000_000_000;
        std::thread::sleep(Duration::from_millis(2));
    }

    let host_resp = host_thread.join().expect("host thread");
    assert_eq!(host_resp, b"echo:ping-mcu-80");
}

#[test]
fn softap_virtual_sta_auto_associates() {
    let softap_bssid = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
    let vsta_mac = [0x02, 0x52, 0x53, 0x45, 0x4D, 0x56];
    let cfg = WifiConfig {
        ap_ssid: None,
        join_mcu_softap: true,
        sta_mac: vsta_mac,
        ..Default::default()
    };
    let mut medium = VirtualWifiMedium::new(cfg).expect("create softap sta medium");
    assert!(!medium.softap_associated());

    // Emit fake MCU SoftAP Beacon on channel 6.
    let beacon = build_beacon(softap_bssid, 0, 6, "esp32-softap", 1);
    medium.tx_frame(6, &beacon);

    // Virtual STA should auto-send Open Auth seq 1.
    let auth_req = medium.poll_rx(1_000_000).expect("auto auth req");
    assert_eq!(auth_req.channel, 6);
    assert!(matches!(
        ieee80211::parse_mgmt_frame(&auth_req.data),
        Some(ParsedMgmtFrame::Auth {
            src,
            bssid,
            alg: 0,
            seq: 1,
            ..
        }) if src == vsta_mac && bssid == softap_bssid
    ));

    // Respond with Open Auth seq 2 status 0.
    medium.tx_frame(
        6,
        &build_auth(vsta_mac, softap_bssid, softap_bssid, 2, 0, 2),
    );
    let assoc_req = medium.poll_rx(2_000_000).expect("auto assoc req");
    assert!(matches!(
        ieee80211::parse_mgmt_frame(&assoc_req.data),
        Some(ParsedMgmtFrame::AssocReq {
            src,
            bssid,
            ref ssid,
            ..
        }) if src == vsta_mac && bssid == softap_bssid && ssid == "esp32-softap"
    ));

    // Respond with AssocResp status 0 AID 1.
    medium.tx_frame(
        6,
        &build_assoc_resp(vsta_mac, softap_bssid, softap_bssid, 0, 1, 3),
    );
    let _ = medium.poll_rx(3_000_000);
    assert!(medium.softap_associated());
}

#[test]
fn pcap_writer_records_80211_header_and_frames() {
    let path = std::env::temp_dir().join(format!("rsemu_net_test_{}.pcap", std::process::id()));
    let cfg = WifiConfig {
        pcap_path: Some(path.clone()),
        ..Default::default()
    };
    {
        let mut medium = VirtualWifiMedium::new(cfg).expect("create medium with pcap");
        let _ = medium.poll_rx(5_000_000_000);
        medium.tx_frame(AP_CH, &build_probe_req(STA_MAC, AP_SSID, 1));
    }
    let bytes = std::fs::read(&path).expect("read pcap");
    let _ = std::fs::remove_file(&path);
    assert!(bytes.len() > 24 + 16);
    assert_eq!(&bytes[0..4], &0xA1B2_C3D4u32.to_le_bytes());
    assert_eq!(&bytes[20..24], &105u32.to_le_bytes()); // DLT_IEEE802_11
}

fn hex_to_bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("hex"))
        .collect()
}

fn wrap_eapol_to_ds(bssid: [u8; 6], src: [u8; 6], eapol: &[u8], seq: u16) -> Vec<u8> {
    let mut eth = Vec::with_capacity(ETH_HDR_LEN + eapol.len());
    eth.extend_from_slice(&bssid);
    eth.extend_from_slice(&src);
    eth.extend_from_slice(&ETHERTYPE_EAPOL.to_be_bytes());
    eth.extend_from_slice(eapol);
    ethernet_to_to_ds(&eth, bssid, seq).expect("eapol->ToDS")
}

#[test]
fn crypto_pbkdf2_aes_wrap_and_ccmp_roundtrip() {
    // RFC 6070 PBKDF2-HMAC-SHA1 (4096 iterations) extended to 32 bytes
    let dk = crypto::pbkdf2_hmac_sha1(b"password", b"salt", 4096);
    assert_eq!(
        dk.to_vec(),
        hex_to_bytes("4b007901b765489abead49d926f721d065a429c12e463f6c4cd79401085b03db")
    );
    // IEEE 802.11i sample passphrase/SSID
    let pmk = crypto::pbkdf2_hmac_sha1(b"passphrase", b"IEEE", PBKDF2_DEFAULT_ITERATIONS);
    assert_eq!(
        pmk.to_vec(),
        hex_to_bytes("ad51c901638a8d19f4f5a7f255f2b342ac94b420c417db7aaa7d0acd7d9744b1")
    );

    // RFC 3394 Section 4.1: Wrap 128 bits of Key Data with a 128-bit KEK
    let kek: [u8; 16] = hex_to_bytes("000102030405060708090a0b0c0d0e0f")
        .try_into()
        .expect("kek");
    let key_data = hex_to_bytes("00112233445566778899aabbccddeeff");
    let wrapped = crypto::aes_key_wrap(&kek, &key_data);
    assert_eq!(
        wrapped,
        hex_to_bytes("1fa68b0a8112b447aef34bd8fb5a7b829d3e862371d2cfe5")
    );
    assert_eq!(crypto::aes_key_unwrap(&kek, &wrapped), Some(key_data));
    let mut bad_wrap = wrapped.clone();
    bad_wrap[0] ^= 0x01;
    assert_eq!(crypto::aes_key_unwrap(&kek, &bad_wrap), None);

    // IEEE 802.11 CCMP roundtrip + tamper rejection
    let tk: [u8; 16] = [0x42; 16];
    let mut hdr24 = [0u8; 24];
    hdr24[0] = 0x08; // Data
    hdr24[1] = 0x41; // ToDS | Protected
    hdr24[4..10].copy_from_slice(&AP_BSSID);
    hdr24[10..16].copy_from_slice(&STA_MAC);
    hdr24[16..22].copy_from_slice(&[0x02, 0x52, 0x53, 0x45, 0x4D, 0x01]);
    hdr24[22..24].copy_from_slice(&(7u16 << 4).to_le_bytes());
    let plain = b"hello-ccmp-wpa2-aes-128-ccm-payload!";
    let ccmp = crypto::ccmp_encrypt(&tk, &hdr24, 0x0102_0304_0506, plain);
    assert_eq!(ccmp[3], 0x20); // ExtIV bit
    assert_eq!(
        crypto::ccmp_decrypt(&tk, &hdr24, &ccmp),
        Some((0x0102_0304_0506, plain.to_vec()))
    );
    // Tamper ciphertext byte
    let mut bad_ct = ccmp.clone();
    bad_ct[10] ^= 0x80;
    assert_eq!(crypto::ccmp_decrypt(&tk, &hdr24, &bad_ct), None);
    // Tamper MIC byte
    let mut bad_mic = ccmp.clone();
    let last = bad_mic.len() - 1;
    bad_mic[last] ^= 0x01;
    assert_eq!(crypto::ccmp_decrypt(&tk, &hdr24, &bad_mic), None);
}

#[test]
fn wpa2_psk_4way_handshake_and_ccmp_dhcp() {
    let password = "supersecret-password";
    let cfg = WifiConfig {
        ap_password: Some(password.to_string()),
        ..Default::default()
    };
    let mut medium = VirtualWifiMedium::new(cfg).expect("create wpa2 medium");
    let mut now_ps = 1_000_000_000u64;

    // Initial beacon advertises RSN IE + Privacy bit.
    let beacon = medium.poll_rx(now_ps).expect("beacon");
    assert!(ieee80211::frame_has_rsn_ie(&beacon.data));
    assert!(ieee80211::frame_has_privacy(&beacon.data));

    // Open Auth + Assoc with RSN IE.
    medium.tx_frame(AP_CH, &build_auth(AP_BSSID, STA_MAC, AP_BSSID, 1, 0, 1));
    let auth_resp = medium.poll_rx(now_ps).expect("auth resp");
    assert!(matches!(
        ieee80211::parse_mgmt_frame(&auth_resp.data),
        Some(ParsedMgmtFrame::Auth {
            seq: 2,
            status: 0,
            ..
        })
    ));

    medium.tx_frame(
        AP_CH,
        &build_assoc_req_rsn(
            AP_BSSID,
            STA_MAC,
            AP_BSSID,
            AP_SSID,
            2,
            Some(&RSN_IE_WPA2_CCMP),
        ),
    );
    let assoc_resp = medium.poll_rx(now_ps).expect("assoc resp");
    assert!(matches!(
        ieee80211::parse_mgmt_frame(&assoc_resp.data),
        Some(ParsedMgmtFrame::AssocResp {
            status: 0,
            aid: 1,
            ..
        })
    ));
    assert!(medium.sta_associated());
    assert!(!medium.wpa2_authenticated());

    // Receive M1 (unencrypted FromDS EAPOL-Key).
    let m1_rx = medium.poll_rx(now_ps).expect("EAPOL M1");
    let m1_eth = data_to_ethernet(&m1_rx.data).expect("m1 eth");
    assert_eq!(
        u16::from_be_bytes([m1_eth.eth[12], m1_eth.eth[13]]),
        ETHERTYPE_EAPOL
    );
    let m1 = crypto::parse_eapol_key(&m1_eth.eth[ETH_HDR_LEN..]).expect("parse M1");

    // Derive PTK & send M2.
    let pmk = crypto::pbkdf2_hmac_sha1(
        password.as_bytes(),
        AP_SSID.as_bytes(),
        PBKDF2_DEFAULT_ITERATIONS,
    );
    let snonce = [0x33u8; 32];
    let ptk = crypto::derive_ptk(&pmk, &AP_BSSID, &STA_MAC, &m1.nonce, &snonce);
    let m2 = crypto::build_eapol_m2(&ptk.kck, &snonce, m1.replay_counter, &RSN_IE_WPA2_CCMP_TLV);
    medium.tx_frame(AP_CH, &wrap_eapol_to_ds(AP_BSSID, STA_MAC, &m2, 3));

    // Receive M3, verify MIC, unwrap GTK Key Data.
    let m3_rx = medium.poll_rx(now_ps).expect("EAPOL M3");
    let m3_eth = data_to_ethernet(&m3_rx.data).expect("m3 eth");
    let m3_raw = &m3_eth.eth[ETH_HDR_LEN..];
    assert!(crypto::verify_eapol_mic(&ptk.kck, m3_raw));
    let m3 = crypto::parse_eapol_key(m3_raw).expect("parse M3");
    let unwrapped = crypto::aes_key_unwrap(&ptk.kek, &m3.key_data).expect("unwrap M3 GTK");
    assert!(unwrapped.starts_with(&RSN_IE_WPA2_CCMP_TLV));

    // Send M4 -> handshake complete.
    let m4 = crypto::build_eapol_m4(&ptk.kck, m3.replay_counter);
    medium.tx_frame(AP_CH, &wrap_eapol_to_ds(AP_BSSID, STA_MAC, &m4, 4));
    assert!(medium.wpa2_authenticated());

    // Unencrypted IP data must be rejected.
    let plain_icmp = build_eth_ipv4_icmp(
        [0x02, 0x52, 0x53, 0x45, 0x4D, 0x01],
        STA_MAC,
        [10, 10, 0, 2],
        [10, 10, 0, 1],
        &[8, 0, 0, 0, 0, 1, 0, 1],
    );
    medium.tx_frame(
        AP_CH,
        &ethernet_to_to_ds(&plain_icmp, AP_BSSID, 5).expect("eth->ToDS"),
    );
    assert!(medium.poll_rx(now_ps).is_none());

    // Run full DHCPv4 over CCMP-encrypted 802.11 frames.
    let (mut sta_iface, mut sta_dev, mut sta_sockets) = new_sta_stack();
    let dhcp_h = sta_sockets.add(dhcpv4::Socket::new());
    let mut tx_pn = 1u64;
    let mut leased = None;
    for _ in 0..50 {
        let ts = Instant::from_micros((now_ps / 1_000_000) as i64);
        sta_iface.poll(ts, &mut sta_dev, &mut sta_sockets);
        while let Some(eth) = sta_dev.tx.pop_front() {
            let enc =
                ethernet_to_to_ds_ccmp(&eth, AP_BSSID, (tx_pn & 0xFFF) as u16, &ptk.tk, tx_pn)
                    .expect("ccmp->ToDS");
            tx_pn += 1;
            medium.tx_frame(AP_CH, &enc);
        }
        while let Some(rx) = medium.poll_rx(now_ps) {
            if ieee80211::is_data_protected(&rx.data)
                && let Some(eth_data) = data_to_ethernet_ccmp(&rx.data, Some(&ptk.tk))
            {
                sta_dev.rx.push_back(eth_data.eth);
            }
        }
        sta_iface.poll(ts, &mut sta_dev, &mut sta_sockets);
        if let Some(dhcpv4::Event::Configured(cfg)) =
            sta_sockets.get_mut::<dhcpv4::Socket>(dhcp_h).poll()
        {
            leased = Some(cfg.address.address());
            break;
        }
        now_ps += 10_000_000_000;
    }
    assert_eq!(leased, Some(Ipv4Address::new(10, 10, 0, 2)));
    assert_eq!(medium.mcu_ip(), Some(Ipv4Addr::new(10, 10, 0, 2)));
}

#[test]
fn wpa2_psk_wrong_password_sends_deauth() {
    let cfg = WifiConfig {
        ap_password: Some("right-password".to_string()),
        ..Default::default()
    };
    let mut medium = VirtualWifiMedium::new(cfg).expect("create wpa2 medium");
    let now_ps = 1_000_000_000u64;
    let _ = medium.poll_rx(now_ps);

    medium.tx_frame(AP_CH, &build_auth(AP_BSSID, STA_MAC, AP_BSSID, 1, 0, 1));
    let _ = medium.poll_rx(now_ps);
    medium.tx_frame(
        AP_CH,
        &build_assoc_req_rsn(
            AP_BSSID,
            STA_MAC,
            AP_BSSID,
            AP_SSID,
            2,
            Some(&RSN_IE_WPA2_CCMP),
        ),
    );
    let _ = medium.poll_rx(now_ps); // AssocResp
    let m1_rx = medium.poll_rx(now_ps).expect("M1");
    let m1_eth = data_to_ethernet(&m1_rx.data).expect("m1 eth");
    let m1 = crypto::parse_eapol_key(&m1_eth.eth[ETH_HDR_LEN..]).expect("parse M1");

    // Sign M2 with WRONG password.
    let bad_pmk = crypto::pbkdf2_hmac_sha1(
        b"wrong-password",
        AP_SSID.as_bytes(),
        PBKDF2_DEFAULT_ITERATIONS,
    );
    let snonce = [0x77u8; 32];
    let bad_ptk = crypto::derive_ptk(&bad_pmk, &AP_BSSID, &STA_MAC, &m1.nonce, &snonce);
    let bad_m2 = crypto::build_eapol_m2(
        &bad_ptk.kck,
        &snonce,
        m1.replay_counter,
        &RSN_IE_WPA2_CCMP_TLV,
    );
    medium.tx_frame(AP_CH, &wrap_eapol_to_ds(AP_BSSID, STA_MAC, &bad_m2, 3));

    let deauth = medium.poll_rx(now_ps).expect("expected Deauth frame");
    assert!(matches!(
        ieee80211::parse_mgmt_frame(&deauth.data),
        Some(ParsedMgmtFrame::Deauth { reason: 15, .. })
    ));
    assert!(!medium.sta_associated());
    assert!(!medium.wpa2_authenticated());
}

#[test]
fn multi_ap_beacon_and_probe_scan() {
    let bssid_open = [0x02, 0x10, 0x20, 0x30, 0x40, 0x01];
    let bssid_wpa2 = [0x02, 0x10, 0x20, 0x30, 0x40, 0x02];
    let cfg = WifiConfig {
        ap_ssid: None,
        aps: vec![
            ApProfile {
                ssid: "open-net".to_string(),
                bssid: bssid_open,
                channel: 1,
                rssi: -50,
                security: WifiSecurity::Open,
                password: String::new(),
                enabled: true,
            },
            ApProfile {
                ssid: "secure-net".to_string(),
                bssid: bssid_wpa2,
                channel: 1,
                rssi: -42,
                security: WifiSecurity::Wpa2Psk,
                password: "password123".to_string(),
                enabled: true,
            },
        ],
        ..Default::default()
    };
    let mut medium = VirtualWifiMedium::new(cfg).expect("create multi-ap medium");
    assert_eq!(medium.active_aps().len(), 2);

    let b1 = medium.poll_rx(0).expect("beacon 1");
    let b2 = medium.poll_rx(0).expect("beacon 2");
    let beacons = [b1, b2];
    assert!(beacons.iter().any(|b| {
        b.rssi == -50
            && !ieee80211::frame_has_rsn_ie(&b.data)
            && matches!(
                ieee80211::parse_mgmt_frame(&b.data),
                Some(ParsedMgmtFrame::Beacon { ref ssid, bssid, .. })
                    if ssid == "open-net" && bssid == bssid_open
            )
    }));
    assert!(beacons.iter().any(|b| {
        b.rssi == -42
            && ieee80211::frame_has_rsn_ie(&b.data)
            && matches!(
                ieee80211::parse_mgmt_frame(&b.data),
                Some(ParsedMgmtFrame::Beacon { ref ssid, bssid, .. })
                    if ssid == "secure-net" && bssid == bssid_wpa2
            )
    }));

    // Broadcast Probe Req returns both APs with proper RSN IE flags.
    medium.tx_frame(1, &build_probe_req(STA_MAC, "", 1));
    let p1 = medium.poll_rx(1_000_000).expect("probe resp 1");
    let p2 = medium.poll_rx(1_000_000).expect("probe resp 2");
    let probes = [p1, p2];
    assert!(probes.iter().any(|p| {
        !ieee80211::frame_has_rsn_ie(&p.data)
            && matches!(
                ieee80211::parse_mgmt_frame(&p.data),
                Some(ParsedMgmtFrame::ProbeResp { ref ssid, .. }) if ssid == "open-net"
            )
    }));
    assert!(probes.iter().any(|p| {
        ieee80211::frame_has_rsn_ie(&p.data)
            && matches!(
                ieee80211::parse_mgmt_frame(&p.data),
                Some(ParsedMgmtFrame::ProbeResp { ref ssid, .. }) if ssid == "secure-net"
            )
    }));
}

#[test]
fn custom_ip_and_subnet_dhcp_lease() {
    let cfg = WifiConfig {
        gateway_ip: Ipv4Addr::new(192, 168, 50, 1),
        subnet_prefix: 24,
        lease_ip: Ipv4Addr::new(192, 168, 50, 100),
        ..Default::default()
    };
    let mut medium = VirtualWifiMedium::new(cfg).expect("create custom-ip medium");
    let mut now_ps = 1_000_000_000u64;
    let _ = medium.poll_rx(now_ps);
    associate_sta(&mut medium, now_ps);

    let (mut sta_iface, mut sta_dev, mut sta_sockets) = new_sta_stack();
    let ip = acquire_dhcp(
        &mut medium,
        &mut sta_iface,
        &mut sta_dev,
        &mut sta_sockets,
        &mut now_ps,
    );
    assert_eq!(ip, Ipv4Address::new(192, 168, 50, 100));
    assert_eq!(medium.gateway_ip(), Ipv4Addr::new(192, 168, 50, 1));
    assert_eq!(medium.mcu_ip(), Some(Ipv4Addr::new(192, 168, 50, 100)));
}

#[test]
fn telemetry_deauth_offline_and_export_pcap() {
    let mut medium = VirtualWifiMedium::new(WifiConfig::default()).expect("create medium");
    let mut now_ps = 1_000_000_000u64;
    let _ = medium.poll_rx(now_ps);
    associate_sta(&mut medium, now_ps);

    let (mut sta_iface, mut sta_dev, mut sta_sockets) = new_sta_stack();
    let _ip = acquire_dhcp(
        &mut medium,
        &mut sta_iface,
        &mut sta_dev,
        &mut sta_sockets,
        &mut now_ps,
    );

    let snap = medium.telemetry_snapshot();
    assert_eq!(snap.mode, "AP");
    assert!(snap.sta_associated);
    assert!(snap.tx_frames > 0);
    assert!(snap.rx_frames > 0);
    assert!(snap.packets.iter().any(|p| p.proto == NetProto::Mgmt80211));
    assert!(snap.packets.iter().any(|p| p.proto == NetProto::Dhcp));

    // Offline simulation drops IP data frames.
    medium.set_offline(true);
    assert!(medium.is_offline());
    let icmp = build_eth_ipv4_icmp(
        [0x02, 0x52, 0x53, 0x45, 0x4D, 0x01],
        STA_MAC,
        [10, 10, 0, 2],
        [10, 10, 0, 1],
        &[8, 0, 0, 0, 0, 1, 0, 1],
    );
    medium.tx_frame(
        AP_CH,
        &ethernet_to_to_ds(&icmp, AP_BSSID, 9).expect("eth->ToDS"),
    );
    assert!(medium.poll_rx(now_ps).is_none());

    // Force deauth emits Deauth frame and drops association.
    medium.force_deauth();
    assert!(!medium.sta_associated());
    let deauth = medium.poll_rx(now_ps).expect("forced Deauth");
    assert!(matches!(
        ieee80211::parse_mgmt_frame(&deauth.data),
        Some(ParsedMgmtFrame::Deauth { .. })
    ));

    // Export buffered frames to libpcap.
    let path = std::env::temp_dir().join(format!("rsemu_net_export_{}.pcap", std::process::id()));
    let count = medium.export_pcap(&path).expect("export pcap");
    assert!(count > 0);
    let bytes = std::fs::read(&path).expect("read exported pcap");
    let _ = std::fs::remove_file(&path);
    assert_eq!(&bytes[0..4], &0xA1B2_C3D4u32.to_le_bytes());
    assert_eq!(&bytes[20..24], &105u32.to_le_bytes());

    medium.clear_packets();
    assert!(medium.telemetry_snapshot().packets.is_empty());
}

#[test]
fn packet_capture_pause_and_resume_preserves_frozen_buffer() {
    let mut medium = VirtualWifiMedium::new(WifiConfig::default()).expect("create medium");
    assert!(medium.is_capturing());
    assert!(medium.telemetry_snapshot().capturing);

    let now_ps = 1_000_000_000u64;
    let _ = medium.poll_rx(now_ps);
    associate_sta(&mut medium, now_ps);
    let captured_before = medium.telemetry_snapshot().packets.len();
    assert!(captured_before > 0);

    // Pause capture: new TX/RX frames still advance frame counters, but packet buffer stays frozen.
    medium.set_capturing(false);
    assert!(!medium.is_capturing());
    assert!(!medium.telemetry_snapshot().capturing);
    let tx_before = medium.telemetry_snapshot().tx_frames;
    let probe = ieee80211::build_probe_req(STA_MAC, "rsemu-wifi", 1);
    medium.tx_frame(AP_CH, &probe);
    let snap_paused = medium.telemetry_snapshot();
    assert_eq!(snap_paused.tx_frames, tx_before + 1);
    assert_eq!(snap_paused.packets.len(), captured_before);

    // Resume capture: new frames append again.
    medium.set_capturing(true);
    medium.tx_frame(AP_CH, &probe);
    let snap_resumed = medium.telemetry_snapshot();
    assert_eq!(snap_resumed.packets.len(), captured_before + 1);
}
