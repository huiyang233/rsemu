//! Declarative multi-board / multi-chip topology schema and assembly builder.
//!
//! Existing standalone board manifests (e.g. `configs/boards/esp32c3-devkit.json`) remain
//! untouched; a topology JSON simply references those boards (or SoC names directly) and
//! declares the inter-board [`LinkConfig`] layer connecting their UART, GPIO, and future
//! RF/network endpoints.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use rsemu_core::{FirmwareLoader, MultiMachine, us_to_ps};
use rsemu_net::{WifiAirMedium, WifiLanConfig, WifiLanSwitch};
use rsemu_peripherals::{
    GpioWire, GpioWireHandle, Nrf24Config, Nrf24Handle, Nrf24l01, PinMapping, RfMedium,
    RfMediumConfig, RfPosition, Sx1262, Sx1262Config, Sx1262Handle, Sx1280, Sx1280Config,
    Sx1280Handle, TransparentRadio, TransparentRadioConfig, UartCrossLink, UartLinkConfig,
    VirtualUart, VirtualUartHandle,
};
use serde::{Deserialize, Serialize};

use crate::builder::{BoardDevices, BoardHandles, CpuEngine, SocBuilder};
use crate::schema::{SocArchConfig, parse_u64_addr};

/// Default synchronization window between linked boards (`100 us`).
const DEFAULT_SYNC_QUANTUM_US: u64 = 100;
/// Default maximum virtual simulation duration (`2000 ms`).
const DEFAULT_MAX_SIM_MS: u64 = 2000;

/// Minimal subset of an existing standalone board JSON (`configs/boards/*.json`) read by
/// [`TopologyBuilder`] so board files can be referenced without modification.
#[derive(Debug, Clone, Deserialize)]
struct BoardManifestRef {
    #[serde(default)]
    soc: Option<String>,
    #[serde(default)]
    firmware: Option<String>,
    #[serde(default)]
    peripherals: Vec<BoardPeripheralRef>,
}

#[derive(Debug, Clone, Deserialize)]
struct BoardPeripheralRef {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    bus: String,
}

/// Top-level multi-board topology configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopologyConfig {
    /// Human-readable topology name.
    pub name: String,
    /// Synchronization window between boards in microseconds.
    #[serde(default = "default_sync_quantum_us")]
    pub sync_quantum_us: u64,
    /// Maximum virtual time to run in milliseconds.
    #[serde(default = "default_max_sim_ms")]
    pub max_sim_ms: u64,
    /// Board/chip nodes participating in this topology.
    pub nodes: Vec<TopologyNodeConfig>,
    /// Inter-board links connecting node peripherals.
    #[serde(default)]
    pub links: Vec<LinkConfig>,
    /// Optional per-node automated verification assertions (keyed by node `id`).
    #[serde(default)]
    pub expect: HashMap<String, NodeExpectation>,
}

fn default_sync_quantum_us() -> u64 {
    DEFAULT_SYNC_QUANTUM_US
}

fn default_max_sim_ms() -> u64 {
    DEFAULT_MAX_SIM_MS
}

/// One board/chip node inside a [`TopologyConfig`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopologyNodeConfig {
    /// Unique identifier for this node within the topology (e.g. `"fc"`, `"comm"`).
    pub id: String,
    /// Optional path to a standalone board JSON (e.g. `"configs/boards/esp32c3-devkit.json"`).
    #[serde(default)]
    pub board: Option<String>,
    /// Optional SoC name or JSON path (overrides `board.soc` when both are set).
    #[serde(default)]
    pub soc: Option<String>,
    /// Optional firmware ELF/BIN path (overrides `board.firmware` when both are set).
    #[serde(default, alias = "firmware", alias = "bin")]
    pub elf: Option<String>,
    /// Optional UART peripheral used as text console (defaults to the board's `uart_console`).
    #[serde(default)]
    pub uart_console: Option<String>,
    /// Optional explicit load address for raw `.bin` images (hex or decimal string).
    #[serde(default)]
    pub load_addr: Option<String>,
    /// Optional initial stack pointer override (hex or decimal string).
    #[serde(default)]
    pub init_sp: Option<String>,
}

