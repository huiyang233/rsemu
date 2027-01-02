//! Generic virtual RF air medium shared across wireless transceiver peripherals.
//!
//! Transceivers (such as `Nrf24l01`, `Sx1262`, `Sx1280`, `TransparentRadio`) encode their
//! over-the-air frame as an [`RfPacket`] and submit it to [`RfMedium::transmit`]. When
//! [`LinkMedium::sync_time`] advances past `sent_at_ps + airtime_ps`, the medium delivers
//! the packet to peer endpoints with optional:
//! - **Co-channel collision detection** (overlapping air windows on the same frequency)
//! - **Free-space path loss (FSPL) RSSI calculation** from 3D endpoint coordinates and
//!   receiver sensitivity threshold
//! - **Deterministic packet loss**
//! - **Structured RF packet capture & JSON export**

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use rsemu_core::{LinkMedium, SimTimePs};
use serde::{Deserialize, Serialize};

const DEFAULT_RF_SEED: u64 = 0x5253_454D_5552_4631;
/// Two transmissions within +/- 500 kHz are considered co-channel for collision detection.
const CO_CHANNEL_TOLERANCE_HZ: u64 = 500_000;

/// Physical-layer modulation scheme carried by an [`RfPacket`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RfModulation {
    /// 2.4 GHz GFSK (e.g. nRF24L01+, Si24R1).
    Gfsk,
    /// Semtech LoRa chirp spread spectrum (e.g. SX1262, SX1278, SX1280).
    Lora,
    /// Fast Long Range Communication (e.g. SX1280 FLRC / ELRS).
    Flrc,
    /// Generic transparent packet radio (e.g. SiK / EBYTE).
    Transparent,
}

/// 3D spatial position in meters for distance-based path loss (FSPL) RSSI modeling.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct RfPosition {
    pub x_m: f64,
    pub y_m: f64,
    pub z_m: f64,
}

impl RfPosition {
    /// Creates a new 3D position in meters.
    pub const fn new(x_m: f64, y_m: f64, z_m: f64) -> Self {
        Self { x_m, y_m, z_m }
    }

    /// Euclidean distance in meters to `other`.
    pub fn distance_to(self, other: Self) -> f64 {
        let dx = self.x_m - other.x_m;
        let dy = self.y_m - other.y_m;
        let dz = self.z_m - other.z_m;
        (dx * dx + dy * dy + dz * dz).sqrt()
    }
}

/// Generic over-the-air radio packet routed by [`RfMedium`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RfPacket {
    /// Endpoint id returned by [`RfMedium::register_endpoint`].
    pub sender_id: usize,
    /// Center carrier frequency in Hz (e.g. `2_402_000_000` for 2402 MHz).
    pub freq_hz: u64,
    /// Physical modulation scheme.
    pub modulation: RfModulation,
    /// Sync word or destination pipe address bytes (e.g. 5-byte nRF24 TX_ADDR).
    pub sync_word: Vec<u8>,
    /// Raw over-the-air payload bytes.
    pub payload: Vec<u8>,
    /// Transmit power in dBm.
    pub tx_power_dbm: i8,
    /// Virtual timestamp when transmission started.
    pub sent_at_ps: SimTimePs,
    /// Over-the-air duration in picoseconds; receiver sees packet at `sent_at_ps + airtime_ps`.
    pub airtime_ps: SimTimePs,
    /// Computed received signal strength in dBm (filled by [`RfMedium`] before delivery).
    pub rssi_dbm: i8,
    /// True if sender expects a link-layer hardware ACK (e.g. nRF24 Enhanced ShockBurst).
    pub ack_requested: bool,
    /// True if this packet is itself a link-layer hardware ACK frame.
    pub is_ack: bool,
}

/// Delivery outcome recorded in [`RfCaptureRecord`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RfCaptureOutcome {
    Delivered,
    DroppedLoss,
    DroppedCollision,
    DroppedOutOfRange,
}

