//! Semtech SX1262 Sub-GHz LoRa / GFSK SPI transceiver peripheral.
//!
//! Reference: *Semtech SX1261/SX1262 Datasheet Rev 2.2*.
//!
//! Connects to any MCU via [`SpiSlave`] + [`GpioListener`] (`CSN` active-low, `DIO1` IRQ
//! output active-high) and shares the generic [`RfMedium`] air space.
//! Commonly used in ELRS 900 MHz, long-range flight controller telemetry, and Meshtastic.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rsemu_core::{GpioListener, SpiSlave, us_to_ps};

use crate::PinMapping;
use crate::rf::medium::{RfMedium, RfModulation, RfPacket};

const OP_CLEAR_IRQ_STATUS: u8 = 0x02;
const OP_SET_DIO_IRQ_PARAMS: u8 = 0x08;
const OP_WRITE_REGISTER: u8 = 0x0D;
const OP_WRITE_BUFFER: u8 = 0x0E;
const OP_GET_IRQ_STATUS: u8 = 0x12;
const OP_GET_RX_BUFFER_STATUS: u8 = 0x13;
const OP_GET_PACKET_STATUS: u8 = 0x14;
const OP_READ_REGISTER: u8 = 0x1D;
const OP_READ_BUFFER: u8 = 0x1E;
const OP_SET_STANDBY: u8 = 0x80;
const OP_SET_RX: u8 = 0x82;
const OP_SET_TX: u8 = 0x83;
const OP_SET_RF_FREQUENCY: u8 = 0x86;
const OP_SET_PACKET_TYPE: u8 = 0x8A;
const OP_SET_MODULATION_PARAMS: u8 = 0x8B;
const OP_SET_PACKET_PARAMS: u8 = 0x8C;
const OP_SET_BUFFER_BASE_ADDR: u8 = 0x8F;
const OP_GET_STATUS: u8 = 0xC0;

const IRQ_TX_DONE: u16 = 0x0001;
const IRQ_RX_DONE: u16 = 0x0002;

const REG_LORA_SYNC_WORD_MSB: u16 = 0x0740;
const REG_LORA_SYNC_WORD_LSB: u16 = 0x0741;

type Dio1Sink = Arc<Mutex<Option<Box<dyn FnMut(bool) + Send>>>>;

/// Pin wiring configuration for an [`Sx1262`] instance.
#[derive(Debug, Clone, Default)]
pub struct Sx1262Config {
    /// Optional GPIO pin wired to active-low `CSN` (NSS).
    pub csn_pin: Option<PinMapping>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChipMode {
    Standby,
    Rx,
    Tx,
}

struct Sx1262State {
    mode: ChipMode,
    packet_type: u8, // 0 = GFSK, 1 = LoRa
    freq_hz: u64,
    tx_base_addr: u8,
    rx_base_addr: u8,
    tx_payload_len: u8,
    last_rx_len: u8,
    last_rx_start: u8,
    last_rssi_dbm: i8,
    rx_continuous: bool,
    tx_done_at_ps: Option<u64>,
    irq_mask: u16,
    dio1_mask: u16,
    irq_status: u16,
    last_dio1: Option<bool>,
    buffer: [u8; 256],
    regs: HashMap<u16, u8>,
    spi_cmd: Vec<u8>,
    cs_active: bool,
    medium: RfMedium,
    endpoint_id: usize,
    dio1_sink: Dio1Sink,
}

impl Sx1262State {
    fn new(medium: RfMedium, dio1_sink: Dio1Sink) -> Self {
        let mut regs = HashMap::new();
        // Default private LoRa sync word 0x1424 (Datasheet §13.4.5).
        regs.insert(REG_LORA_SYNC_WORD_MSB, 0x14);
        regs.insert(REG_LORA_SYNC_WORD_LSB, 0x24);
        Self {
            mode: ChipMode::Standby,
            packet_type: 1, // LoRa
            freq_hz: 915_000_000,
            tx_base_addr: 0,
            rx_base_addr: 0,
            tx_payload_len: 0,
            last_rx_len: 0,
            last_rx_start: 0,
            last_rssi_dbm: -55,
            rx_continuous: false,
            tx_done_at_ps: None,
            irq_mask: 0xFFFF,
            dio1_mask: 0x0003,
            irq_status: 0,
            last_dio1: None,
            buffer: [0u8; 256],
            regs,
            spi_cmd: Vec::new(),
            cs_active: false,
            medium,
            endpoint_id: 0,
            dio1_sink,
        }
    }