/// UART endpoint reference (`node` + `uart` peripheral name, e.g. `USART2` or `UART1`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UartEndpointRef {
    pub node: String,
    pub uart: String,
}

/// GPIO endpoint reference (`node` + `port` peripheral name + `pin` index).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GpioEndpointRef {
    pub node: String,
    /// Peripheral name (e.g. `"GPIOA"`, `"GPIOB"`, or `"GPIO"` on ESP32).
    pub port: String,
    /// Pin number within the port (`0..=15` on STM32, `0..=48` on ESP32).
    pub pin: u8,
}

/// GPIO pin reference within a single node (`port` peripheral name + `pin` index).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalPinRef {
    /// Peripheral name (e.g. `"GPIOA"`, `"GPIOB"`, or `"GPIO"` on ESP32).
    pub port: String,
    /// Pin index within the port.
    pub pin: u8,
}

/// RF transceiver endpoint attached to a node inside a [`LinkConfig::Rf`] link.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RfEndpointRef {
    /// Node id in `TopologyConfig::nodes`.
    pub node: String,
    /// Radio transceiver model (`"nrf24l01"`, `"sx1262"`, `"sx1280"`, `"transparent_uart"`).
    #[serde(default = "default_rf_kind")]
    pub kind: String,
    /// SPI peripheral name on the MCU (required for SPI radios: `nrf24l01`, `sx1262`, `sx1280`).
    #[serde(default)]
    pub spi: Option<String>,
    /// UART peripheral name on the MCU (required for `transparent_uart` radios).
    #[serde(default)]
    pub uart: Option<String>,
    /// Optional `CE` (Chip Enable) GPIO pin (`nrf24l01`).
    #[serde(default)]
    pub ce: Option<LocalPinRef>,
    /// Optional `CSN` (active-low Chip Select) GPIO pin.
    #[serde(default)]
    pub csn: Option<LocalPinRef>,
    /// Optional `IRQ` / `DIO1` interrupt GPIO pin driven into the MCU.
    #[serde(default)]
    pub irq: Option<LocalPinRef>,
    /// Optional carrier frequency in Hz (`transparent_uart`).
    #[serde(default)]
    pub freq_hz: Option<u64>,
    /// Optional network ID byte (`transparent_uart`, default `0x19`).
    #[serde(default)]
    pub net_id: Option<u8>,
    /// Optional over-the-air baud rate (`transparent_uart`, default `64000`).
    #[serde(default)]
    pub baud: Option<u32>,
    /// Optional 3D position `[x_m, y_m, z_m]` in meters for FSPL distance RSSI modeling.
    #[serde(default)]
    pub position_m: Option<[f64; 3]>,
}

fn default_rf_kind() -> String {
    "nrf24l01".to_string()
}

fn default_wifi_ssid() -> String {
    "rsemu-lan".to_string()
}

fn default_wifi_channel() -> u8 {
    1
}

fn default_wifi_rssi() -> i8 {
    -45
}

