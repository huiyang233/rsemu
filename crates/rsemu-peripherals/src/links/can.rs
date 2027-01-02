//! Multi-node virtual CAN / DroneCAN (UAVCAN) broadcast bus.
//!
//! Connects any number of MCU CAN controllers via [`rsemu_core::CanNode`], broadcasting
//! every transmitted [`CanFrame`] to all peer nodes on the bus with optional bitrate
//! propagation delay.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use rsemu_core::{CanFrame, CanNode, LinkMedium, SimTimePs};

const PS_PER_SEC: u64 = 1_000_000_000_000;

/// Configuration for a [`VirtualCanBus`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CanBusConfig {
    /// Nominal CAN bus bitrate in bits/sec (e.g. `1_000_000` for DroneCAN 1 Mbps, `500_000`
    /// for automotive). `0` delivers frames with zero propagation delay.
    pub bitrate_bps: u32,
}

impl Default for CanBusConfig {
    fn default() -> Self {
        Self {
            bitrate_bps: 1_000_000,
        }
    }
}

/// Runtime counters for a [`VirtualCanBus`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CanBusStats {
    pub frames_sent: u64,
    pub frames_delivered: u64,
}

struct CanNodeQueue {
    rx: VecDeque<(SimTimePs, CanFrame)>,
}

struct VirtualCanBusState {
    config: CanBusConfig,
    now_ps: SimTimePs,
    nodes: Vec<CanNodeQueue>,
    stats: CanBusStats,
}

impl VirtualCanBusState {
    fn frame_airtime_ps(&self, frame: &CanFrame) -> SimTimePs {
        if self.config.bitrate_bps == 0 {
            return 0;
        }
        // Standard 11-bit header (~47 bits) or Extended 29-bit header (~67 bits) + data bits.
        let overhead_bits: u64 = if frame.ide { 67 } else { 47 };
        let total_bits = overhead_bits + (frame.data.len() as u64) * 8;
        (PS_PER_SEC / u64::from(self.config.bitrate_bps)).saturating_mul(total_bits)
    }
}

/// Shared multi-node virtual CAN bus implementing [`LinkMedium`].
///
/// Call [`Self::add_node`] for each participating MCU/ESC/GPS node and register a clone
/// of the bus on `MultiMachine`.
#[derive(Clone)]
pub struct VirtualCanBus {
    state: Arc<Mutex<VirtualCanBusState>>,
}

impl Default for VirtualCanBus {
    fn default() -> Self {
        Self::new(CanBusConfig::default())
    }
}

impl VirtualCanBus {
    /// Creates a new virtual CAN bus with the given configuration.
    pub fn new(config: CanBusConfig) -> Self {
        Self {
            state: Arc::new(Mutex::new(VirtualCanBusState {
                config,
                now_ps: 0,
                nodes: Vec::new(),
                stats: CanBusStats::default(),
            })),
        }
    }

    /// Registers a new node endpoint implementing [`CanNode`] on this bus.
    pub fn add_node(&self) -> CanBusEndpoint {
        let node_id = if let Ok(mut s) = self.state.lock() {
            let id = s.nodes.len();
            s.nodes.push(CanNodeQueue {
                rx: VecDeque::new(),
            });
            id
        } else {
            0
        };
        CanBusEndpoint {
            state: self.state.clone(),
            node_id,
        }
    }

    /// Returns a snapshot of bus frame statistics.
    pub fn stats(&self) -> CanBusStats {
        self.state
            .lock()
            .map(|s| s.stats.clone())
            .unwrap_or_default()
    }
}

impl LinkMedium for VirtualCanBus {
    fn sync_time(&mut self, now_ps: SimTimePs) {
        if let Ok(mut s) = self.state.lock() {
            s.now_ps = now_ps;
        }
    }

    fn next_delivery_ps(&self) -> Option<SimTimePs> {
        let s = self.state.lock().ok()?;
        let mut earliest: Option<SimTimePs> = None;
        for node in &s.nodes {
            if let Some((t, _)) = node.rx.front() {
                earliest = Some(earliest.map_or(*t, |cur| cur.min(*t)));
            }
        }
        earliest
    }

    fn reset(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            s.now_ps = 0;
            for node in &mut s.nodes {
                node.rx.clear();
            }
            s.stats = CanBusStats::default();
        }
    }
}

/// One node's [`CanNode`] attachment on a [`VirtualCanBus`].
#[derive(Clone)]
pub struct CanBusEndpoint {
    state: Arc<Mutex<VirtualCanBusState>>,
    node_id: usize,
}

impl CanNode for CanBusEndpoint {
    /// Called when the local MCU transmits a CAN frame onto the shared bus.
    fn receive_frame(&mut self, frame: &CanFrame) {
        let Ok(mut s) = self.state.lock() else {
            return;
        };
        s.stats.frames_sent = s.stats.frames_sent.saturating_add(1);
        let deliver_at = s.now_ps.saturating_add(s.frame_airtime_ps(frame));
        let mut delivered = 0u64;
        for (idx, node) in s.nodes.iter_mut().enumerate() {
            if idx != self.node_id {
                node.rx.push_back((deliver_at, frame.clone()));
                delivered += 1;
            }
        }
        s.stats.frames_delivered = s.stats.frames_delivered.saturating_add(delivered);
    }

    /// Polls for the next CAN frame broadcast by a peer whose delivery time has arrived.
    fn poll_tx(&mut self) -> Option<CanFrame> {
        let mut s = self.state.lock().ok()?;
        let now = s.now_ps;
        let node = s.nodes.get_mut(self.node_id)?;
        if node.rx.front().is_some_and(|(t, _)| *t <= now) {
            return node.rx.pop_front().map(|(_, f)| f);
        }
        None
    }
}
