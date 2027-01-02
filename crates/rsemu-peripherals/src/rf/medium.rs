//! Generic virtual RF air medium shared across wireless transceiver peripherals.
//!
//! Transceivers (such as `Nrf24l01`, `Sx1280`, `Sx1262`) encode their over-the-air frame as
//! an [`RfPacket`] and submit it to [`RfMedium::transmit`]. When [`LinkMedium::sync_time`]
//! advances past `sent_at_ps + airtime_ps`, the medium delivers the packet to all other
//! registered endpoints (subject to optional deterministic packet loss).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use rsemu_core::{LinkMedium, SimTimePs};

const DEFAULT_RF_SEED: u64 = 0x5253_454D_5552_4631;

/// Physical-layer modulation scheme carried by an [`RfPacket`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
}

/// Configuration for [`RfMedium`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RfMediumConfig {
    /// Deterministic packet drop probability in `0.0..=1.0` (`0.0` = lossless).
    pub loss_rate: f64,
    /// Seed for deterministic xorshift64* PRNG when `loss_rate > 0.0`.
    pub seed: u64,
    /// Simulated received signal strength in dBm.
    pub default_rssi_dbm: i8,
}

impl Default for RfMediumConfig {
    fn default() -> Self {
        Self {
            loss_rate: 0.0,
            seed: DEFAULT_RF_SEED,
            default_rssi_dbm: -55,
        }
    }
}

/// Aggregate packet counters for [`RfMedium`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RfMediumStats {
    pub packets_sent: u64,
    pub packets_delivered: u64,
    pub packets_dropped: u64,
}

type RfRxCallback = Box<dyn FnMut(&RfPacket) + Send>;

struct RfEndpoint {
    on_rx: Option<RfRxCallback>,
}

struct RfMediumState {
    config: RfMediumConfig,
    now_ps: SimTimePs,
    prng: u64,
    endpoints: Vec<RfEndpoint>,
    in_flight: VecDeque<(SimTimePs, RfPacket)>,
    stats: RfMediumStats,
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
            endpoints: Vec::new(),
            in_flight: VecDeque::new(),
            stats: RfMediumStats::default(),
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

    /// Registers a new radio endpoint with an optional receive callback and returns its id.
    pub fn register_endpoint<F>(&self, on_rx: F) -> usize
    where
        F: FnMut(&RfPacket) + Send + 'static,
    {
        if let Ok(mut s) = self.state.lock() {
            let id = s.endpoints.len();
            s.endpoints.push(RfEndpoint {
                on_rx: Some(Box::new(on_rx)),
            });
            id
        } else {
            0
        }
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
            return;
        }
        let deliver_at = packet.sent_at_ps.saturating_add(packet.airtime_ps);
        // Keep queue ordered by deliver_at for O(1) next_delivery_ps().
        let pos = s
            .in_flight
            .iter()
            .position(|(t, _)| *t > deliver_at)
            .unwrap_or(s.in_flight.len());
        s.in_flight.insert(pos, (deliver_at, packet));
    }

    /// Delivers all in-flight packets whose `deliver_at <= now_ps` to peer endpoints.
    pub fn deliver_due(&self) {
        // Pop due packets under lock, then invoke callbacks outside any re-entrant risk.
        let mut due = Vec::new();
        let endpoint_count = {
            let Ok(mut s) = self.state.lock() else {
                return;
            };
            let now = s.now_ps;
            while s.in_flight.front().is_some_and(|(t, _)| *t <= now) {
                if let Some((_, pkt)) = s.in_flight.pop_front() {
                    due.push(pkt);
                }
            }
            s.endpoints.len()
        };

        for pkt in &due {
            let mut delivered_any = false;
            for idx in 0..endpoint_count {
                if idx == pkt.sender_id {
                    continue;
                }
                // Take callback briefly to avoid holding the medium lock during callback execution.
                let cb = self
                    .state
                    .lock()
                    .ok()
                    .and_then(|mut s| s.endpoints.get_mut(idx)?.on_rx.take());
                if let Some(mut func) = cb {
                    func(pkt);
                    delivered_any = true;
                    if let Ok(mut s) = self.state.lock()
                        && let Some(ep) = s.endpoints.get_mut(idx)
                    {
                        ep.on_rx = Some(func);
                    }
                }
            }
            if delivered_any && let Ok(mut s) = self.state.lock() {
                s.stats.packets_delivered = s.stats.packets_delivered.saturating_add(1);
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
        self.state.lock().ok()?.in_flight.front().map(|(t, _)| *t)
    }

    fn reset(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            s.now_ps = 0;
            s.in_flight.clear();
            s.stats = RfMediumStats::default();
            s.prng = if s.config.seed == 0 {
                DEFAULT_RF_SEED
            } else {
                s.config.seed
            };
        }
    }
}
