//! Pure-Rust user-space L2/L3/L4 gateway backed by `smoltcp` with optional host NAT & forwarding.

use std::collections::{HashMap, VecDeque};
use std::net::Ipv4Addr;

use rsemu_core::SimTimePs;
use smoltcp::iface::{Config as IfaceConfig, Interface, SocketHandle, SocketSet};
use smoltcp::socket::dhcpv4;
use smoltcp::time::Instant;
use smoltcp::wire::{EthernetAddress, HardwareAddress, IpAddress, IpCidr};

#[cfg(feature = "native-net")]
use crate::gateway_native as native;
use crate::gateway_services::{
    build_dhcp_server_reply, build_dns_response, build_icmp_echo_reply, parse_dns_question,
};
use crate::ieee80211::{ETH_HDR_LEN, ETHERTYPE_IPV4};
use crate::telemetry::ActiveTcpSession;
use crate::{GatewayMode, PortForward, VirtualDevice};

pub const DEFAULT_GW_IP: Ipv4Addr = Ipv4Addr::new(10, 10, 0, 1);
pub const DEFAULT_SUBNET_PREFIX: u8 = 24;
pub const DEFAULT_LEASE_IP: Ipv4Addr = Ipv4Addr::new(10, 10, 0, 2);
pub const DEFAULT_SOFTAP_MCU_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 4, 1);
const DEFAULT_GW_MAC: [u8; 6] = [0x02, 0x52, 0x53, 0x45, 0x4D, 0x01];

/// Options used to construct a [`Gateway`].
pub struct GatewayOptions<'a> {
    pub mode: GatewayMode,
    pub mac: [u8; 6],
    pub gateway_ip: Ipv4Addr,
    pub subnet_prefix: u8,
    pub lease_ip: Ipv4Addr,
    pub enable_internet_nat: bool,
    pub port_forwards: &'a [PortForward],
    pub dns_overrides: HashMap<String, Ipv4Addr>,
}

/// User-space L2/L3/L4 virtual gateway connecting 802.11 Ethernet frames to host networking.
pub struct Gateway {
    mode: GatewayMode,
    gw_mac: [u8; 6],
    gw_ip: Ipv4Addr,
    subnet_prefix: u8,
    lease_ip: Ipv4Addr,
    mcu_ip: Option<Ipv4Addr>,
    mcu_mac: Option<[u8; 6]>,
    #[cfg(feature = "native-net")]
    enable_internet_nat: bool,
    dns_overrides: HashMap<String, Ipv4Addr>,
    device: VirtualDevice,
    iface: Interface,
    sockets: SocketSet<'static>,
    dhcp_client_handle: Option<SocketHandle>,
    outbound_eth: VecDeque<Vec<u8>>,
    #[cfg(feature = "native-net")]
    tcp_conns: Vec<native::TcpProxyConn>,
    #[cfg(feature = "native-net")]
    forwards: Vec<native::ForwardListener>,
    #[cfg(feature = "native-net")]
    udp_nat: HashMap<(Ipv4Addr, u16, Ipv4Addr, u16), native::UdpNatEntry>,
    #[cfg(feature = "native-net")]
    next_ephemeral_port: u16,
    #[cfg(feature = "native-net")]
    next_session_id: u64,
}

