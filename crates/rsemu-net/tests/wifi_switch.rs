//! Integration tests for multi-station `WifiLanSwitch` (DHCP pool + L2 switching) and
//! `WifiAirMedium` (raw 802.11 air channel).

use std::net::Ipv4Addr;

use rsemu_core::{LinkMedium, WifiMedium, ms_to_ps};
use rsemu_net::ieee80211::{
    BROADCAST_MAC, ETH_HDR_LEN, ETHERTYPE_IPV4, build_assoc_req, build_auth, data_to_ethernet,
    ethernet_to_to_ds,
};
use rsemu_net::{WifiAirMedium, WifiLanConfig, WifiLanSwitch};

fn assoc_station(port: &mut impl WifiMedium, bssid: [u8; 6], mac: [u8; 6], ssid: &str, ch: u8) {
    port.set_channel(ch);
    port.set_mac(mac);
    let auth = build_auth(bssid, mac, bssid, 1, 0, 1);
    port.tx_frame(ch, &auth);
    let assoc = build_assoc_req(bssid, mac, bssid, ssid, 2);
    port.tx_frame(ch, &assoc);
    // Drain Auth/Assoc responses.
    for _ in 0..8 {
        if port.poll_rx(ms_to_ps(10)).is_none() {
            break;
        }
    }
}

fn build_dhcp_eth(mac: [u8; 6], msg_type: u8) -> Vec<u8> {
    let mut bootp = vec![0u8; 244];
    bootp[0] = 1; // BOOTREQUEST
    bootp[1] = 1; // Ethernet
    bootp[2] = 6; // HLEN
    bootp[4..8].copy_from_slice(&[0x12, 0x34, 0x56, 0x78]);
    bootp[28..34].copy_from_slice(&mac);
    bootp[236..240].copy_from_slice(&[99, 130, 83, 99]); // DHCP magic
    bootp[240] = 53;
    bootp[241] = 1;
    bootp[242] = msg_type;
    bootp[243] = 255;

    let udp_len = (8 + bootp.len()) as u16;
    let ip_len = 20 + udp_len;
    let mut eth = Vec::with_capacity(ETH_HDR_LEN + ip_len as usize);
    eth.extend_from_slice(&BROADCAST_MAC);
    eth.extend_from_slice(&mac);
    eth.extend_from_slice(&ETHERTYPE_IPV4.to_be_bytes());
    // Minimal IPv4 header
    eth.extend_from_slice(&[0x45, 0x00]);
    eth.extend_from_slice(&ip_len.to_be_bytes());
    eth.extend_from_slice(&[0, 0, 0, 0, 64, 17, 0, 0]);
    eth.extend_from_slice(&[0, 0, 0, 0]);
    eth.extend_from_slice(&[255, 255, 255, 255]);
    // UDP 68 -> 67
    eth.extend_from_slice(&68u16.to_be_bytes());
    eth.extend_from_slice(&67u16.to_be_bytes());
    eth.extend_from_slice(&udp_len.to_be_bytes());
    eth.extend_from_slice(&[0, 0]);
    eth.extend_from_slice(&bootp);
    eth
}

#[test]
fn wifi_lan_switch_leases_distinct_ips_and_switches_l2_unicast() {
    let cfg = WifiLanConfig {
        ssid: "drone-lan".to_string(),
        channel: 6,
        ..WifiLanConfig::default()
    };
    let bssid = cfg.bssid;
    let mut switch = WifiLanSwitch::new(cfg).expect("create wifi lan switch");

    let mut sta_a = switch.add_station();
    let mut sta_b = switch.add_station();
    let mac_a = [0x02, 0xAA, 0x00, 0x00, 0x00, 0x01];
    let mac_b = [0x02, 0xBB, 0x00, 0x00, 0x00, 0x02];

    assoc_station(&mut sta_a, bssid, mac_a, "drone-lan", 6);
    assoc_station(&mut sta_b, bssid, mac_b, "drone-lan", 6);
    assert_eq!(switch.associated_count(), 2);

    // Both stations request DHCP leases and get distinct pool IPs.
    for (port, mac) in [(&mut sta_a, mac_a), (&mut sta_b, mac_b)] {
        let req = build_dhcp_eth(mac, 3);
        let frame = ethernet_to_to_ds(&req, bssid, 10).expect("to_ds dhcp");
        port.tx_frame(6, &frame);
        let rx = port.poll_rx(ms_to_ps(20)).expect("dhcp ack frame");
        let decoded = data_to_ethernet(&rx.data).expect("decode dhcp ack");
        assert!(decoded.eth.len() > ETH_HDR_LEN + 28);
    }

    let leases = switch.leased_ips();
    assert_eq!(leases.get(&mac_a), Some(&Ipv4Addr::new(10, 10, 0, 2)));
    assert_eq!(leases.get(&mac_b), Some(&Ipv4Addr::new(10, 10, 0, 3)));

    // STA-A sends an L2 unicast Ethernet frame (e.g. UDP/TCP payload) directly to STA-B.
    let mut payload_eth = Vec::new();
    payload_eth.extend_from_slice(&mac_b);
    payload_eth.extend_from_slice(&mac_a);
    payload_eth.extend_from_slice(&ETHERTYPE_IPV4.to_be_bytes());
    payload_eth.extend_from_slice(b"HELLO_TCP_UDP_PEER");

    let tx_frame = ethernet_to_to_ds(&payload_eth, bssid, 11).expect("to_ds unicast");
    sta_a.tx_frame(6, &tx_frame);
    switch.sync_time(ms_to_ps(30));

    // STA-B should receive STA-A's exact Ethernet payload via FromDS frame.
    let mut found = false;
    while let Some(rx) = sta_b.poll_rx(ms_to_ps(30)) {
        if let Some(decoded) = data_to_ethernet(&rx.data)
            && decoded.eth.ends_with(b"HELLO_TCP_UDP_PEER")
        {
            found = true;
            break;
        }
    }
    assert!(found, "STA-B did not receive L2-switched frame from STA-A");
    assert!(switch.l2_forwarded_frames() >= 1);
}

#[test]
fn wifi_air_medium_relays_on_matching_channel_only() {
    let air = WifiAirMedium::new(-40);
    let mut a = air.add_node();
    let mut b = air.add_node();
    let mut c = air.add_node();

    a.set_channel(1);
    b.set_channel(1);
    c.set_channel(11);

    a.tx_frame(1, b"RAW_80211_ESPNOW_FRAME");

    let rx_b = b.poll_rx(0).expect("node B on ch 1 receives frame");
    assert_eq!(rx_b.data, b"RAW_80211_ESPNOW_FRAME");
    assert_eq!(rx_b.rssi, -40);
    assert!(c.poll_rx(0).is_none(), "node C on ch 11 should not receive");
    assert!(
        a.poll_rx(0).is_none(),
        "sender A should not receive own frame"
    );
    assert_eq!(air.frames_relayed(), 1);
}
