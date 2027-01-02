//! Transparent UART-to-RF radio bridge (models SiK / 3DR telemetry radios, EBYTE E22/E32
//! LoRa UART modules, ELRS/CRSF serial radio links, and HC-05/06 Bluetooth serial bridges).
//!
//! Implements [`rsemu_core::UartDevice`] on top of the shared [`RfMedium`]: bytes written
//! by the MCU on UART TX are transmitted as [`RfPacket`]s on `(freq_hz, net_id)` and
//! delivered to every peer `TransparentRadio` tuned to the same frequency and network ID.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use rsemu_core::{SimTimePs, UartDevice};

use crate::rf::medium::{RfMedium, RfModulation, RfPacket};

const PS_PER_SEC: u64 = 1_000_000_000_000;

/// Configuration for a [`TransparentRadio`] UART telemetry bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransparentRadioConfig {
    /// Center carrier frequency in Hz (e.g. `915_000_000` for SiK 915 MHz, `433_000_000` for EBYTE).
    pub freq_hz: u64,
    /// Network ID / channel sync word; only peers with matching `net_id` receive packets.
    pub net_id: Vec<u8>,
    /// Over-the-air data rate in bits/sec used to compute `airtime_ps` (`0` = zero airtime).
    pub air_baud: u32,
}

impl Default for TransparentRadioConfig {
    fn default() -> Self {
        Self {
            freq_hz: 915_000_000,
            net_id: vec![0x19], // Default SiK NetID = 25
            air_baud: 64_000,
        }
    }
}

struct TransparentRadioState {
    config: TransparentRadioConfig,
    medium: RfMedium,
    endpoint_id: usize,
    rx_queue: VecDeque<u8>,
}

impl TransparentRadioState {
    fn byte_airtime_ps(&self) -> SimTimePs {
        if self.config.air_baud == 0 {
            return 0;
        }
        (PS_PER_SEC / u64::from(self.config.air_baud)).saturating_mul(10)
    }
}

/// Transparent UART radio transceiver attached to a shared [`RfMedium`].
#[derive(Clone)]
pub struct TransparentRadio {
    state: Arc<Mutex<TransparentRadioState>>,
}

impl TransparentRadio {
    /// Creates a new transparent UART radio registered on `medium`.
    pub fn new(medium: RfMedium, config: TransparentRadioConfig) -> Self {
        let state = Arc::new(Mutex::new(TransparentRadioState {
            config,
            medium: medium.clone(),
            endpoint_id: 0,
            rx_queue: VecDeque::new(),
        }));
        let rx_state = state.clone();
        let endpoint_id = medium.register_endpoint(move |pkt| {
            if pkt.modulation != RfModulation::Transparent {
                return;
            }
            if let Ok(mut s) = rx_state.lock()
                && pkt.freq_hz == s.config.freq_hz
                && pkt.sync_word == s.config.net_id
            {
                s.rx_queue.extend(pkt.payload.iter().copied());
            }
        });
        if let Ok(mut s) = state.lock() {
            s.endpoint_id = endpoint_id;
        }
        Self { state }
    }
}

impl UartDevice for TransparentRadio {
    fn on_tx(&mut self, byte: u8) {
        let pkt = {
            let Ok(s) = self.state.lock() else {
                return;
            };
            RfPacket {
                sender_id: s.endpoint_id,
                freq_hz: s.config.freq_hz,
                modulation: RfModulation::Transparent,
                sync_word: s.config.net_id.clone(),
                payload: vec![byte],
                tx_power_dbm: 20,
                sent_at_ps: s.medium.now_ps(),
                airtime_ps: s.byte_airtime_ps(),
                rssi_dbm: 0,
                ack_requested: false,
                is_ack: false,
            }
        };
        if let Ok(s) = self.state.lock() {
            s.medium.transmit(pkt);
        }
    }

    fn poll_rx(&mut self) -> Option<u8> {
        self.state.lock().ok()?.rx_queue.pop_front()
    }

    fn reset(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            s.rx_queue.clear();
        }
    }
}