impl Gateway {
    pub fn new(opts: GatewayOptions<'_>) -> Result<Self, String> {
        let mut device = VirtualDevice {
            rx_queue: VecDeque::new(),
            tx_queue: VecDeque::new(),
        };
        let gw_mac = if opts.mode == GatewayMode::ApServer {
            DEFAULT_GW_MAC
        } else {
            opts.mac
        };
        let mut cfg = IfaceConfig::new(HardwareAddress::Ethernet(EthernetAddress(gw_mac)));
        cfg.random_seed = 0x5253_454D_5500_0001;
        let mut iface = Interface::new(cfg, &mut device, Instant::from_micros(0));
        let mut sockets = SocketSet::new(vec![]);

        let dhcp_client_handle = match opts.mode {
            GatewayMode::ApServer => {
                let prefix = opts.subnet_prefix.min(32);
                iface.update_ip_addrs(|addrs| {
                    let _ = addrs.push(IpCidr::new(IpAddress::from(opts.gateway_ip), prefix));
                });
                let _ = iface.routes_mut().add_default_ipv4_route(opts.gateway_ip);
                if opts.enable_internet_nat {
                    iface.set_any_ip(true);
                }
                None
            }
            GatewayMode::SoftApClient => {
                let mut dhcp = dhcpv4::Socket::new();
                dhcp.set_outgoing_options(&[]);
                Some(sockets.add(dhcp))
            }
        };

        #[cfg(feature = "native-net")]
        let forwards = opts
            .port_forwards
            .iter()
            .copied()
            .map(native::ForwardListener::bind)
            .collect::<Result<Vec<_>, String>>()?;
        #[cfg(not(feature = "native-net"))]
        let _ = (opts.enable_internet_nat, opts.port_forwards);

        Ok(Self {
            mode: opts.mode,
            gw_mac,
            gw_ip: opts.gateway_ip,
            subnet_prefix: opts.subnet_prefix.min(32),
            lease_ip: opts.lease_ip,
            mcu_ip: None,
            mcu_mac: None,
            #[cfg(feature = "native-net")]
            enable_internet_nat: opts.enable_internet_nat,
            dns_overrides: opts
                .dns_overrides
                .into_iter()
                .map(|(k, v)| (k.to_ascii_lowercase(), v))
                .collect(),
            device,
            iface,
            sockets,
            dhcp_client_handle,
            outbound_eth: VecDeque::new(),
            #[cfg(feature = "native-net")]
            tcp_conns: Vec::new(),
            #[cfg(feature = "native-net")]
            forwards,
            #[cfg(feature = "native-net")]
            udp_nat: HashMap::new(),
            #[cfg(feature = "native-net")]
            next_ephemeral_port: 40_000,
            #[cfg(feature = "native-net")]
            next_session_id: 1,
        })
    }

    pub fn gateway_ip(&self) -> Ipv4Addr {
        self.gw_ip
    }

    pub fn subnet_prefix(&self) -> u8 {
        self.subnet_prefix
    }

    pub fn mcu_ip(&self) -> Option<Ipv4Addr> {
        self.mcu_ip
    }

    #[cfg(feature = "native-net")]
    pub fn local_forward_ports(&self) -> Vec<u16> {
        self.forwards.iter().map(|f| f.local_port).collect()
    }

    #[cfg(not(feature = "native-net"))]
    pub fn local_forward_ports(&self) -> Vec<u16> {
        Vec::new()
    }

    #[cfg(feature = "native-net")]
    pub fn port_forward_pairs(&self) -> Vec<(u16, u16)> {
        self.forwards
            .iter()
            .map(|f| (f.local_port, f.mcu_port))
            .collect()
    }

    #[cfg(not(feature = "native-net"))]
    pub fn port_forward_pairs(&self) -> Vec<(u16, u16)> {
        Vec::new()
    }

    #[cfg(feature = "native-net")]
    pub fn add_port_forward(&mut self, fwd: PortForward) -> Result<u16, String> {
        let listener = native::ForwardListener::bind(fwd)?;
        let port = listener.local_port;
        self.forwards.push(listener);
        Ok(port)
    }

    #[cfg(not(feature = "native-net"))]
    pub fn add_port_forward(&mut self, _fwd: PortForward) -> Result<u16, String> {
        Err("port forwarding requires native-net feature".to_string())
    }

    #[cfg(feature = "native-net")]
    pub fn remove_port_forward(&mut self, host_port: u16) -> bool {
        let before = self.forwards.len();
        self.forwards.retain(|f| f.local_port != host_port);
        self.forwards.len() < before
    }

    #[cfg(not(feature = "native-net"))]
    pub fn remove_port_forward(&mut self, _host_port: u16) -> bool {
        false
    }

    /// Drops all active host TCP port-forwarding listeners so ports can be rebound cleanly.
    #[cfg(feature = "native-net")]
    pub fn clear_port_forwards(&mut self) {
        self.forwards.clear();
    }

    #[cfg(not(feature = "native-net"))]
    pub fn clear_port_forwards(&mut self) {}

    #[cfg(feature = "native-net")]
    pub fn active_sessions(&self) -> Vec<ActiveTcpSession> {
        self.tcp_conns
            .iter()
            .map(|c| c.snapshot(&self.sockets))
            .collect()
    }

    #[cfg(not(feature = "native-net"))]
    pub fn active_sessions(&self) -> Vec<ActiveTcpSession> {
        Vec::new()
    }

    /// Feeds an Ethernet II frame from the MCU into the gateway.
    pub fn ingest_eth(&mut self, eth: Vec<u8>) {
        if eth.len() < ETH_HDR_LEN {
            return;
        }
        let ethertype = u16::from_be_bytes([eth[12], eth[13]]);
        if ethertype == ETHERTYPE_IPV4 && self.handle_ipv4_intercept(&eth) {
            return;
        }
        self.device.rx_queue.push_back(eth);
    }

