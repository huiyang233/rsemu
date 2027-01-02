//! Multi-station Wi-Fi LAN switch (L2 switching + DHCP pool) and raw 802.11 air medium.
//!
//! - [`WifiLanSwitch`]: Connects multiple MCU Wi-Fi stations to a shared virtual AP + L2
//!   Ethernet switch with per-MAC DHCP IP leasing (`10.10.0.2`, `10.10.0.3`, ...). Stations
//!   resolve each other via real ARP and exchange real TCP/UDP/ICMP traffic without any host
//!   sockets, remaining 100% deterministic and WASM-compatible.
//! - [`WifiAirMedium`]: Shared raw 802.11 air channel delivering frames directly between
//!   nodes on the same channel (for MCU SoftAP <-> MCU STA direct links and ESP-NOW).

use std::collections::{HashMap, VecDeque};
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};

use rsemu_core::{LinkMedium, SimTimePs, WifiMedium, WifiRxFrame};

use crate::GatewayMode;
use crate::gateway::{
    DEFAULT_GW_IP, DEFAULT_LEASE_IP, DEFAULT_SUBNET_PREFIX, Gateway, GatewayOptions,
};
use crate::gateway_services::build_dhcp_server_reply;
use crate::ieee80211::{BROADCAST_MAC, ETH_HDR_LEN, ETHERTYPE_IPV4};
use crate::telemetry::{ApProfile, WifiSecurity};
use crate::virtual_ap::VirtualAp;

const SWITCH_GW_MAC: [u8; 6] = [0x02, 0x52, 0x53, 0x45, 0x4D, 0x01];

/// Configuration for a multi-station [`WifiLanSwitch`].
#[derive(Debug, Clone)]
pub struct WifiLanConfig {
    pub ssid: String,
    pub bssid: [u8; 6],
    pub channel: u8,
    pub password: Option<String>,
    pub gateway_ip: Ipv4Addr,
    pub subnet_prefix: u8,
    pub pool_start_ip: Ipv4Addr,
    pub enable_internet_nat: bool,
}

impl Default for WifiLanConfig {
    fn default() -> Self {
        Self {
            ssid: "rsemu-lan".to_string(),
            bssid: [0x02, 0x52, 0x53, 0x45, 0x4D, 0x55],
            channel: 1,
            password: None,
            gateway_ip: DEFAULT_GW_IP,
            subnet_prefix: DEFAULT_SUBNET_PREFIX,
            pool_start_ip: DEFAULT_LEASE_IP,
            enable_internet_nat: false,
        }
    }
}

struct StationSlot {
    ap: VirtualAp,
    active_channel: u8,
    mac: Option<[u8; 6]>,
}

struct WifiLanState {
    config: WifiLanConfig,
    ap_profile: ApProfile,
    ports: Vec<StationSlot>,
    mac_to_port: HashMap<[u8; 6], usize>,
    mac_to_ip: HashMap<[u8; 6], Ipv4Addr>,
    next_ip_offset: u32,
    gateway: Gateway,
    now_ps: SimTimePs,
    l2_forwarded_frames: u64,
}

impl WifiLanState {
    fn allocate_ip(&mut self, mac: [u8; 6]) -> Ipv4Addr {
        if let Some(&existing) = self.mac_to_ip.get(&mac) {
            return existing;
        }
        let base = u32::from(self.config.pool_start_ip);
        let candidate = Ipv4Addr::from(base.saturating_add(self.next_ip_offset));
        self.next_ip_offset = self.next_ip_offset.saturating_add(1);
        self.mac_to_ip.insert(mac, candidate);
        candidate
    }