/// Structured wireless capture record for offline inspection or JSON export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RfCaptureRecord {
    pub seq: u64,
    pub sender_id: usize,
    pub freq_hz: u64,
    pub modulation: RfModulation,
    pub sync_word_hex: String,
    pub payload_hex: String,
    pub tx_power_dbm: i8,
    pub rssi_dbm: i8,
    pub sent_at_ps: SimTimePs,
    pub airtime_ps: SimTimePs,
    pub is_ack: bool,
    pub outcome: RfCaptureOutcome,
}

/// Configuration for [`RfMedium`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RfMediumConfig {
    /// Deterministic packet drop probability in `0.0..=1.0` (`0.0` = lossless).
    pub loss_rate: f64,
    /// Seed for deterministic xorshift64* PRNG when `loss_rate > 0.0`.
    pub seed: u64,
    /// Fallback RSSI in dBm when distance is `< 1 m` (co-located endpoints).
    pub default_rssi_dbm: i8,
    /// Enables co-channel overlapping-airtime collision detection.
    pub enable_collision: bool,
    /// Receiver sensitivity floor in dBm (`None` disables out-of-range dropping).
    pub rx_sensitivity_dbm: Option<i8>,
    /// Enables in-memory RF packet capture for inspection / JSON export.
    pub enable_capture: bool,
}

impl Default for RfMediumConfig {
    fn default() -> Self {
        Self {
            loss_rate: 0.0,
            seed: DEFAULT_RF_SEED,
            default_rssi_dbm: -55,
            enable_collision: false,
            rx_sensitivity_dbm: None,
            enable_capture: false,
        }
    }
}

/// Aggregate packet counters for [`RfMedium`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RfMediumStats {
    pub packets_sent: u64,
    pub packets_delivered: u64,
    pub packets_dropped: u64,
    pub packets_collided: u64,
    pub packets_out_of_range: u64,
}

type RfRxCallback = Box<dyn FnMut(&RfPacket) + Send>;
type RfTickCallback = Box<dyn FnMut(SimTimePs) + Send>;
type RfNextTickCallback = Box<dyn Fn() -> Option<SimTimePs> + Send + Sync>;

struct RfEndpoint {
    on_rx: Option<RfRxCallback>,
    on_tick: Option<RfTickCallback>,
    next_tick: Option<RfNextTickCallback>,
    position: RfPosition,
}

struct InFlightEntry {
    deliver_at: SimTimePs,
    packet: RfPacket,
    collided: bool,
}

struct RfMediumState {
    config: RfMediumConfig,
    now_ps: SimTimePs,
    prng: u64,
    next_capture_seq: u64,
    endpoints: Vec<RfEndpoint>,
    in_flight: VecDeque<InFlightEntry>,
    stats: RfMediumStats,
    capture: Vec<RfCaptureRecord>,
}

impl RfMediumState {
    fn new(config: RfMediumConfig) -> Self {
        let seed = if config.seed == 0 {
            DEFAULT_RF_SEED
        } else {
            config.seed
        };
        Self {
            config,
            now_ps: 0,
            prng: seed,
            next_capture_seq: 1,
            endpoints: Vec::new(),
            in_flight: VecDeque::new(),
            stats: RfMediumStats::default(),
            capture: Vec::new(),
        }
    }

