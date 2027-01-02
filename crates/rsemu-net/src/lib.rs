//! Virtual 802.11 wireless medium and user-space `smoltcp` gateway for `rsemu`.

pub mod crypto;
mod eapol;
pub mod gateway;
#[cfg(feature = "native-net")]
mod gateway_native;
mod gateway_services;
pub mod ieee80211;
pub mod pcap;
pub mod telemetry;
pub mod virtual_ap;
pub mod virtual_sta;
pub mod wifi_switch;

use std::collections::{HashMap, VecDeque};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

use rsemu_core::{SimTimePs, WifiMedium, WifiRxFrame};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::time::Instant;

pub use gateway::{
    DEFAULT_GW_IP, DEFAULT_LEASE_IP, DEFAULT_SUBNET_PREFIX, Gateway, GatewayOptions,
};
use pcap::PcapWriter;
use telemetry::PacketLog;
pub use telemetry::{
    ActiveTcpSession, ApProfile, NetPacketRecord, NetProto, WifiSecurity, WifiTelemetrySnapshot,
};
use virtual_ap::VirtualAp;
use virtual_sta::VirtualSta;
pub use wifi_switch::{WifiAirMedium, WifiAirPort, WifiLanConfig, WifiLanPort, WifiLanSwitch};

const VIRTUAL_MTU: usize = 1514;

/// Operating role of the virtual gateway.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatewayMode {
    /// Virtual AP role: configurable gateway IP/subnet with DHCPv4 server.
    ApServer,
    /// Virtual STA role: DHCPv4 client acquiring an address from an MCU-hosted SoftAP.
    SoftApClient,
}

/// Port-forward rule from host `127.0.0.1:<host_port>` to MCU `<mcu_ip>:<mcu_port>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortForward {
    pub host_port: u16,
    pub mcu_port: u16,
}

/// Queue-backed virtual Ethernet device for `smoltcp`.
pub struct VirtualDevice {
    pub(crate) rx_queue: VecDeque<Vec<u8>>,
    pub(crate) tx_queue: VecDeque<Vec<u8>>,
}

pub struct VmRxToken(Vec<u8>);
impl RxToken for VmRxToken {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(&self.0)
    }
}

pub struct VmTxToken<'a>(&'a mut VecDeque<Vec<u8>>);
impl<'a> TxToken for VmTxToken<'a> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut buf = vec![0u8; len];
        let res = f(&mut buf);
        self.0.push_back(buf);
        res
    }
}

impl Device for VirtualDevice {
    type RxToken<'a>
        = VmRxToken
    where
        Self: 'a;
    type TxToken<'a>
        = VmTxToken<'a>
    where
        Self: 'a;

    fn receive(&mut self, _ts: Instant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        Some((
            VmRxToken(self.rx_queue.pop_front()?),
            VmTxToken(&mut self.tx_queue),
        ))
    }

    fn transmit(&mut self, _ts: Instant) -> Option<Self::TxToken<'_>> {
        Some(VmTxToken(&mut self.tx_queue))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = VIRTUAL_MTU;
        caps
    }
}