    fn try_handle_dhcp(&mut self, src_port: usize, eth: &[u8]) -> bool {
        if eth.len() < ETH_HDR_LEN + 28 {
            return false;
        }
        let ethertype = u16::from_be_bytes([eth[12], eth[13]]);
        if ethertype != ETHERTYPE_IPV4 {
            return false;
        }
        let ip = &eth[ETH_HDR_LEN..];
        let ihl = ((ip[0] & 0x0F) as usize) * 4;
        if ihl < 20 || ip.len() < ihl + 8 || ip[9] != 17 {
            return false;
        }
        let udp = &ip[ihl..];
        let src_port_udp = u16::from_be_bytes([udp[0], udp[1]]);
        let dst_port_udp = u16::from_be_bytes([udp[2], udp[3]]);
        if src_port_udp != 68 || dst_port_udp != 67 {
            return false;
        }
        let mut src_mac = [0u8; 6];
        src_mac.copy_from_slice(&eth[6..12]);
        let src_ip = Ipv4Addr::new(ip[12], ip[13], ip[14], ip[15]);
        let lease_ip = self.allocate_ip(src_mac);
        let Some(reply) = build_dhcp_server_reply(
            SWITCH_GW_MAC,
            self.config.gateway_ip,
            self.config.subnet_prefix,
            lease_ip,
            src_mac,
            src_ip,
            &udp[8..],
        ) else {
            return false;
        };
        if let Some(slot) = self.ports.get_mut(src_port) {
            slot.ap.enqueue_from_eth(&reply.frame);
        }
        true
    }

    fn route_ethernet_from_port(&mut self, src_port: usize, eth: Vec<u8>) {
        if eth.len() < ETH_HDR_LEN {
            return;
        }
        let mut dst_mac = [0u8; 6];
        let mut src_mac = [0u8; 6];
        dst_mac.copy_from_slice(&eth[0..6]);
        src_mac.copy_from_slice(&eth[6..12]);

        self.mac_to_port.insert(src_mac, src_port);
        if let Some(slot) = self.ports.get_mut(src_port) {
            slot.mac = Some(src_mac);
        }

        // Handle DHCPv4 per-MAC address pool before L2 flooding.
        if self.try_handle_dhcp(src_port, &eth) {
            return;
        }

        let is_broadcast_or_mcast = dst_mac == BROADCAST_MAC || (dst_mac[0] & 1) != 0;
        if is_broadcast_or_mcast {
            // Flood to every other associated station on the LAN.
            for (idx, slot) in self.ports.iter_mut().enumerate() {
                if idx != src_port && slot.ap.is_associated() {
                    slot.ap.enqueue_from_eth(&eth);
                    self.l2_forwarded_frames = self.l2_forwarded_frames.saturating_add(1);
                }
            }
            // Also feed to the gateway so ARP/ICMP/DNS for gateway_ip works.
            self.gateway.ingest_eth(eth);
            return;
        }

        if let Some(&dst_port) = self.mac_to_port.get(&dst_mac)
            && dst_port != src_port
        {
            if let Some(slot) = self.ports.get_mut(dst_port)
                && slot.ap.is_associated()
            {
                slot.ap.enqueue_from_eth(&eth);
                self.l2_forwarded_frames = self.l2_forwarded_frames.saturating_add(1);
            }
            return;
        }

        // Unicast destined for gateway or external network.
        self.gateway.ingest_eth(eth);
    }

    fn drain_gateway_outbound(&mut self) {
        while let Some(eth) = self.gateway.pop_outbound_eth() {
            if eth.len() < ETH_HDR_LEN {
                continue;
            }
            let mut dst_mac = [0u8; 6];
            dst_mac.copy_from_slice(&eth[0..6]);
            if dst_mac == BROADCAST_MAC || (dst_mac[0] & 1) != 0 {
                for slot in &mut self.ports {
                    if slot.ap.is_associated() {
                        slot.ap.enqueue_from_eth(&eth);
                    }
                }
            } else if let Some(&dst_port) = self.mac_to_port.get(&dst_mac)
                && let Some(slot) = self.ports.get_mut(dst_port)
                && slot.ap.is_associated()
            {
                slot.ap.enqueue_from_eth(&eth);
            }
        }
    }
}

/// Shared multi-station Wi-Fi AP + L2 Ethernet switch.
///
/// Cloneable handle implementing [`LinkMedium`]. Call [`Self::add_station`] once per MCU
/// node and attach the returned [`WifiLanPort`] to each node's `WIFI_MAC`.
#[derive(Clone)]
pub struct WifiLanSwitch {
    state: Arc<Mutex<WifiLanState>>,
}