    fn should_drop(&mut self) -> bool {
        let rate = self.config.loss_rate;
        if rate <= 0.0 {
            return false;
        }
        if rate >= 1.0 {
            return true;
        }
        let mut x = self.prng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.prng = x;
        let sample = (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / ((1u64 << 53) as f64);
        sample < rate
    }

    fn compute_rssi_dbm(&self, sender_id: usize, receiver_id: usize, pkt: &RfPacket) -> i8 {
        let Some(tx_pos) = self.endpoints.get(sender_id).map(|e| e.position) else {
            return self.config.default_rssi_dbm;
        };
        let Some(rx_pos) = self.endpoints.get(receiver_id).map(|e| e.position) else {
            return self.config.default_rssi_dbm;
        };
        let dist_m = tx_pos.distance_to(rx_pos);
        if dist_m < 1.0 || pkt.freq_hz == 0 {
            return self.config.default_rssi_dbm;
        }
        let freq_mhz = (pkt.freq_hz as f64) / 1_000_000.0;
        // Free-space path loss: FSPL(dB) = 20*log10(d_m) + 20*log10(f_MHz) - 27.55
        let fspl_db = 20.0 * dist_m.log10() + 20.0 * freq_mhz.log10() - 27.55;
        let rssi = (f64::from(pkt.tx_power_dbm) - fspl_db).round();
        rssi.clamp(-127.0, 20.0) as i8
    }

    fn record_capture(&mut self, pkt: &RfPacket, rssi_dbm: i8, outcome: RfCaptureOutcome) {
        if !self.config.enable_capture {
            return;
        }
        let seq = self.next_capture_seq;
        self.next_capture_seq = self.next_capture_seq.saturating_add(1);
        self.capture.push(RfCaptureRecord {
            seq,
            sender_id: pkt.sender_id,
            freq_hz: pkt.freq_hz,
            modulation: pkt.modulation,
            sync_word_hex: to_hex(&pkt.sync_word),
            payload_hex: to_hex(&pkt.payload),
            tx_power_dbm: pkt.tx_power_dbm,
            rssi_dbm,
            sent_at_ps: pkt.sent_at_ps,
            airtime_ps: pkt.airtime_ps,
            is_ack: pkt.is_ack,
            outcome,
        });
    }
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Shared virtual RF air space implementing [`LinkMedium`].
///
/// Cloneable handle: attach clones to every radio peripheral sharing this air space, and
/// register one clone with `MultiMachine::add_medium`.
#[derive(Clone)]
pub struct RfMedium {
    state: Arc<Mutex<RfMediumState>>,
}

impl Default for RfMedium {
    fn default() -> Self {
        Self::new(RfMediumConfig::default())
    }
}

impl RfMedium {
    /// Creates a new virtual RF air medium.
    pub fn new(config: RfMediumConfig) -> Self {
        Self {
            state: Arc::new(Mutex::new(RfMediumState::new(config))),
        }
    }

    /// Registers a new radio endpoint with a receive callback and returns its id.
    pub fn register_endpoint<F>(&self, on_rx: F) -> usize
    where
        F: FnMut(&RfPacket) + Send + 'static,
    {
        if let Ok(mut s) = self.state.lock() {
            let id = s.endpoints.len();
            s.endpoints.push(RfEndpoint {
                on_rx: Some(Box::new(on_rx)),
                on_tick: None,
                next_tick: None,
                position: RfPosition::default(),
            });
            id
        } else {
            0
        }
    }

    /// Attaches an optional virtual-time tick callback to an endpoint (used for hardware timers
    /// such as nRF24 Enhanced ShockBurst auto-retransmit timeouts).
    pub fn set_endpoint_tick<F>(&self, endpoint_id: usize, on_tick: F)
    where
        F: FnMut(SimTimePs) + Send + 'static,
    {
        if let Ok(mut s) = self.state.lock()
            && let Some(ep) = s.endpoints.get_mut(endpoint_id)
        {
            ep.on_tick = Some(Box::new(on_tick));
        }
    }

    /// Attaches an optional deadline query callback for an endpoint's internal timer so
    /// [`LinkMedium::next_delivery_ps`] wakes global `WFI` fast-forward on time.
    pub fn set_endpoint_next_tick<F>(&self, endpoint_id: usize, next_tick: F)
    where
        F: Fn() -> Option<SimTimePs> + Send + Sync + 'static,
    {
        if let Ok(mut s) = self.state.lock()
            && let Some(ep) = s.endpoints.get_mut(endpoint_id)
        {
            ep.next_tick = Some(Box::new(next_tick));
        }
    }

    /// Updates an endpoint's 3D position in meters for distance-based FSPL RSSI modeling.
    pub fn set_endpoint_position(&self, endpoint_id: usize, pos: RfPosition) {
        if let Ok(mut s) = self.state.lock()
            && let Some(ep) = s.endpoints.get_mut(endpoint_id)
        {
            ep.position = pos;
        }
    }

    /// Enables or disables wireless packet capture at runtime.
    pub fn set_capture_enabled(&self, enabled: bool) {
        if let Ok(mut s) = self.state.lock() {
            s.config.enable_capture = enabled;
        }
    }

    /// Returns a snapshot of captured RF packets.
    pub fn capture_records(&self) -> Vec<RfCaptureRecord> {
        self.state
            .lock()
            .map(|s| s.capture.clone())
            .unwrap_or_default()
    }

    /// Clears the in-memory RF capture buffer.
    pub fn clear_capture(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.capture.clear();
        }
    }

    /// Serializes captured RF packets to pretty-printed JSON (WASM-compatible).
    pub fn export_capture_json(&self) -> Result<String, String> {
        let records = self.capture_records();
        serde_json::to_string_pretty(&records)
            .map_err(|e| format!("failed to serialize RF capture: {e}"))
    }

    /// Returns the medium's current synchronized virtual time in picoseconds.
    pub fn now_ps(&self) -> SimTimePs {
        self.state.lock().map(|s| s.now_ps).unwrap_or(0)
    }

    /// Submits a packet for over-the-air delivery at `sent_at_ps + airtime_ps`.
    pub fn transmit(&self, mut packet: RfPacket) {
        let Ok(mut s) = self.state.lock() else {
            return;
        };
        if packet.sent_at_ps == 0 {
            packet.sent_at_ps = s.now_ps;
        }
        s.stats.packets_sent = s.stats.packets_sent.saturating_add(1);
        if s.should_drop() {
            s.stats.packets_dropped = s.stats.packets_dropped.saturating_add(1);
            let rssi = s.config.default_rssi_dbm;
            s.record_capture(&packet, rssi, RfCaptureOutcome::DroppedLoss);
            return;
        }

        let start_a = packet.sent_at_ps;
        let end_a = start_a.saturating_add(packet.airtime_ps);
        let mut collided = false;

        // Check co-channel airtime overlap against existing in-flight frames.
        if s.config.enable_collision && packet.airtime_ps > 0 {
            for entry in &mut s.in_flight {
                if entry.packet.sender_id == packet.sender_id {
                    continue;
                }
                if entry.packet.freq_hz.abs_diff(packet.freq_hz) <= CO_CHANNEL_TOLERANCE_HZ {
                    let start_b = entry.packet.sent_at_ps;
                    let end_b = entry.deliver_at;
                    if start_a < end_b && start_b < end_a {
                        entry.collided = true;
                        collided = true;
                    }
                }
            }
        }

        let pos = s
            .in_flight
            .iter()
            .position(|e| e.deliver_at > end_a)
            .unwrap_or(s.in_flight.len());
        s.in_flight.insert(
            pos,
            InFlightEntry {
                deliver_at: end_a,
                packet,
                collided,
            },
        );
    }

    /// Delivers all in-flight packets whose `deliver_at <= now_ps` to peer endpoints,
    /// then invokes endpoint timer callbacks at `now_ps`.
    pub fn deliver_due(&self) {
        // Loop because delivering a packet may trigger an immediate ACK whose airtime is 0.
        loop {
            let mut due = Vec::new();
            let (endpoint_count, now_ps, rx_sens) = {
                let Ok(mut s) = self.state.lock() else {
                    return;
                };
                let now = s.now_ps;
                while s.in_flight.front().is_some_and(|e| e.deliver_at <= now) {
                    if let Some(entry) = s.in_flight.pop_front() {
                        due.push(entry);
                    }
                }
                (s.endpoints.len(), now, s.config.rx_sensitivity_dbm)
            };

            if due.is_empty() {
                // Run endpoint tick callbacks once all due deliveries at now_ps have settled.
                for idx in 0..endpoint_count {
                    let tick = self
                        .state
                        .lock()
                        .ok()
                        .and_then(|mut s| s.endpoints.get_mut(idx)?.on_tick.take());
                    if let Some(mut func) = tick {
                        func(now_ps);
                        if let Ok(mut s) = self.state.lock()
                            && let Some(ep) = s.endpoints.get_mut(idx)
                        {
                            ep.on_tick = Some(func);
                        }
                    }
                }
                break;
            }

            for entry in due {
                if entry.collided {
                    if let Ok(mut s) = self.state.lock() {
                        s.stats.packets_collided = s.stats.packets_collided.saturating_add(1);
                        let rssi = s.config.default_rssi_dbm;
                        s.record_capture(&entry.packet, rssi, RfCaptureOutcome::DroppedCollision);
                    }
                    continue;
                }

                let mut delivered_any = false;
                let mut delivered_rssi: Option<i8> = None;
                let mut out_of_range_any = false;
                let mut oor_rssi = entry.packet.rssi_dbm;

                for idx in 0..endpoint_count {
                    if idx == entry.packet.sender_id {
                        continue;
                    }
                    let (rssi, cb) = {
                        let Ok(mut s) = self.state.lock() else {
                            continue;
                        };
                        let rssi = s.compute_rssi_dbm(entry.packet.sender_id, idx, &entry.packet);
                        if let Some(floor) = rx_sens
                            && rssi < floor
                        {
                            out_of_range_any = true;
                            oor_rssi = rssi;
                            continue;
                        }
                        let cb = s.endpoints.get_mut(idx).and_then(|ep| ep.on_rx.take());
                        (rssi, cb)
                    };
                    if let Some(mut func) = cb {
                        let mut delivered_pkt = entry.packet.clone();
                        delivered_pkt.rssi_dbm = rssi;
                        delivered_rssi = Some(rssi);
                        func(&delivered_pkt);
                        delivered_any = true;
                        if let Ok(mut s) = self.state.lock()
                            && let Some(ep) = s.endpoints.get_mut(idx)
                        {
                            ep.on_rx = Some(func);
                        }
                    }
                }

                if let Ok(mut s) = self.state.lock() {
                    if delivered_any {
                        s.stats.packets_delivered = s.stats.packets_delivered.saturating_add(1);
                        s.record_capture(
                            &entry.packet,
                            delivered_rssi.unwrap_or(entry.packet.rssi_dbm),
                            RfCaptureOutcome::Delivered,
                        );
                    } else if out_of_range_any {
                        s.stats.packets_out_of_range =
                            s.stats.packets_out_of_range.saturating_add(1);
                        s.record_capture(
                            &entry.packet,
                            oor_rssi,
                            RfCaptureOutcome::DroppedOutOfRange,
                        );
                    } else {
                        let rssi = s.config.default_rssi_dbm;
                        s.record_capture(&entry.packet, rssi, RfCaptureOutcome::DroppedOutOfRange);
                    }
                }
            }
        }
    }

    /// Returns a snapshot of packet statistics.
    pub fn stats(&self) -> RfMediumStats {
        self.state
            .lock()
            .map(|s| s.stats.clone())
            .unwrap_or_default()
    }
}

impl LinkMedium for RfMedium {
    fn sync_time(&mut self, now_ps: SimTimePs) {
        if let Ok(mut s) = self.state.lock() {
            s.now_ps = now_ps;
        }
        self.deliver_due();
    }

    fn next_delivery_ps(&self) -> Option<SimTimePs> {
        let s = self.state.lock().ok()?;
        let mut earliest = s.in_flight.front().map(|e| e.deliver_at);
        for ep in &s.endpoints {
            if let Some(f) = &ep.next_tick
                && let Some(t) = f()
            {
                earliest = Some(earliest.map_or(t, |cur| cur.min(t)));
            }
        }
        earliest
    }

    fn reset(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            s.now_ps = 0;
            s.in_flight.clear();
            s.stats = RfMediumStats::default();
            s.capture.clear();
            s.next_capture_seq = 1;
            s.prng = if s.config.seed == 0 {
                DEFAULT_RF_SEED
            } else {
                s.config.seed
            };
        }
    }
}
