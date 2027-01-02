//! Bidirectional UART cross-link connecting two MCU UART peripherals across boards.
//!
//! Supports optional byte-level propagation delay (e.g. derived from baud rate or radio
//! link latency) and deterministic packet/byte loss injection for protocol testing
//! (MAVLink/SiK telemetry, CRSF/ELRS, AT-command bridges, Modbus, etc.).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use rsemu_core::{LinkMedium, SimTimePs, UartDevice};

const DEFAULT_PRNG_SEED: u64 = 0x5253_454D_5555_4152;
const PS_PER_SEC: u64 = 1_000_000_000_000;

/// Configuration for a [`UartCrossLink`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UartLinkConfig {
    /// Propagation delay in picoseconds from sender `on_tx` to receiver `poll_rx` visibility.
    /// `0` delivers immediately on the next poll.
    pub latency_ps: SimTimePs,
    /// Deterministic byte drop probability in `0.0..=1.0` (`0.0` = lossless).
    pub loss_rate: f64,
    /// Seed for the deterministic xorshift64 PRNG used when `loss_rate > 0.0`.
    pub seed: u64,
}

impl Default for UartLinkConfig {
    fn default() -> Self {
        Self {
            latency_ps: 0,
            loss_rate: 0.0,
            seed: DEFAULT_PRNG_SEED,
        }
    }
}

impl UartLinkConfig {
    /// Builds a lossless config whose per-byte latency matches an 8N1 frame (10 bits) at `baud`.
    pub fn from_baud(baud: u32) -> Self {
        let latency_ps = if baud == 0 {
            0
        } else {
            (PS_PER_SEC / u64::from(baud)).saturating_mul(10)
        };
        Self {
            latency_ps,
            ..Self::default()
        }
    }
}

/// Runtime byte statistics for a [`UartCrossLink`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UartLinkStats {
    pub a_to_b_sent: u64,
    pub a_to_b_delivered: u64,
    pub a_to_b_dropped: u64,
    pub b_to_a_sent: u64,
    pub b_to_a_delivered: u64,
    pub b_to_a_dropped: u64,
}

#[derive(Debug)]
struct UartCrossLinkState {
    config: UartLinkConfig,
    now_ps: SimTimePs,
    prng: u64,
    a_to_b: VecDeque<(SimTimePs, u8)>,
    b_to_a: VecDeque<(SimTimePs, u8)>,
    stats: UartLinkStats,
}

impl UartCrossLinkState {
    fn new(config: UartLinkConfig) -> Self {
        let seed = if config.seed == 0 {
            DEFAULT_PRNG_SEED
        } else {
            config.seed
        };
        Self {
            config,
            now_ps: 0,
            prng: seed,
            a_to_b: VecDeque::new(),
            b_to_a: VecDeque::new(),
            stats: UartLinkStats::default(),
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
        // Deterministic xorshift64* step mapped to [0, 1).
        let mut x = self.prng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.prng = x;
        let sample = (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / ((1u64 << 53) as f64);
        sample < rate
    }
}

/// Shared bidirectional UART link connecting two MCU UART peripherals (A <-> B).
///
/// Cloneable handle implementing [`LinkMedium`]; attach [`Self::endpoint_a`] to board A's
/// UART and [`Self::endpoint_b`] to board B's UART, then register a clone on `MultiMachine`.
#[derive(Debug, Clone)]
pub struct UartCrossLink {
    state: Arc<Mutex<UartCrossLinkState>>,
}

impl Default for UartCrossLink {
    fn default() -> Self {
        Self::new(UartLinkConfig::default())
    }
}

impl UartCrossLink {
    /// Creates a new bidirectional UART cross-link with the given configuration.
    pub fn new(config: UartLinkConfig) -> Self {
        Self {
            state: Arc::new(Mutex::new(UartCrossLinkState::new(config))),
        }
    }

    /// Returns the [`UartDevice`] endpoint to attach to board A (TX -> B, RX <- B).
    pub fn endpoint_a(&self) -> UartLinkEndpoint {
        UartLinkEndpoint {
            state: self.state.clone(),
            is_a: true,
        }
    }

    /// Returns the [`UartDevice`] endpoint to attach to board B (TX -> A, RX <- A).
    pub fn endpoint_b(&self) -> UartLinkEndpoint {
        UartLinkEndpoint {
            state: self.state.clone(),
            is_a: false,
        }
    }

    /// Returns a snapshot of transferred and dropped byte counts.
    pub fn stats(&self) -> UartLinkStats {
        self.state
            .lock()
            .map(|s| s.stats.clone())
            .unwrap_or_default()
    }
}

impl LinkMedium for UartCrossLink {
    fn sync_time(&mut self, now_ps: SimTimePs) {
        if let Ok(mut s) = self.state.lock() {
            s.now_ps = now_ps;
        }
    }

    fn next_delivery_ps(&self) -> Option<SimTimePs> {
        let s = self.state.lock().ok()?;
        let a = s.a_to_b.front().map(|(t, _)| *t);
        let b = s.b_to_a.front().map(|(t, _)| *t);
        match (a, b) {
            (Some(ta), Some(tb)) => Some(ta.min(tb)),
            (Some(t), None) | (None, Some(t)) => Some(t),
            (None, None) => None,
        }
    }

    fn reset(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            let cfg = s.config;
            *s = UartCrossLinkState::new(cfg);
        }
    }
}

/// One side of a [`UartCrossLink`] implementing [`UartDevice`].
#[derive(Debug, Clone)]
pub struct UartLinkEndpoint {
    state: Arc<Mutex<UartCrossLinkState>>,
    is_a: bool,
}

impl UartDevice for UartLinkEndpoint {
    fn on_tx(&mut self, byte: u8) {
        let Ok(mut s) = self.state.lock() else {
            return;
        };
        if self.is_a {
            s.stats.a_to_b_sent = s.stats.a_to_b_sent.saturating_add(1);
            if s.should_drop() {
                s.stats.a_to_b_dropped = s.stats.a_to_b_dropped.saturating_add(1);
                return;
            }
            let deliver_at = s.now_ps.saturating_add(s.config.latency_ps);
            s.a_to_b.push_back((deliver_at, byte));
        } else {
            s.stats.b_to_a_sent = s.stats.b_to_a_sent.saturating_add(1);
            if s.should_drop() {
                s.stats.b_to_a_dropped = s.stats.b_to_a_dropped.saturating_add(1);
                return;
            }
            let deliver_at = s.now_ps.saturating_add(s.config.latency_ps);
            s.b_to_a.push_back((deliver_at, byte));
        }
    }

    fn poll_rx(&mut self) -> Option<u8> {
        let mut s = self.state.lock().ok()?;
        let now = s.now_ps;
        if self.is_a {
            if s.b_to_a.front().is_some_and(|(t, _)| *t <= now) {
                let (_, byte) = s.b_to_a.pop_front()?;
                s.stats.b_to_a_delivered = s.stats.b_to_a_delivered.saturating_add(1);
                return Some(byte);
            }
        } else if s.a_to_b.front().is_some_and(|(t, _)| *t <= now) {
            let (_, byte) = s.a_to_b.pop_front()?;
            s.stats.a_to_b_delivered = s.stats.a_to_b_delivered.saturating_add(1);
            return Some(byte);
        }
        None
    }

    fn reset(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            if self.is_a {
                s.b_to_a.clear();
            } else {
                s.a_to_b.clear();
            }
        }
    }
}