impl WifiLanSwitch {
    /// Creates a new multi-station Wi-Fi LAN switch.
    pub fn new(config: WifiLanConfig) -> Result<Self, String> {
        let security = if config.password.as_deref().is_some_and(|p| !p.is_empty()) {
            WifiSecurity::Wpa2Psk
        } else {
            WifiSecurity::Open
        };
        let ap_profile = ApProfile {
            ssid: config.ssid.clone(),
            bssid: config.bssid,
            channel: config.channel,
            rssi: -42,
            security,
            password: config.password.clone().unwrap_or_default(),
            enabled: true,
        };
        let gateway = Gateway::new(GatewayOptions {
            mode: GatewayMode::ApServer,
            mac: SWITCH_GW_MAC,
            gateway_ip: config.gateway_ip,
            subnet_prefix: config.subnet_prefix,
            lease_ip: config.pool_start_ip,
            enable_internet_nat: config.enable_internet_nat,
            port_forwards: &[],
            dns_overrides: HashMap::new(),
        })?;

        Ok(Self {
            state: Arc::new(Mutex::new(WifiLanState {
                config,
                ap_profile,
                ports: Vec::new(),
                mac_to_port: HashMap::new(),
                mac_to_ip: HashMap::new(),
                next_ip_offset: 0,
                gateway,
                now_ps: 0,
                l2_forwarded_frames: 0,
            })),
        })
    }

    /// Allocates a new station port implementing [`WifiMedium`] for one MCU node.
    pub fn add_station(&self) -> WifiLanPort {
        let port_idx = if let Ok(mut s) = self.state.lock() {
            let idx = s.ports.len();
            let profile = s.ap_profile.clone();
            let ch = profile.channel;
            s.ports.push(StationSlot {
                ap: VirtualAp::new(vec![profile]),
                active_channel: ch,
                mac: None,
            });
            idx
        } else {
            0
        };
        WifiLanPort {
            state: self.state.clone(),
            port_idx,
        }
    }

    /// Returns a snapshot of leased IPv4 addresses keyed by station MAC address.
    pub fn leased_ips(&self) -> HashMap<[u8; 6], Ipv4Addr> {
        self.state
            .lock()
            .map(|s| s.mac_to_ip.clone())
            .unwrap_or_default()
    }

    /// Returns the number of currently associated stations.
    pub fn associated_count(&self) -> usize {
        self.state
            .lock()
            .map(|s| s.ports.iter().filter(|p| p.ap.is_associated()).count())
            .unwrap_or(0)
    }

    /// Returns the total number of Ethernet frames switched directly between stations.
    pub fn l2_forwarded_frames(&self) -> u64 {
        self.state
            .lock()
            .map(|s| s.l2_forwarded_frames)
            .unwrap_or(0)
    }
}

impl LinkMedium for WifiLanSwitch {
    fn sync_time(&mut self, now_ps: SimTimePs) {
        if let Ok(mut s) = self.state.lock() {
            s.now_ps = now_ps;
            s.gateway.poll(now_ps);
            s.drain_gateway_outbound();
        }
    }

    fn reset(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            let ch = s.ap_profile.channel;
            for slot in &mut s.ports {
                slot.ap.reset();
                slot.active_channel = ch;
                slot.mac = None;
            }
            s.gateway.reset();
            s.mac_to_port.clear();
            s.mac_to_ip.clear();
            s.next_ip_offset = 0;
            s.now_ps = 0;
            s.l2_forwarded_frames = 0;
        }
    }
}

/// Station-side [`WifiMedium`] handle bound to a single port on [`WifiLanSwitch`].
pub struct WifiLanPort {
    state: Arc<Mutex<WifiLanState>>,
    port_idx: usize,
}

impl WifiMedium for WifiLanPort {
    fn tx_frame(&mut self, channel: u8, frame: &[u8]) {
        let Ok(mut s) = self.state.lock() else {
            return;
        };
        let now_ps = s.now_ps;
        let eth = s
            .ports
            .get_mut(self.port_idx)
            .and_then(|slot| slot.ap.handle_tx(channel, frame, now_ps));
        if let Some(eth_bytes) = eth {
            s.route_ethernet_from_port(self.port_idx, eth_bytes);
        }
        s.gateway.poll(now_ps);
        s.drain_gateway_outbound();
    }

    fn poll_rx(&mut self, now_ps: SimTimePs) -> Option<WifiRxFrame> {
        let mut s = self.state.lock().ok()?;
        if now_ps > s.now_ps {
            s.now_ps = now_ps;
        }
        s.gateway.poll(now_ps);
        s.drain_gateway_outbound();
        let ap_ch = s.ap_profile.channel;
        let slot = s.ports.get_mut(self.port_idx)?;
        if slot.active_channel != ap_ch {
            return None;
        }
        slot.ap.poll_beacon(now_ps);
        slot.ap.pop_rx()
    }