    /// Advances `smoltcp`, NAT proxies, and port forwarders at virtual time `now_ps`.
    pub fn poll(&mut self, now_ps: SimTimePs) {
        let now = Instant::from_micros((now_ps / 1_000_000) as i64);
        self.iface.poll(now, &mut self.device, &mut self.sockets);

        if let Some(dhcp_h) = self.dhcp_client_handle
            && let Some(ev) = self.sockets.get_mut::<dhcpv4::Socket>(dhcp_h).poll()
        {
            match ev {
                dhcpv4::Event::Configured(config) => {
                    let ip = config.address.address();
                    let prefix = config.address.prefix_len();
                    self.iface.update_ip_addrs(|addrs| {
                        addrs.clear();
                        let _ = addrs.push(IpCidr::new(IpAddress::Ipv4(ip), prefix));
                    });
                    if let Some(router) = config.router {
                        let _ = self.iface.routes_mut().add_default_ipv4_route(router);
                        self.mcu_ip = Some(router);
                    } else {
                        self.mcu_ip = Some(DEFAULT_SOFTAP_MCU_IP);
                    }
                    self.gw_ip = ip;
                    self.subnet_prefix = prefix;
                    tracing::info!(ip = %ip, mcu_ip = ?self.mcu_ip, "virtual STA DHCPv4 configured");
                }
                dhcpv4::Event::Deconfigured => {
                    self.iface.update_ip_addrs(|addrs| addrs.clear());
                    self.iface.routes_mut().remove_default_ipv4_route();
                    self.mcu_ip = None;
                }
            }
        }

        #[cfg(feature = "native-net")]
        self.poll_native();

        self.iface.poll(now, &mut self.device, &mut self.sockets);
        while let Some(frame) = self.device.tx_queue.pop_front() {
            self.outbound_eth.push_back(frame);
        }
    }

    #[cfg(feature = "native-net")]
    fn poll_native(&mut self) {
        if let Some(target_ip) = self.mcu_ip {
            native::accept_forwards(
                &self.forwards,
                target_ip,
                &mut self.iface,
                &mut self.sockets,
                &mut self.next_ephemeral_port,
                &mut self.next_session_id,
                &mut self.tcp_conns,
            );
        }
        let mut i = 0;
        while i < self.tcp_conns.len() {
            if self.tcp_conns[i].pump(&mut self.sockets) {
                let conn = self.tcp_conns.swap_remove(i);
                self.sockets.remove(conn.handle);
            } else {
                i += 1;
            }
        }
        let mut buf = [0u8; 2048];
        for entry in self.udp_nat.values() {
            while let Ok((n, _)) = entry.socket.recv_from(&mut buf) {
                let frame = crate::ieee80211::build_eth_ipv4_udp(
                    entry.mcu_mac,
                    self.gw_mac,
                    entry.dst_ip.octets(),
                    entry.mcu_ip.octets(),
                    entry.dst_port,
                    entry.mcu_port,
                    &buf[..n],
                );
                self.outbound_eth.push_back(frame);
            }
        }
    }

    pub fn pop_outbound_eth(&mut self) -> Option<Vec<u8>> {
        self.outbound_eth.pop_front()
    }

    pub fn reset(&mut self) {
        self.device.rx_queue.clear();
        self.device.tx_queue.clear();
        self.outbound_eth.clear();
        if self.mode == GatewayMode::ApServer {
            self.mcu_ip = None;
            self.mcu_mac = None;
        } else if let Some(h) = self.dhcp_client_handle {
            self.sockets.get_mut::<dhcpv4::Socket>(h).reset();
            self.mcu_ip = None;
        }
        #[cfg(feature = "native-net")]
        {
            for conn in self.tcp_conns.drain(..) {
                self.sockets.remove(conn.handle);
            }
            self.udp_nat.clear();
        }
    }