/// Declarative inter-board link definition.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LinkConfig {
    /// Bidirectional UART cross-link (A TX -> B RX, B TX -> A RX) with optional delay/loss.
    Uart {
        a: UartEndpointRef,
        b: UartEndpointRef,
        /// Optional baud rate used to derive per-byte propagation delay when `latency_us` is unset.
        #[serde(default)]
        baud: Option<u32>,
        /// Optional explicit propagation delay in microseconds (overrides `baud` latency).
        #[serde(default)]
        latency_us: Option<u64>,
        /// Optional deterministic byte drop rate in `0.0..=1.0`.
        #[serde(default)]
        loss_rate: Option<f64>,
        /// Optional PRNG seed for deterministic loss injection.
        #[serde(default)]
        seed: Option<u64>,
    },
    /// Directional GPIO wire (source output pin drives target input pin).
    Gpio {
        from: GpioEndpointRef,
        to: GpioEndpointRef,
        /// Invert logic level between source and target.
        #[serde(default)]
        invert: bool,
    },
    /// Shared virtual RF air space connecting SPI radio transceivers (e.g. `nrf24l01`).
    Rf {
        /// Radio endpoints participating in this shared RF air space.
        endpoints: Vec<RfEndpointRef>,
        /// Optional deterministic packet drop probability in `0.0..=1.0`.
        #[serde(default)]
        loss_rate: Option<f64>,
        /// Optional PRNG seed for deterministic packet loss.
        #[serde(default)]
        seed: Option<u64>,
        /// Enables co-channel overlapping-airtime collision detection.
        #[serde(default)]
        enable_collision: bool,
        /// Optional receiver sensitivity floor in dBm (packets below this RSSI are dropped).
        #[serde(default)]
        rx_sensitivity_dbm: Option<i8>,
        /// Enables in-memory RF packet capture for inspection/export.
        #[serde(default)]
        enable_capture: bool,
    },
    /// Shared virtual Wi-Fi AP + L2 Ethernet switch connecting multiple Wi-Fi MCUs (TCP/UDP).
    WifiLan {
        /// Node ids participating in this virtual Wi-Fi LAN.
        nodes: Vec<String>,
        /// Virtual AP SSID (defaults to `"rsemu-lan"`).
        #[serde(default = "default_wifi_ssid")]
        ssid: String,
        /// 2.4 GHz channel (defaults to `1`).
        #[serde(default = "default_wifi_channel")]
        channel: u8,
        /// Optional WPA2-PSK passphrase (`None` = Open network).
        #[serde(default)]
        password: Option<String>,
    },
    /// Shared raw 802.11 air channel for direct MCU SoftAP <-> MCU STA or ESP-NOW.
    WifiAir {
        /// Node ids sharing this raw 802.11 air channel.
        nodes: Vec<String>,
        /// Simulated RSSI in dBm (defaults to `-45`).
        #[serde(default = "default_wifi_rssi")]
        rssi: i8,
    },
}

/// Per-node expected output assertions for CLI regression verification.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NodeExpectation {
    /// Substrings that must appear in this node's console UART TX output.
    #[serde(default)]
    pub uart_contains: Vec<String>,
}

/// Assembled live multi-board simulation ready to execute.
pub struct AssembledTopology {
    pub config: TopologyConfig,
    pub multi: MultiMachine,
    pub consoles: HashMap<String, VirtualUartHandle>,
    pub handles: HashMap<String, BoardHandles>,
    pub uart_links: Vec<UartCrossLink>,
    pub gpio_wires: Vec<GpioWireHandle>,
    pub rf_media: Vec<RfMedium>,
    pub nrf24_handles: Vec<(String, Nrf24Handle)>,
    pub sx1262_handles: Vec<(String, Sx1262Handle)>,
    pub sx1280_handles: Vec<(String, Sx1280Handle)>,
    pub wifi_lans: Vec<WifiLanSwitch>,
    pub wifi_airs: Vec<WifiAirMedium>,
}

/// Parses and assembles a [`TopologyConfig`] into an [`AssembledTopology`].
pub struct TopologyBuilder;

impl TopologyBuilder {
    /// Parses a [`TopologyConfig`] from a JSON string (WASM-friendly).
    pub fn load_str(raw: &str) -> Result<TopologyConfig, String> {
        serde_json::from_str(raw).map_err(|e| format!("failed to parse topology config: {e}"))
    }