/// Configuration for [`VirtualWifiMedium`].
#[derive(Debug, Clone)]
pub struct WifiConfig {
    /// SSID advertised by the single virtual Access Point (`None` disables AP mode when `aps` is empty).
    pub ap_ssid: Option<String>,
    /// BSSID advertised by the single virtual Access Point.
    pub ap_bssid: [u8; 6],
    /// 2.4 GHz channel used by the single virtual Access Point.
    pub ap_channel: u8,
    /// Optional WPA2-PSK passphrase for the single virtual Access Point.
    pub ap_password: Option<String>,
    /// Optional list of multi-AP profiles. When non-empty, overrides single-AP fields.
    pub aps: Vec<ApProfile>,
    /// When `true`, a virtual client station detects and joins an MCU-hosted SoftAP.
    pub join_mcu_softap: bool,
    /// Optional WPA2-PSK passphrase used when joining a secured MCU SoftAP.
    pub softap_password: Option<String>,
    /// MAC address used by the virtual client station in SoftAP mode.
    pub sta_mac: [u8; 6],
    /// Virtual gateway IPv4 address in `ApServer` mode.
    pub gateway_ip: Ipv4Addr,
    /// Virtual gateway subnet CIDR prefix length in `ApServer` mode.
    pub subnet_prefix: u8,
    /// IPv4 address leased by the DHCPv4 server in `ApServer` mode.
    pub lease_ip: Ipv4Addr,
    /// Inbound TCP port-forwarding rules (`127.0.0.1:host_port -> mcu_ip:mcu_port`).
    pub port_forwards: Vec<PortForward>,
    /// Enables outbound TCP/UDP NAT and host DNS resolution (requires `native-net`).
    pub enable_internet_nat: bool,
    /// Optional libpcap output path capturing raw 802.11 TX/RX frames.
    pub pcap_path: Option<PathBuf>,
    /// Static DNS A-record overrides served by the gateway DNS proxy.
    pub dns_overrides: HashMap<String, Ipv4Addr>,
}

impl Default for WifiConfig {
    fn default() -> Self {
        Self {
            ap_ssid: Some("rsemu-wifi".to_string()),
            ap_bssid: [0x02, 0x52, 0x53, 0x45, 0x4D, 0x55],
            ap_channel: 1,
            ap_password: None,
            aps: Vec::new(),
            join_mcu_softap: false,
            softap_password: None,
            sta_mac: [0x02, 0x52, 0x53, 0x45, 0x4D, 0x56],
            gateway_ip: DEFAULT_GW_IP,
            subnet_prefix: DEFAULT_SUBNET_PREFIX,
            lease_ip: DEFAULT_LEASE_IP,
            port_forwards: Vec::new(),
            enable_internet_nat: true,
            pcap_path: None,
            dns_overrides: HashMap::new(),
        }
    }
}

/// Pure-Rust virtual 802.11 medium combining multi-AP/STA, WPA2-PSK/CCMP, and a `smoltcp` gateway.
pub struct VirtualWifiMedium {
    ap: Option<VirtualAp>,
    sta: Option<VirtualSta>,
    gateway: Gateway,
    pcap: Option<PcapWriter>,
    packet_log: PacketLog,
    last_now_ps: SimTimePs,
    active_channel: u8,
    mcu_mac: Option<[u8; 6]>,
    offline: bool,
}

impl VirtualWifiMedium {
    /// Creates a new virtual Wi-Fi medium from `config`.
    pub fn new(config: WifiConfig) -> Result<Self, String> {
        let ap_profiles = if !config.aps.is_empty() {
            config.aps
        } else if let Some(ssid) = config.ap_ssid {
            let (security, password) = match config.ap_password {
                Some(pwd) => (WifiSecurity::Wpa2Psk, pwd),
                None => (WifiSecurity::Open, String::new()),
            };
            vec![ApProfile {
                ssid,
                bssid: config.ap_bssid,
                channel: config.ap_channel,
                rssi: -45,
                security,
                password,
                enabled: true,
            }]
        } else {
            Vec::new()
        };
        let ap = if ap_profiles.is_empty() {
            None
        } else {
            Some(VirtualAp::new(ap_profiles))
        };
        let sta = if config.join_mcu_softap {
            Some(VirtualSta::new(config.sta_mac, config.softap_password))
        } else {
            None
        };
        let mode = if config.join_mcu_softap {
            GatewayMode::SoftApClient
        } else {
            GatewayMode::ApServer
        };
        let gateway = Gateway::new(GatewayOptions {
            mode,
            mac: config.sta_mac,
            gateway_ip: config.gateway_ip,
            subnet_prefix: config.subnet_prefix,
            lease_ip: config.lease_ip,
            enable_internet_nat: config.enable_internet_nat,
            port_forwards: &config.port_forwards,
            dns_overrides: config.dns_overrides,
        })?;
        let pcap = match config.pcap_path {
            Some(ref path) => Some(PcapWriter::create(path)?),
            None => None,
        };
        Ok(Self {
            ap,
            sta,
            gateway,
            pcap,
            packet_log: PacketLog::new(),
            last_now_ps: 0,
            active_channel: config.ap_channel,
            mcu_mac: None,
            offline: false,
        })
    }