    fn handle_ipv4_intercept(&mut self, eth: &[u8]) -> bool {
        let Some(ip) = eth.get(ETH_HDR_LEN..) else {
            return false;
        };
        if ip.len() < 20 || (ip[0] >> 4) != 4 {
            return false;
        }
        let ihl = ((ip[0] & 0x0F) as usize) * 4;
        let total = u16::from_be_bytes([ip[2], ip[3]]) as usize;
        if ihl < 20 || total < ihl || ip.len() < total {
            return false;
        }
        let src_mac = [eth[6], eth[7], eth[8], eth[9], eth[10], eth[11]];
        let src_ip = Ipv4Addr::new(ip[12], ip[13], ip[14], ip[15]);
        let dst_ip = Ipv4Addr::new(ip[16], ip[17], ip[18], ip[19]);
        let l4 = &ip[ihl..total];

        match ip[9] {
            1 if self.mode == GatewayMode::ApServer && dst_ip == self.gw_ip => {
                if let Some(frame) =
                    build_icmp_echo_reply(self.gw_mac, self.gw_ip, src_mac, src_ip, l4)
                {
                    self.outbound_eth.push_back(frame);
                    return true;
                }
                false
            }
            17 if l4.len() >= 8 && self.mode == GatewayMode::ApServer => {
                let src_port = u16::from_be_bytes([l4[0], l4[1]]);
                let dst_port = u16::from_be_bytes([l4[2], l4[3]]);
                let payload = &l4[8..];
                if dst_port == 67 {
                    if let Some(reply) = build_dhcp_server_reply(
                        self.gw_mac,
                        self.gw_ip,
                        self.subnet_prefix,
                        self.lease_ip,
                        src_mac,
                        src_ip,
                        payload,
                    ) {
                        if let Some(mac) = reply.leased_mac {
                            self.mcu_ip = Some(self.lease_ip);
                            self.mcu_mac = Some(mac);
                            tracing::info!(ip = %self.lease_ip, "DHCPv4 server leased address to MCU");
                        }
                        self.outbound_eth.push_back(reply.frame);
                    }
                    return true;
                }
                if dst_port == 53 && dst_ip == self.gw_ip {
                    if let Some((name, qtype, qclass, qend)) = parse_dns_question(payload) {
                        let resolved = if qtype == 1 && qclass == 1 {
                            self.resolve_dns(&name)
                        } else {
                            None
                        };
                        let dns_resp = build_dns_response(payload, qend, resolved);
                        self.outbound_eth
                            .push_back(crate::ieee80211::build_eth_ipv4_udp(
                                src_mac,
                                self.gw_mac,
                                self.gw_ip.octets(),
                                src_ip.octets(),
                                53,
                                src_port,
                                &dns_resp,
                            ));
                    }
                    return true;
                }
                #[cfg(feature = "native-net")]
                if self.enable_internet_nat
                    && dst_ip != self.gw_ip
                    && !dst_ip.is_broadcast()
                    && !dst_ip.is_multicast()
                {
                    return self
                        .handle_udp_nat(src_mac, src_ip, src_port, dst_ip, dst_port, payload);
                }
                false
            }
            6 if l4.len() >= 20 => {
                #[cfg(feature = "native-net")]
                if self.mode == GatewayMode::ApServer
                    && self.enable_internet_nat
                    && dst_ip != self.gw_ip
                {
                    let src_port = u16::from_be_bytes([l4[0], l4[1]]);
                    let dst_port = u16::from_be_bytes([l4[2], l4[3]]);
                    let flags = l4[13];
                    if (flags & 0x02) != 0 && (flags & 0x10) == 0 {
                        let key = (src_ip, src_port, dst_ip, dst_port);
                        if !self.tcp_conns.iter().any(|c| c.key == Some(key))
                            && let Some(h) =
                                native::listen_any_ip(&mut self.sockets, dst_ip, dst_port)
                        {
                            let id = self.next_session_id;
                            self.next_session_id += 1;
                            self.tcp_conns.push(native::TcpProxyConn::new_outbound(
                                id, h, key, dst_ip, dst_port,
                            ));
                        }
                    }
                }
                false
            }
            _ => false,
        }
    }

    fn resolve_dns(&self, name: &str) -> Option<Ipv4Addr> {
        if let Some(&ip) = self.dns_overrides.get(&name.to_ascii_lowercase()) {
            return Some(ip);
        }
        #[cfg(feature = "native-net")]
        if self.enable_internet_nat {
            return native::resolve_ipv4_host(name);
        }
        None
    }

    #[cfg(feature = "native-net")]
    fn handle_udp_nat(
        &mut self,
        mcu_mac: [u8; 6],
        mcu_ip: Ipv4Addr,
        mcu_port: u16,
        dst_ip: Ipv4Addr,
        dst_port: u16,
        payload: &[u8],
    ) -> bool {
        let key = (mcu_ip, mcu_port, dst_ip, dst_port);
        if let std::collections::hash_map::Entry::Vacant(e) = self.udp_nat.entry(key) {
            let Ok(socket) = std::net::UdpSocket::bind("0.0.0.0:0") else {
                return true;
            };
            if socket.set_nonblocking(true).is_err() {
                return true;
            }
            e.insert(native::UdpNatEntry {
                socket,
                mcu_mac,
                mcu_ip,
                mcu_port,
                dst_ip,
                dst_port,
            });
        }
        if let Some(entry) = self.udp_nat.get(&key) {
            let _ = entry.socket.send_to(payload, (dst_ip, dst_port));
        }
        true
    }
}