    fn reset_state(&mut self) {
        let medium = self.medium.clone();
        let endpoint_id = self.endpoint_id;
        let dio1_sink = self.dio1_sink.clone();
        *self = Self::new(medium, dio1_sink);
        self.endpoint_id = endpoint_id;
        self.update_dio1();
    }

    fn status_byte(&self) -> u8 {
        let mode_bits: u8 = match self.mode {
            ChipMode::Standby => 0x02,
            ChipMode::Rx => 0x05,
            ChipMode::Tx => 0x06,
        };
        (mode_bits << 4) | (0x01 << 1)
    }

    fn modulation(&self) -> RfModulation {
        if self.packet_type == 0 {
            RfModulation::Gfsk
        } else {
            RfModulation::Lora
        }
    }

    fn sync_word(&self) -> Vec<u8> {
        let msb = self
            .regs
            .get(&REG_LORA_SYNC_WORD_MSB)
            .copied()
            .unwrap_or(0x14);
        let lsb = self
            .regs
            .get(&REG_LORA_SYNC_WORD_LSB)
            .copied()
            .unwrap_or(0x24);
        vec![msb, lsb]
    }

    fn update_dio1(&mut self) {
        // DIO1 is active-high on SX1262.
        let high = (self.irq_status & self.dio1_mask) != 0;
        if self.last_dio1 != Some(high) {
            self.last_dio1 = Some(high);
            if let Ok(mut sink) = self.dio1_sink.lock()
                && let Some(cb) = sink.as_mut()
            {
                cb(high);
            }
        }
    }

    fn set_irq(&mut self, bits: u16) {
        self.irq_status |= bits & self.irq_mask;
        self.update_dio1();
    }

    fn transmit_now(&mut self) {
        let len = self.tx_payload_len as usize;
        let mut payload = Vec::with_capacity(len);
        for i in 0..len {
            let idx = self.tx_base_addr.wrapping_add(i as u8) as usize;
            payload.push(self.buffer[idx]);
        }
        // Conservative LoRa airtime estimate (~1 ms + 200 us/byte).
        let airtime_ps = us_to_ps(1_000 + (len as u64) * 200);
        let pkt = RfPacket {
            sender_id: self.endpoint_id,
            freq_hz: self.freq_hz,
            modulation: self.modulation(),
            sync_word: self.sync_word(),
            payload,
            tx_power_dbm: 14,
            sent_at_ps: self.medium.now_ps(),
            airtime_ps,
            rssi_dbm: 0,
            ack_requested: false,
            is_ack: false,
        };
        self.medium.transmit(pkt);
        self.tx_done_at_ps = Some(self.medium.now_ps().saturating_add(airtime_ps));
    }

    fn on_tick(&mut self, now_ps: u64) {
        if let Some(deadline) = self.tx_done_at_ps
            && now_ps >= deadline
        {
            self.tx_done_at_ps = None;
            if self.mode == ChipMode::Tx {
                self.mode = ChipMode::Standby;
            }
            self.set_irq(IRQ_TX_DONE);
        }
    }

    fn on_rf_receive(&mut self, pkt: &RfPacket) {
        if self.mode != ChipMode::Rx {
            return;
        }
        if pkt.modulation != self.modulation() || pkt.sync_word != self.sync_word() {
            return;
        }
        // Allow +/- 5 kHz frequency tolerance for fixed-point PLL quantization.
        if pkt.freq_hz.abs_diff(self.freq_hz) > 5_000 {
            return;
        }
        let len = pkt.payload.len().min(255);
        for (i, &b) in pkt.payload.iter().take(len).enumerate() {
            let idx = self.rx_base_addr.wrapping_add(i as u8) as usize;
            self.buffer[idx] = b;
        }
        self.last_rx_start = self.rx_base_addr;
        self.last_rx_len = len as u8;
        self.last_rssi_dbm = pkt.rssi_dbm;
        if !self.rx_continuous {
            self.mode = ChipMode::Standby;
        }
        self.set_irq(IRQ_RX_DONE);
    }