    pub fn sta_associated(&self) -> bool {
        self.ap.as_ref().is_some_and(VirtualAp::is_associated)
    }

    pub fn softap_associated(&self) -> bool {
        self.sta.as_ref().is_some_and(VirtualSta::is_associated)
    }

    pub fn wpa2_authenticated(&self) -> bool {
        self.ap
            .as_ref()
            .is_some_and(VirtualAp::is_wpa2_authenticated)
            || self
                .sta
                .as_ref()
                .is_some_and(VirtualSta::is_wpa2_authenticated)
    }

    pub fn active_aps(&self) -> Vec<ApProfile> {
        self.ap
            .as_ref()
            .map(VirtualAp::active_aps)
            .unwrap_or_default()
    }

    pub fn mcu_ip(&self) -> Option<Ipv4Addr> {
        self.gateway.mcu_ip()
    }

    pub fn gateway_ip(&self) -> Ipv4Addr {
        self.gateway.gateway_ip()
    }

    pub fn local_forward_ports(&self) -> Vec<u16> {
        self.gateway.local_forward_ports()
    }

    pub fn add_port_forward(&mut self, fwd: PortForward) -> Result<u16, String> {
        self.gateway.add_port_forward(fwd)
    }

    pub fn remove_port_forward(&mut self, host_port: u16) -> bool {
        self.gateway.remove_port_forward(host_port)
    }

    pub fn clear_port_forwards(&mut self) {
        self.gateway.clear_port_forwards();
    }

    pub fn mcu_mac(&self) -> Option<[u8; 6]> {
        self.mcu_mac
    }

    pub fn active_channel(&self) -> u8 {
        self.active_channel
    }

    pub fn clear_packets(&mut self) {
        self.packet_log.clear();
    }

    pub fn force_deauth(&mut self) {
        if let Some(ap) = self.ap.as_mut() {
            ap.force_deauth();
        }
        self.gateway.reset();
    }

    pub fn set_offline(&mut self, offline: bool) {
        self.offline = offline;
    }

    pub fn is_offline(&self) -> bool {
        self.offline
    }

    /// Enables or pauses live packet capture into the telemetry ring buffer and PCAP writer.
    pub fn set_capturing(&mut self, capturing: bool) {
        self.packet_log.set_capturing(capturing);
    }

    /// Returns `true` if packet capture is currently active.
    pub fn is_capturing(&self) -> bool {
        self.packet_log.is_capturing()
    }

    pub fn export_pcap(&self, path: &Path) -> Result<usize, String> {
        let packets = self.packet_log.raw_packets();
        pcap::write_pcap_file(path, &packets)
    }

    pub fn telemetry_snapshot(&self) -> WifiTelemetrySnapshot {
        let mode = if self.sta.is_some() {
            "SoftAP"
        } else if self.ap.is_some() {
            "AP"
        } else {
            "IDLE"
        };
        let connected_ssid = self
            .ap
            .as_ref()
            .and_then(VirtualAp::connected_ssid)
            .or_else(|| self.sta.as_ref().and_then(VirtualSta::connected_ssid));
        let security = self
            .ap
            .as_ref()
            .map(VirtualAp::connected_security)
            .or_else(|| self.sta.as_ref().map(VirtualSta::connected_security))
            .unwrap_or(WifiSecurity::Open);
        WifiTelemetrySnapshot {
            mode: mode.to_string(),
            sta_associated: self.sta_associated(),
            softap_associated: self.softap_associated(),
            wpa2_authenticated: self.wpa2_authenticated(),
            connected_ssid,
            security,
            channel: self.active_channel,
            mcu_mac: self.mcu_mac,
            mcu_ip: self.mcu_ip(),
            gateway_ip: self.gateway.gateway_ip(),
            subnet_prefix: self.gateway.subnet_prefix(),
            tx_frames: self.packet_log.tx_frames(),
            rx_frames: self.packet_log.rx_frames(),
            tx_bytes: self.packet_log.tx_bytes(),
            rx_bytes: self.packet_log.rx_bytes(),
            offline_simulated: self.offline,
            capturing: self.packet_log.is_capturing(),
            active_aps: self.active_aps(),
            port_forwards: self.gateway.port_forward_pairs(),
            active_sessions: self.gateway.active_sessions(),
            packets: self.packet_log.records(),
        }
    }