    fn set_channel(&mut self, channel: u8) {
        if let Ok(mut s) = self.state.lock()
            && let Some(slot) = s.ports.get_mut(self.port_idx)
        {
            slot.active_channel = channel;
        }
    }

    fn set_mac(&mut self, mac: [u8; 6]) {
        if let Ok(mut s) = self.state.lock() {
            if let Some(slot) = s.ports.get_mut(self.port_idx) {
                slot.mac = Some(mac);
            }
            s.mac_to_port.insert(mac, self.port_idx);
        }
    }

    fn reset(&mut self) {
        if let Ok(mut s) = self.state.lock()
            && let Some(slot) = s.ports.get_mut(self.port_idx)
        {
            slot.ap.reset();
        }
    }
}

// ---------------------------------------------------------------------------
// Raw 802.11 Air Medium (SoftAP <-> STA direct & ESP-NOW)
// ---------------------------------------------------------------------------

struct AirNodeSlot {
    channel: u8,
    rx_queue: VecDeque<WifiRxFrame>,
}

struct WifiAirState {
    rssi: i8,
    nodes: Vec<AirNodeSlot>,
    frames_relayed: u64,
}

/// Shared raw 802.11 air channel delivering frames directly between peer MCU radios on the
/// same channel (supports MCU SoftAP <-> MCU STA direct association and ESP-NOW).
#[derive(Clone)]
pub struct WifiAirMedium {
    state: Arc<Mutex<WifiAirState>>,
}

impl Default for WifiAirMedium {
    fn default() -> Self {
        Self::new(-45)
    }
}

impl WifiAirMedium {
    /// Creates a new shared 802.11 air channel with the given simulated RSSI (dBm).
    pub fn new(rssi: i8) -> Self {
        Self {
            state: Arc::new(Mutex::new(WifiAirState {
                rssi,
                nodes: Vec::new(),
                frames_relayed: 0,
            })),
        }
    }

    /// Allocates a new radio endpoint implementing [`WifiMedium`] on this air channel.
    pub fn add_node(&self) -> WifiAirPort {
        let node_idx = if let Ok(mut s) = self.state.lock() {
            let idx = s.nodes.len();
            s.nodes.push(AirNodeSlot {
                channel: 1,
                rx_queue: VecDeque::new(),
            });
            idx
        } else {
            0
        };
        WifiAirPort {
            state: self.state.clone(),
            node_idx,
        }
    }

    /// Returns total raw 802.11 frames delivered between peers.
    pub fn frames_relayed(&self) -> u64 {
        self.state.lock().map(|s| s.frames_relayed).unwrap_or(0)
    }
}

impl LinkMedium for WifiAirMedium {
    fn reset(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            for node in &mut s.nodes {
                node.rx_queue.clear();
            }
            s.frames_relayed = 0;
        }
    }
}

/// One node's [`WifiMedium`] attachment to a [`WifiAirMedium`].
pub struct WifiAirPort {
    state: Arc<Mutex<WifiAirState>>,
    node_idx: usize,
}

impl WifiMedium for WifiAirPort {
    fn tx_frame(&mut self, channel: u8, frame: &[u8]) {
        let Ok(mut s) = self.state.lock() else {
            return;
        };
        let rssi = s.rssi;
        let mut relayed = 0u64;
        for (idx, node) in s.nodes.iter_mut().enumerate() {
            if idx != self.node_idx && node.channel == channel {
                node.rx_queue.push_back(WifiRxFrame {
                    data: frame.to_vec(),
                    rssi,
                    channel,
                });
                relayed += 1;
            }
        }
        s.frames_relayed = s.frames_relayed.saturating_add(relayed);
    }

    fn poll_rx(&mut self, _now_ps: SimTimePs) -> Option<WifiRxFrame> {
        self.state
            .lock()
            .ok()?
            .nodes
            .get_mut(self.node_idx)?
            .rx_queue
            .pop_front()
    }

    fn set_channel(&mut self, channel: u8) {
        if let Ok(mut s) = self.state.lock()
            && let Some(node) = s.nodes.get_mut(self.node_idx)
        {
            node.channel = channel;
        }
    }

    fn reset(&mut self) {
        if let Ok(mut s) = self.state.lock()
            && let Some(node) = s.nodes.get_mut(self.node_idx)
        {
            node.rx_queue.clear();
        }
    }
}