    fn spi_transfer(&mut self, mosi: u8) -> u8 {
        self.spi_cmd.push(mosi);
        let idx = self.spi_cmd.len() - 1;
        let op = self.spi_cmd[0];
        if idx == 0 {
            return self.status_byte();
        }
        match op {
            OP_GET_STATUS => self.status_byte(),
            OP_GET_IRQ_STATUS => match idx {
                1 => self.status_byte(),
                2 => (self.irq_status >> 8) as u8,
                3 => (self.irq_status & 0xFF) as u8,
                _ => 0,
            },
            OP_GET_RX_BUFFER_STATUS => match idx {
                1 => self.status_byte(),
                2 => self.last_rx_len,
                3 => self.last_rx_start,
                _ => 0,
            },
            OP_GET_PACKET_STATUS => match idx {
                1 => self.status_byte(),
                2 => (-(self.last_rssi_dbm as i16) * 2).clamp(0, 255) as u8,
                3 => 40, // +10 dB SNR * 4
                4 => (-(self.last_rssi_dbm as i16) * 2).clamp(0, 255) as u8,
                _ => 0,
            },
            OP_READ_BUFFER => {
                if idx <= 2 {
                    self.status_byte()
                } else {
                    let offset = self.spi_cmd[1].wrapping_add((idx - 3) as u8);
                    self.buffer[offset as usize]
                }
            }
            OP_READ_REGISTER => {
                if idx <= 3 {
                    self.status_byte()
                } else {
                    let base = u16::from_be_bytes([self.spi_cmd[1], self.spi_cmd[2]]);
                    let addr = base.wrapping_add((idx - 4) as u16);
                    self.regs.get(&addr).copied().unwrap_or(0)
                }
            }
            _ => self.status_byte(),
        }
    }

    fn finish_spi_command(&mut self) {
        let cmd = std::mem::take(&mut self.spi_cmd);
        let Some(&op) = cmd.first() else {
            return;
        };
        match op {
            OP_SET_STANDBY => {
                self.mode = ChipMode::Standby;
                self.rx_continuous = false;
                self.tx_done_at_ps = None;
            }
            OP_SET_RX => {
                self.mode = ChipMode::Rx;
                self.rx_continuous =
                    cmd.len() >= 4 && cmd[1] == 0xFF && cmd[2] == 0xFF && cmd[3] == 0xFF;
            }
            OP_SET_TX => {
                self.mode = ChipMode::Tx;
                self.transmit_now();
            }
            OP_SET_PACKET_TYPE if cmd.len() >= 2 => {
                self.packet_type = cmd[1];
            }
            OP_SET_RF_FREQUENCY if cmd.len() >= 5 => {
                let rf_freq = u32::from_be_bytes([cmd[1], cmd[2], cmd[3], cmd[4]]);
                self.freq_hz = (u64::from(rf_freq) * 32_000_000) >> 25;
            }
            OP_SET_MODULATION_PARAMS => {}
            OP_SET_PACKET_PARAMS if cmd.len() >= 5 => {
                // LoRa PacketParams: [op, preamble_hi, preamble_lo, header_type, payload_len, ...]
                // GFSK PacketParams (SX1262 §13.4.6): [op, pre_hi, pre_lo, pre_det, sync_len, addr_cmp, pkt_type, payload_len, ...]
                if self.packet_type == 1 {
                    self.tx_payload_len = cmd[4];
                } else if cmd.len() >= 8 {
                    self.tx_payload_len = cmd[7];
                }
            }
            OP_SET_BUFFER_BASE_ADDR if cmd.len() >= 3 => {
                self.tx_base_addr = cmd[1];
                self.rx_base_addr = cmd[2];
            }
            OP_WRITE_BUFFER if cmd.len() >= 3 => {
                let start = cmd[1];
                for (i, &b) in cmd[2..].iter().enumerate() {
                    let idx = start.wrapping_add(i as u8) as usize;
                    self.buffer[idx] = b;
                }
            }
            OP_WRITE_REGISTER if cmd.len() >= 4 => {
                let base = u16::from_be_bytes([cmd[1], cmd[2]]);
                for (i, &b) in cmd[3..].iter().enumerate() {
                    self.regs.insert(base.wrapping_add(i as u16), b);
                }
            }
            OP_SET_DIO_IRQ_PARAMS if cmd.len() >= 5 => {
                self.irq_mask = u16::from_be_bytes([cmd[1], cmd[2]]);
                self.dio1_mask = u16::from_be_bytes([cmd[3], cmd[4]]);
                self.update_dio1();
            }
            OP_CLEAR_IRQ_STATUS if cmd.len() >= 3 => {
                let clear = u16::from_be_bytes([cmd[1], cmd[2]]);
                self.irq_status &= !clear;
                self.update_dio1();
            }
            _ => {}
        }
    }
}

/// Thread-safe handle for inspecting an [`Sx1262`] and binding its `DIO1` interrupt output.
#[derive(Clone)]
pub struct Sx1262Handle {
    state: Arc<Mutex<Sx1262State>>,
    dio1_sink: Dio1Sink,
}

impl Sx1262Handle {
    /// Installs a callback invoked whenever active-high `DIO1` changes level.
    pub fn set_dio1_sink<F>(&self, sink: F)
    where
        F: FnMut(bool) + Send + 'static,
    {
        if let Ok(mut slot) = self.dio1_sink.lock() {
            *slot = Some(Box::new(sink));
        }
    }