    /// Loads a [`TopologyConfig`] JSON file from disk.
    pub fn load(path: &Path) -> Result<TopologyConfig, String> {
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("failed to read topology '{}': {e}", path.display()))?;
        Self::load_str(&raw)
            .map_err(|e| format!("failed to parse topology '{}': {e}", path.display()))
    }

    /// Resolves a SoC short name (e.g. `"stm32f407vg"`, `"esp32c3"`) or file path to its JSON.
    pub fn resolve_soc_path(soc: &str) -> Result<PathBuf, String> {
        let direct = Path::new(soc);
        if direct.exists() {
            return Ok(direct.to_path_buf());
        }
        let stem = soc.strip_suffix(".json").unwrap_or(soc);
        let candidates = [
            PathBuf::from(format!("configs/soc/esp32/{stem}.json")),
            PathBuf::from(format!("configs/soc/stm32f1/{stem}.json")),
            PathBuf::from(format!("configs/soc/stm32f4/{stem}.json")),
            PathBuf::from(format!("configs/soc/stm32g4/{stem}.json")),
            PathBuf::from(format!("configs/soc/{stem}.json")),
        ];
        for cand in candidates {
            if cand.exists() {
                return Ok(cand);
            }
        }
        Err(format!("SoC config '{soc}' not found under configs/soc/"))
    }

    /// Assembles all boards, firmware images, and inter-board links into a live [`AssembledTopology`].
    pub fn build(config: TopologyConfig, engine: CpuEngine) -> Result<AssembledTopology, String> {
        if config.nodes.is_empty() {
            return Err("topology must declare at least one node".to_string());
        }

        // Validate unique node IDs and resolve optional standalone board references.
        let mut node_specs: Vec<ResolvedNodeSpec> = Vec::with_capacity(config.nodes.len());
        let mut node_devices: HashMap<String, BoardDevices> = HashMap::new();
        let mut consoles: HashMap<String, VirtualUartHandle> = HashMap::new();

        for node in &config.nodes {
            if node.id.is_empty() {
                return Err("topology node id must not be empty".to_string());
            }
            if node_devices.contains_key(&node.id) {
                return Err(format!("duplicate topology node id '{}'", node.id));
            }

            let board_ref = if let Some(board_path) = &node.board {
                let raw = fs::read_to_string(board_path)
                    .map_err(|e| format!("failed to read board '{}': {e}", board_path))?;
                let parsed: BoardManifestRef = serde_json::from_str(&raw)
                    .map_err(|e| format!("failed to parse board '{}': {e}", board_path))?;
                Some(parsed)
            } else {
                None
            };

            let soc = node
                .soc
                .clone()
                .or_else(|| board_ref.as_ref().and_then(|b| b.soc.clone()))
                .ok_or_else(|| {
                    format!(
                        "node '{}' must specify 'soc' or a 'board' manifest containing 'soc'",
                        node.id
                    )
                })?;

            let elf = node
                .elf
                .clone()
                .or_else(|| board_ref.as_ref().and_then(|b| b.firmware.clone()))
                .ok_or_else(|| {
                    format!(
                        "node '{}' must specify 'elf' or a 'board' manifest containing 'firmware'",
                        node.id
                    )
                })?;

            let uart_console = node.uart_console.clone().or_else(|| {
                board_ref.as_ref().and_then(|b| {
                    b.peripherals
                        .iter()
                        .find(|p| p.kind == "uart_console" && !p.bus.is_empty())
                        .map(|p| p.bus.clone())
                })
            });

            let mut devices = BoardDevices::default();
            if let Some(console_bus) = &uart_console {
                let uart = VirtualUart::new();
                consoles.insert(node.id.clone(), uart.handle());
                devices.uarts.insert(console_bus.clone(), Box::new(uart));
            }

            node_devices.insert(node.id.clone(), devices);
            node_specs.push(ResolvedNodeSpec {
                id: node.id.clone(),
                soc,
                elf,
                load_addr: node.load_addr.clone(),
                init_sp: node.init_sp.clone(),
            });
        }

        // Wire inter-board links onto BoardDevices before building each SimMachine.
        let mut uart_links: Vec<UartCrossLink> = Vec::new();
        let mut pending_gpio_wires: Vec<(GpioWireHandle, GpioEndpointRef)> = Vec::new();
        let mut rf_media: Vec<RfMedium> = Vec::new();
        let mut nrf24_handles: Vec<(String, Nrf24Handle)> = Vec::new();
        let mut sx1262_handles: Vec<(String, Sx1262Handle)> = Vec::new();
        let mut sx1280_handles: Vec<(String, Sx1280Handle)> = Vec::new();
        let mut pending_rf_irqs: Vec<(PendingRfIrq, GpioEndpointRef)> = Vec::new();
        let mut wifi_lans: Vec<WifiLanSwitch> = Vec::new();
        let mut wifi_airs: Vec<WifiAirMedium> = Vec::new();

        for link in &config.links {
            match link {
                LinkConfig::Uart {
                    a,
                    b,
                    baud,
                    latency_us,
                    loss_rate,
                    seed,
                } => {
                    let mut cfg = baud.map(UartLinkConfig::from_baud).unwrap_or_default();
                    if let Some(us) = latency_us {
                        cfg.latency_ps = us_to_ps(*us);
                    }
                    if let Some(rate) = loss_rate {
                        cfg.loss_rate = *rate;
                    }
                    if let Some(s) = seed {
                        cfg.seed = *s;
                    }
                    let cross = UartCrossLink::new(cfg);

                    let dev_a = node_devices
                        .get_mut(&a.node)
                        .ok_or_else(|| format!("UART link references unknown node '{}'", a.node))?;
                    if dev_a.uarts.contains_key(&a.uart) {
                        return Err(format!(
                            "UART '{}:{}' is already bound (console or another link)",
                            a.node, a.uart
                        ));
                    }
                    dev_a
                        .uarts
                        .insert(a.uart.clone(), Box::new(cross.endpoint_a()));

                    let dev_b = node_devices
                        .get_mut(&b.node)
                        .ok_or_else(|| format!("UART link references unknown node '{}'", b.node))?;
                    if dev_b.uarts.contains_key(&b.uart) {
                        return Err(format!(
                            "UART '{}:{}' is already bound (console or another link)",
                            b.node, b.uart
                        ));
                    }
                    dev_b
                        .uarts
                        .insert(b.uart.clone(), Box::new(cross.endpoint_b()));

                    uart_links.push(cross);
                }
                LinkConfig::Gpio { from, to, invert } => {
                    if !node_devices.contains_key(&to.node) {
                        return Err(format!(
                            "GPIO link references unknown target node '{}'",
                            to.node
                        ));
                    }
                    let dev_from = node_devices.get_mut(&from.node).ok_or_else(|| {
                        format!("GPIO link references unknown source node '{}'", from.node)
                    })?;
                    let (wire, handle) = GpioWire::new(None, from.pin, *invert);
                    dev_from
                        .gpio_listeners
                        .entry(from.port.clone())
                        .or_default()
                        .push((Some(from.pin), Box::new(wire)));
                    pending_gpio_wires.push((handle, to.clone()));
                }
                LinkConfig::Rf {
                    endpoints,
                    loss_rate,
                    seed,
                    enable_collision,
                    rx_sensitivity_dbm,
                    enable_capture,
                } => {
                    let mut rf_cfg = RfMediumConfig {
                        enable_collision: *enable_collision,
                        rx_sensitivity_dbm: *rx_sensitivity_dbm,
                        enable_capture: *enable_capture,
                        ..RfMediumConfig::default()
                    };
                    if let Some(rate) = loss_rate {
                        rf_cfg.loss_rate = *rate;
                    }
                    if let Some(s) = seed {
                        rf_cfg.seed = *s;
                    }
                    let medium = RfMedium::new(rf_cfg);
                    for (ep_idx, ep) in endpoints.iter().enumerate() {
                        let dev = node_devices.get_mut(&ep.node).ok_or_else(|| {
                            format!("RF link references unknown node '{}'", ep.node)
                        })?;
                        let kind = ep.kind.to_ascii_lowercase();
                        match kind.as_str() {
                            "nrf24l01" => {
                                let spi = ep.spi.as_deref().ok_or_else(|| {
                                    format!("nrf24l01 endpoint on '{}' missing 'spi'", ep.node)
                                })?;
                                if dev.spi_slaves.contains_key(spi) {
                                    return Err(format!(
                                        "SPI '{}:{spi}' is already bound to another device",
                                        ep.node
                                    ));
                                }
                                let nrf_cfg = Nrf24Config {
                                    ce_pin: ep.ce.as_ref().map(local_pin_to_mapping),
                                    csn_pin: ep.csn.as_ref().map(local_pin_to_mapping),
                                };
                                let radio = Nrf24l01::new(medium.clone(), nrf_cfg);
                                let handle = radio.handle();
                                if let Some(ce) = &ep.ce {
                                    dev.gpio_listeners
                                        .entry(ce.port.clone())
                                        .or_default()
                                        .push((Some(ce.pin), Box::new(radio.clone())));
                                }
                                if let Some(csn) = &ep.csn {
                                    dev.gpio_listeners
                                        .entry(csn.port.clone())
                                        .or_default()
                                        .push((Some(csn.pin), Box::new(radio.clone())));
                                }
                                dev.spi_slaves.insert(spi.to_string(), Box::new(radio));
                                if let Some(irq) = &ep.irq {
                                    pending_rf_irqs.push((
                                        PendingRfIrq::Nrf24(handle.clone()),
                                        GpioEndpointRef {
                                            node: ep.node.clone(),
                                            port: irq.port.clone(),
                                            pin: irq.pin,
                                        },
                                    ));
                                }
                                nrf24_handles.push((ep.node.clone(), handle));
                            }
                            "sx1262" => {
                                let spi = ep.spi.as_deref().ok_or_else(|| {
                                    format!("sx1262 endpoint on '{}' missing 'spi'", ep.node)
                                })?;
                                if dev.spi_slaves.contains_key(spi) {
                                    return Err(format!(
                                        "SPI '{}:{spi}' is already bound to another device",
                                        ep.node
                                    ));
                                }
                                let cfg = Sx1262Config {
                                    csn_pin: ep.csn.as_ref().map(local_pin_to_mapping),
                                };
                                let radio = Sx1262::new(medium.clone(), cfg);
                                let handle = radio.handle();
                                if let Some(csn) = &ep.csn {
                                    dev.gpio_listeners
                                        .entry(csn.port.clone())
                                        .or_default()
                                        .push((Some(csn.pin), Box::new(radio.clone())));
                                }
                                dev.spi_slaves.insert(spi.to_string(), Box::new(radio));
                                if let Some(irq) = &ep.irq {
                                    pending_rf_irqs.push((
                                        PendingRfIrq::Sx1262(handle.clone()),
                                        GpioEndpointRef {
                                            node: ep.node.clone(),
                                            port: irq.port.clone(),
                                            pin: irq.pin,
                                        },
                                    ));
                                }
                                sx1262_handles.push((ep.node.clone(), handle));
                            }
                            "sx1280" => {
                                let spi = ep.spi.as_deref().ok_or_else(|| {
                                    format!("sx1280 endpoint on '{}' missing 'spi'", ep.node)
                                })?;
                                if dev.spi_slaves.contains_key(spi) {
                                    return Err(format!(
                                        "SPI '{}:{spi}' is already bound to another device",
                                        ep.node
                                    ));
                                }
                                let cfg = Sx1280Config {
                                    csn_pin: ep.csn.as_ref().map(local_pin_to_mapping),
                                };
                                let radio = Sx1280::new(medium.clone(), cfg);
                                let handle = radio.handle();
                                if let Some(csn) = &ep.csn {
                                    dev.gpio_listeners
                                        .entry(csn.port.clone())
                                        .or_default()
                                        .push((Some(csn.pin), Box::new(radio.clone())));
                                }
                                dev.spi_slaves.insert(spi.to_string(), Box::new(radio));
                                if let Some(irq) = &ep.irq {
                                    pending_rf_irqs.push((
                                        PendingRfIrq::Sx1280(handle.clone()),
                                        GpioEndpointRef {
                                            node: ep.node.clone(),
                                            port: irq.port.clone(),
                                            pin: irq.pin,
                                        },
                                    ));
                                }
                                sx1280_handles.push((ep.node.clone(), handle));
                            }
                            "transparent_uart" => {
                                let uart = ep.uart.as_deref().ok_or_else(|| {
                                    format!(
                                        "transparent_uart endpoint on '{}' missing 'uart'",
                                        ep.node
                                    )
                                })?;
                                if dev.uarts.contains_key(uart) {
                                    return Err(format!(
                                        "UART '{}:{uart}' is already bound to another device",
                                        ep.node
                                    ));
                                }
                                let mut cfg = TransparentRadioConfig::default();
                                if let Some(f) = ep.freq_hz {
                                    cfg.freq_hz = f;
                                }
                                if let Some(id) = ep.net_id {
                                    cfg.net_id = vec![id];
                                }
                                if let Some(b) = ep.baud {
                                    cfg.air_baud = b;
                                }
                                let radio = TransparentRadio::new(medium.clone(), cfg);
                                dev.uarts.insert(uart.to_string(), Box::new(radio));
                            }
                            other => {
                                return Err(format!(
                                    "unsupported RF transceiver kind '{other}' on node '{}'",
                                    ep.node
                                ));
                            }
                        }
                        if let Some([x, y, z]) = ep.position_m {
                            medium.set_endpoint_position(ep_idx, RfPosition::new(x, y, z));
                        }
                    }
                    rf_media.push(medium);
                }
                LinkConfig::WifiLan {
                    nodes,
                    ssid,
                    channel,
                    password,
                } => {
                    let lan = WifiLanSwitch::new(WifiLanConfig {
                        ssid: ssid.clone(),
                        channel: *channel,
                        password: password.clone(),
                        ..WifiLanConfig::default()
                    })?;
                    for node_id in nodes {
                        let dev = node_devices.get_mut(node_id).ok_or_else(|| {
                            format!("wifi_lan link references unknown node '{node_id}'")
                        })?;
                        if dev.wifi.contains_key("WIFI_MAC") {
                            return Err(format!(
                                "node '{node_id}' WIFI_MAC is already bound to another Wi-Fi link"
                            ));
                        }
                        dev.wifi
                            .insert("WIFI_MAC".to_string(), Box::new(lan.add_station()));
                    }
                    wifi_lans.push(lan);
                }
                LinkConfig::WifiAir { nodes, rssi } => {
                    let air = WifiAirMedium::new(*rssi);
                    for node_id in nodes {
                        let dev = node_devices.get_mut(node_id).ok_or_else(|| {
                            format!("wifi_air link references unknown node '{node_id}'")
                        })?;
                        if dev.wifi.contains_key("WIFI_MAC") {
                            return Err(format!(
                                "node '{node_id}' WIFI_MAC is already bound to another Wi-Fi link"
                            ));
                        }
                        dev.wifi
                            .insert("WIFI_MAC".to_string(), Box::new(air.add_node()));
                    }
                    wifi_airs.push(air);
                }
            }
        }

        // Build each SoC machine, load firmware, and register in MultiMachine.
        let mut multi = MultiMachine::new(us_to_ps(config.sync_quantum_us.max(1)));
        for link in &uart_links {
            multi.add_medium(Box::new(link.clone()));
        }
        for medium in &rf_media {
            multi.add_medium(Box::new(medium.clone()));
        }
        for lan in &wifi_lans {
            multi.add_medium(Box::new(lan.clone()));
        }
        for air in &wifi_airs {
            multi.add_medium(Box::new(air.clone()));
        }

        let mut all_handles: HashMap<String, BoardHandles> = HashMap::new();
        for spec in node_specs {
            let soc_path = Self::resolve_soc_path(&spec.soc)?;
            let soc_cfg = SocBuilder::load_config(&soc_path)?;
            let svd_xml = soc_cfg.svd_file.as_ref().and_then(|file| {
                let candidates = [
                    PathBuf::from(file),
                    PathBuf::from("configs/svd").join(file),
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../../configs/svd")
                        .join(file),
                ];
                candidates
                    .into_iter()
                    .find_map(|p| fs::read_to_string(p).ok())
            });
            let devices = node_devices.remove(&spec.id).unwrap_or_default();
            let (mut machine, handles) =
                SocBuilder::build_with_engine(&soc_cfg, svd_xml.as_deref(), devices, engine)?;

            let load_addr = match &spec.load_addr {
                Some(s) => parse_u64_addr(s)?,
                None => parse_u64_addr(&soc_cfg.entry_addr)?,
            };
            let image = FirmwareLoader::load_file(&spec.elf, load_addr)?;
            for seg in image.segments() {
                machine
                    .address_space_mut()
                    .load_bytes(seg.load_address, &seg.bytes)?;
            }
            SocBuilder::apply_initial_words(&soc_cfg, machine.address_space_mut())?;
            SocBuilder::apply_esp32_image_header(&soc_cfg, &image, machine.address_space_mut())?;
            if (soc_cfg.arch == SocArchConfig::Riscv32 || soc_cfg.arch == SocArchConfig::Xtensa)
                && spec.load_addr.is_none()
                && let Some(ep) = image.entry_point()
            {
                machine.set_entry_addr(ep);
            }
            if let Some(sp_str) = &spec.init_sp {
                let sp = parse_u64_addr(sp_str)?;
                let sp_reg = match soc_cfg.arch {
                    SocArchConfig::Riscv32 => 2,
                    SocArchConfig::Xtensa => 1,
                    SocArchConfig::ArmM => 13,
                };
                machine.set_initial_sp(sp_reg, sp);
            }

            multi.add_node(spec.id.clone(), machine)?;
            all_handles.insert(spec.id, handles);
        }

        // Bind target GPIO input handles for all GPIO wires now that all nodes are built.
        let mut gpio_wires = Vec::with_capacity(pending_gpio_wires.len());
        for (handle, target) in pending_gpio_wires {
            let target_handles = all_handles.get(&target.node).ok_or_else(|| {
                format!("GPIO link target node '{}' missing handles", target.node)
            })?;
            if let Some(stm32_in) = target_handles.stm32_gpio_inputs.get(&target.port).cloned() {
                let pin = target.pin;
                handle.set_sink(move |level| stm32_in.set_pin(pin, level));
            } else if let Some(esp_in) = target_handles.esp32_gpio_inputs.get(&target.port).cloned()
            {
                let pin = target.pin;
                handle.set_sink(move |level| esp_in.set_pin(pin, level));
            } else {
                return Err(format!(
                    "GPIO link target '{}:{}' has no matching GPIO input peripheral",
                    target.node, target.port
                ));
            }
            gpio_wires.push(handle);
        }

        // Bind target GPIO input handles for RF IRQ / DIO1 outputs.
        for (pending, target) in pending_rf_irqs {
            let target_handles = all_handles
                .get(&target.node)
                .ok_or_else(|| format!("RF IRQ target node '{}' missing handles", target.node))?;
            let pin = target.pin;
            let sink: Box<dyn FnMut(bool) + Send> = if let Some(stm32_in) =
                target_handles.stm32_gpio_inputs.get(&target.port).cloned()
            {
                Box::new(move |level| stm32_in.set_pin(pin, level))
            } else if let Some(esp_in) = target_handles.esp32_gpio_inputs.get(&target.port).cloned()
            {
                Box::new(move |level| esp_in.set_pin(pin, level))
            } else {
                return Err(format!(
                    "RF IRQ target '{}:{}' has no matching GPIO input peripheral",
                    target.node, target.port
                ));
            };
            match pending {
                PendingRfIrq::Nrf24(h) => h.set_irq_sink(sink),
                PendingRfIrq::Sx1262(h) => h.set_dio1_sink(sink),
                PendingRfIrq::Sx1280(h) => h.set_dio1_sink(sink),
            }
        }

        multi.reset()?;

        Ok(AssembledTopology {
            config,
            multi,
            consoles,
            handles: all_handles,
            uart_links,
            gpio_wires,
            rf_media,
            nrf24_handles,
            sx1262_handles,
            sx1280_handles,
            wifi_lans,
            wifi_airs,
        })
    }
}

enum PendingRfIrq {
    Nrf24(Nrf24Handle),
    Sx1262(Sx1262Handle),
    Sx1280(Sx1280Handle),
}

fn local_pin_to_mapping(pin: &LocalPinRef) -> PinMapping {
    let port = if pin.port.eq_ignore_ascii_case("GPIO") {
        // ESP32 single GPIO peripheral emits port character `'0'`.
        "0".to_string()
    } else {
        pin.port
            .chars()
            .last()
            .map(|c| c.to_ascii_uppercase().to_string())
            .unwrap_or_else(|| "A".to_string())
    };
    PinMapping::new(port, pin.pin)
}

struct ResolvedNodeSpec {
    id: String,
    soc: String,
    elf: String,
    load_addr: Option<String>,
    init_sp: Option<String>,
}