    fn link_ready(&self) -> bool {
        self.sta.as_ref().is_none_or(VirtualSta::is_link_ready)
    }
}

impl WifiMedium for VirtualWifiMedium {
    fn tx_frame(&mut self, channel: u8, frame: &[u8]) {
        if self.packet_log.is_capturing()
            && let Some(pcap) = self.pcap.as_mut()
        {
            pcap.record(self.last_now_ps, frame);
        }
        let mut decoded_eth = None;
        if let Some(ap) = self.ap.as_mut()
            && let Some(eth) = ap.handle_tx(channel, frame, self.last_now_ps)
        {
            decoded_eth = Some(eth);
        }
        let was_ready = self.link_ready();
        if let Some(sta) = self.sta.as_mut()
            && let Some(eth) = sta.handle_tx(channel, frame)
        {
            decoded_eth = Some(eth);
        }
        self.packet_log.record_frame(
            self.last_now_ps / 1_000_000,
            true,
            frame,
            decoded_eth.as_deref(),
        );
        if !self.offline
            && let Some(eth) = decoded_eth
        {
            self.gateway.ingest_eth(eth);
        }
        let now_ready = self.link_ready();
        if !was_ready && now_ready {
            self.gateway.reset();
        }
        if now_ready && !self.offline {
            self.gateway.poll(self.last_now_ps);
        }
    }

    fn poll_rx(&mut self, now_ps: SimTimePs) -> Option<WifiRxFrame> {
        self.last_now_ps = now_ps;
        if let Some(ap) = self.ap.as_mut() {
            ap.poll_beacon(now_ps);
        }
        if self.link_ready() && !self.offline {
            self.gateway.poll(now_ps);
            while let Some(eth) = self.gateway.pop_outbound_eth() {
                if let Some(sta) = self.sta.as_mut()
                    && sta.is_link_ready()
                {
                    sta.enqueue_from_eth(&eth);
                } else if let Some(ap) = self.ap.as_mut() {
                    ap.enqueue_from_eth(&eth);
                }
            }
        }
        let frame = self
            .ap
            .as_mut()
            .and_then(VirtualAp::pop_rx)
            .or_else(|| self.sta.as_mut().and_then(VirtualSta::pop_rx));
        if let Some(rx) = frame.as_ref() {
            if self.packet_log.is_capturing()
                && let Some(pcap) = self.pcap.as_mut()
            {
                pcap.record(now_ps, &rx.data);
            }
            self.packet_log
                .record_frame(now_ps / 1_000_000, false, &rx.data, None);
        }
        frame
    }

    fn set_channel(&mut self, channel: u8) {
        self.active_channel = channel;
    }

    fn set_mac(&mut self, mac: [u8; 6]) {
        self.mcu_mac = Some(mac);
    }

    fn reset(&mut self) {
        self.last_now_ps = 0;
        self.offline = false;
        self.packet_log.reset();
        if let Some(ap) = self.ap.as_mut() {
            ap.reset();
        }
        if let Some(sta) = self.sta.as_mut() {
            sta.reset();
        }
        self.gateway.reset();
    }
}