    /// Returns the current 16-bit IRQ status register.
    pub fn irq_status(&self) -> u16 {
        self.state.lock().map(|s| s.irq_status).unwrap_or(0)
    }

    /// Returns the currently configured RF carrier frequency in Hz.
    pub fn freq_hz(&self) -> u64 {
        self.state.lock().map(|s| s.freq_hz).unwrap_or(0)
    }
}

/// Semtech SX1262 Sub-GHz LoRa/FSK SPI transceiver connected to a shared [`RfMedium`].
#[derive(Clone)]
pub struct Sx1262 {
    state: Arc<Mutex<Sx1262State>>,
    config: Sx1262Config,
    dio1_sink: Dio1Sink,
}

impl Sx1262 {
    /// Creates a new SX1262 transceiver registered on `medium`.
    pub fn new(medium: RfMedium, config: Sx1262Config) -> Self {
        let dio1_sink: Dio1Sink = Arc::new(Mutex::new(None));
        let state = Arc::new(Mutex::new(Sx1262State::new(
            medium.clone(),
            dio1_sink.clone(),
        )));
        let rx_state = state.clone();
        let endpoint_id = medium.register_endpoint(move |pkt| {
            if let Ok(mut s) = rx_state.lock() {
                s.on_rf_receive(pkt);
            }
        });
        let tick_state = state.clone();
        medium.set_endpoint_tick(endpoint_id, move |now_ps| {
            if let Ok(mut s) = tick_state.lock() {
                s.on_tick(now_ps);
            }
        });
        let next_tick_state = state.clone();
        medium.set_endpoint_next_tick(endpoint_id, move || {
            next_tick_state.try_lock().ok()?.tx_done_at_ps
        });
        if let Ok(mut s) = state.lock() {
            s.endpoint_id = endpoint_id;
        }
        Self {
            state,
            config,
            dio1_sink,
        }
    }

    /// Returns a thread-safe handle for inspection and `DIO1` IRQ wiring.
    pub fn handle(&self) -> Sx1262Handle {
        Sx1262Handle {
            state: self.state.clone(),
            dio1_sink: self.dio1_sink.clone(),
        }
    }
}

impl SpiSlave for Sx1262 {
    fn transfer(&mut self, mosi: u8) -> u8 {
        self.state
            .lock()
            .map(|mut s| s.spi_transfer(mosi))
            .unwrap_or(0)
    }

    fn chip_select(&mut self, active: bool) {
        if let Ok(mut s) = self.state.lock() {
            if !active && s.cs_active {
                s.finish_spi_command();
            }
            s.cs_active = active;
            if active {
                s.spi_cmd.clear();
            }
        }
    }

    fn reset(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            s.reset_state();
        }
    }

    fn gpio_pin_changed(&mut self, port: char, pin: u8, high: bool) {
        if self
            .config
            .csn_pin
            .as_ref()
            .is_some_and(|p| p.matches(port, pin))
        {
            self.chip_select(!high);
        }
    }

    fn uses_manual_cs(&self) -> bool {
        self.config.csn_pin.is_some()
    }
}

impl GpioListener for Sx1262 {
    fn pin_changed(&mut self, port: char, pin: u8, high: bool) {
        self.gpio_pin_changed(port, pin, high);
    }
}
