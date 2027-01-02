//! Nordic nRF24L01+ 2.4 GHz GFSK SPI transceiver peripheral with Enhanced ShockBurst (ESB).
//!
//! Reference: *nRF24L01+ Single Chip 2.4GHz Transceiver Product Specification v1.0*.
//!
//! Connects to any MCU via [`SpiSlave`] + [`GpioListener`] (`CE` pin, optional `CSN` pin)
//! and transmits/receives over a shared [`RfMedium`].
//!
//! Implemented registers & features:
//! - `0x00 CONFIG`, `0x01 EN_AA` (Auto-ACK per pipe), `0x02 EN_RXADDR`, `0x03 SETUP_AW`
//! - `0x04 SETUP_RETR` (ARD retransmit delay + ARC max retries)
//! - `0x05 RF_CH` (writing resets `OBSERVE_TX.PLOS_CNT`), `0x06 RF_SETUP`
//! - `0x07 STATUS` (W1C `RX_DR`/`TX_DS`/`MAX_RT`, RO `RX_P_NO`/`TX_FULL`)
//! - `0x08 OBSERVE_TX` (`PLOS_CNT` bits 7:4, `ARC_CNT` bits 3:0), `0x09 RPD` (`rssi >= -64 dBm`)
//! - `0x0A..=0x0F RX_ADDR_P0..P5`, `0x10 TX_ADDR`, `0x11..=0x16 RX_PW_P0..P5`
//! - `0x17 FIFO_STATUS`, `0x1C DYNPD`, `0x1D FEATURE`
//! - Enhanced ShockBurst: hardware Auto-ACK frames (`W_ACK_PAYLOAD` `0xA8..=0xAD` supported),
//!   `ARD`/`ARC` automatic retransmission, `MAX_RT` assertion and `OBSERVE_TX` counters.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use rsemu_core::{GpioListener, SimTimePs, SpiSlave, us_to_ps};

use crate::PinMapping;
use crate::rf::medium::{RfMedium, RfModulation, RfPacket};

const REG_CONFIG: u8 = 0x00;
const REG_EN_AA: u8 = 0x01;
const REG_EN_RXADDR: u8 = 0x02;
const REG_SETUP_AW: u8 = 0x03;
const REG_SETUP_RETR: u8 = 0x04;
const REG_RF_CH: u8 = 0x05;
const REG_RF_SETUP: u8 = 0x06;
const REG_STATUS: u8 = 0x07;
const REG_OBSERVE_TX: u8 = 0x08;
const REG_RPD: u8 = 0x09;
const REG_RX_ADDR_P0: u8 = 0x0A;
const REG_RX_ADDR_P1: u8 = 0x0B;
const REG_RX_ADDR_P2: u8 = 0x0C;
const REG_RX_ADDR_P5: u8 = 0x0F;
const REG_TX_ADDR: u8 = 0x10;
const REG_RX_PW_P0: u8 = 0x11;
const REG_RX_PW_P5: u8 = 0x16;
const REG_FIFO_STATUS: u8 = 0x17;
const REG_DYNPD: u8 = 0x1C;
const REG_FEATURE: u8 = 0x1D;

const CMD_R_RX_PL_WID: u8 = 0x60;
const CMD_R_RX_PAYLOAD: u8 = 0x61;
const CMD_W_TX_PAYLOAD: u8 = 0xA0;
const CMD_W_ACK_PAYLOAD_BASE: u8 = 0xA8;
const CMD_W_ACK_PAYLOAD_END: u8 = 0xAD;
const CMD_W_TX_PAYLOAD_NOACK: u8 = 0xB0;
const CMD_FLUSH_TX: u8 = 0xE1;
const CMD_FLUSH_RX: u8 = 0xE2;
const CMD_REUSE_TX_PL: u8 = 0xE3;
const CMD_NOP: u8 = 0xFF;

const STATUS_RX_DR: u8 = 1 << 6;
const STATUS_TX_DS: u8 = 1 << 5;
const STATUS_MAX_RT: u8 = 1 << 4;

const MAX_FIFO_DEPTH: usize = 3;
const MAX_PAYLOAD_LEN: usize = 32;

type IrqSink = Arc<Mutex<Option<Box<dyn FnMut(bool) + Send>>>>;

/// Pin wiring configuration for an [`Nrf24l01`] instance.
#[derive(Debug, Clone, Default)]
pub struct Nrf24Config {
    /// Optional GPIO pin wired to nRF24 `CE` (Chip Enable, active-high).
    pub ce_pin: Option<PinMapping>,
    /// Optional GPIO pin wired to nRF24 `CSN` (SPI Chip Select, active-low).
    pub csn_pin: Option<PinMapping>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpiCmdState {
    Idle,
    ReadReg { reg: u8, byte_idx: usize },
    WriteReg { reg: u8, byte_idx: usize },
    ReadRxPayload { byte_idx: usize },
    WriteTxPayload { no_ack: bool },
    WriteAckPayload { pipe: u8 },
    ReadRxPlWid,
    Ignore,
}

#[derive(Debug, Clone)]
struct TxFifoEntry {
    payload: Vec<u8>,
    no_ack: bool,
}

#[derive(Debug, Clone)]
struct PendingEsbTx {
    freq_hz: u64,
    sync_word: Vec<u8>,
    payload: Vec<u8>,
    retries_done: u8,
    deadline_ps: SimTimePs,
}

struct Nrf24State {
    // Hardware registers
    config: u8,
    en_aa: u8,
    en_rxaddr: u8,
    setup_aw: u8,
    setup_retr: u8,
    rf_ch: u8,
    rf_setup: u8,
    status_flags: u8, // Bits 6:4 (RX_DR, TX_DS, MAX_RT)
    plos_cnt: u8,     // OBSERVE_TX[7:4], saturates at 15, cleared on RF_CH write
    arc_cnt: u8,      // OBSERVE_TX[3:0], reset on each new packet
    rpd: u8,
    rx_addr_p0: [u8; 5],
    rx_addr_p1: [u8; 5],
    rx_addr_p2_to_5: [u8; 4],
    tx_addr: [u8; 5],
    rx_pw: [u8; 6],
    dynpd: u8,
    feature: u8,

    // FIFOs & Enhanced ShockBurst state
    tx_fifo: VecDeque<TxFifoEntry>,
    rx_fifo: VecDeque<(u8, Vec<u8>)>,
    ack_payloads: [VecDeque<Vec<u8>>; 6],
    pending_esb: Option<PendingEsbTx>,
    active_tx_buf: Vec<u8>,
    active_rx_buf: Vec<u8>,

    // Control lines & SPI transaction state
    ce_high: bool,
    cs_active: bool,
    cmd_state: SpiCmdState,
    last_irq_level: Option<bool>,

    // Medium binding
    medium: RfMedium,
    endpoint_id: usize,
    irq_sink: IrqSink,
}

impl Nrf24State {
    fn new(medium: RfMedium, irq_sink: IrqSink) -> Self {
        Self {
            config: 0x08,     // EN_CRC=1
            en_aa: 0x3F,      // All pipes auto-ack enabled
            en_rxaddr: 0x03,  // Pipes 0 and 1 enabled
            setup_aw: 0x03,   // 5-byte addresses
            setup_retr: 0x03, // 250us ARD, 3 retries ARC
            rf_ch: 0x02,      // 2402 MHz
            rf_setup: 0x0E,   // 2 Mbps, 0 dBm
            status_flags: 0,
            plos_cnt: 0,
            arc_cnt: 0,
            rpd: 0,
            rx_addr_p0: [0xE7; 5],
            rx_addr_p1: [0xC2; 5],
            rx_addr_p2_to_5: [0xC3, 0xC4, 0xC5, 0xC6],
            tx_addr: [0xE7; 5],
            rx_pw: [0; 6],
            dynpd: 0,
            feature: 0,
            tx_fifo: VecDeque::new(),
            rx_fifo: VecDeque::new(),
            ack_payloads: Default::default(),
            pending_esb: None,
            active_tx_buf: Vec::new(),
            active_rx_buf: Vec::new(),
            ce_high: false,
            cs_active: false,
            cmd_state: SpiCmdState::Idle,
            last_irq_level: None,
            medium,
            endpoint_id: 0,
            irq_sink,
        }
    }

    fn reset_regs(&mut self) {
        let medium = self.medium.clone();
        let endpoint_id = self.endpoint_id;
        let irq_sink = self.irq_sink.clone();
        *self = Self::new(medium, irq_sink);
        self.endpoint_id = endpoint_id;
        self.update_irq();
    }

    fn addr_width(&self) -> usize {
        match self.setup_aw & 0x03 {
            1 => 3,
            2 => 4,
            _ => 5,
        }
    }

    fn freq_hz(&self) -> u64 {
        (2400u64 + u64::from(self.rf_ch & 0x7F)) * 1_000_000
    }

    fn tx_power_dbm(&self) -> i8 {
        match (self.rf_setup >> 1) & 0x03 {
            0 => -18,
            1 => -12,
            2 => -6,
            _ => 0,
        }
    }

    fn ard_ps(&self) -> SimTimePs {
        let ard = u64::from((self.setup_retr >> 4) & 0x0F);
        us_to_ps((ard + 1) * 250)
    }

    fn arc_max(&self) -> u8 {
        self.setup_retr & 0x0F
    }

    fn observe_tx_byte(&self) -> u8 {
        ((self.plos_cnt & 0x0F) << 4) | (self.arc_cnt & 0x0F)
    }

    fn is_powered_up(&self) -> bool {
        (self.config & 0x02) != 0
    }

    fn is_prx(&self) -> bool {
        (self.config & 0x01) != 0
    }

    fn pipe_addr(&self, pipe: usize) -> Vec<u8> {
        let w = self.addr_width();
        let full = match pipe {
            0 => self.rx_addr_p0,
            1 => self.rx_addr_p1,
            2..=5 => {
                let mut a = self.rx_addr_p1;
                a[0] = self.rx_addr_p2_to_5[pipe - 2];
                a
            }
            _ => [0; 5],
        };
        full[..w].to_vec()
    }

    fn status_byte(&self) -> u8 {
        let rx_p_no = self
            .rx_fifo
            .front()
            .map(|(pipe, _)| (*pipe & 0x07) << 1)
            .unwrap_or(0x0E); // 0b111 << 1 = RX FIFO empty
        let tx_full = u8::from(self.tx_fifo.len() >= MAX_FIFO_DEPTH);
        (self.status_flags & 0x70) | rx_p_no | tx_full
    }

    fn fifo_status_byte(&self) -> u8 {
        let tx_full = u8::from(self.tx_fifo.len() >= MAX_FIFO_DEPTH) << 5;
        let tx_empty = u8::from(self.tx_fifo.is_empty()) << 4;
        let rx_full = u8::from(self.rx_fifo.len() >= MAX_FIFO_DEPTH) << 1;
        let rx_empty = u8::from(self.rx_fifo.is_empty());
        tx_full | tx_empty | rx_full | rx_empty
    }

    fn irq_pin_high(&self) -> bool {
        // IRQ is active-low: asserted (false) when an unmasked interrupt flag is set.
        let mask_rx = (self.config & (1 << 6)) != 0;
        let mask_tx = (self.config & (1 << 5)) != 0;
        let mask_rt = (self.config & (1 << 4)) != 0;
        let asserted = (!mask_rx && (self.status_flags & STATUS_RX_DR) != 0)
            || (!mask_tx && (self.status_flags & STATUS_TX_DS) != 0)
            || (!mask_rt && (self.status_flags & STATUS_MAX_RT) != 0);
        !asserted
    }

    fn update_irq(&mut self) {
        let level = self.irq_pin_high();
        if self.last_irq_level != Some(level) {
            self.last_irq_level = Some(level);
            if let Ok(mut sink) = self.irq_sink.lock()
                && let Some(cb) = sink.as_mut()
            {
                cb(level);
            }
        }
    }

    fn estimate_airtime_ps(&self, payload_len: usize) -> u64 {
        // Preamble (1) + Addr (5) + PCF (1) + Payload + CRC (2)
        let total_bits = (9 + payload_len as u64) * 8;
        let low_dr = (self.rf_setup & (1 << 5)) != 0;
        let high_dr = (self.rf_setup & (1 << 3)) != 0;
        let us = match (low_dr, high_dr) {
            (true, _) => total_bits * 4,             // 250 kbps
            (false, false) => total_bits,            // 1 Mbps
            (false, true) => total_bits.div_ceil(2), // 2 Mbps
        };
        // Add 130 us PLL settling time (per datasheet §6.1.7).
        us_to_ps(130 + us)
    }

    fn flush_tx_over_air(&mut self) {
        if !self.is_powered_up() || self.is_prx() || !self.ce_high {
            return;
        }
        // Per datasheet §7.5: PTX cannot transmit while MAX_RT is asserted or waiting for ACK.
        if (self.status_flags & STATUS_MAX_RT) != 0 || self.pending_esb.is_some() {
            return;
        }
        while let Some(front) = self.tx_fifo.front().cloned() {
            let w = self.addr_width();
            let sync_word = self.tx_addr[..w].to_vec();
            let freq_hz = self.freq_hz();
            let airtime_ps = self.estimate_airtime_ps(front.payload.len());
            let now_ps = self.medium.now_ps();
            let expect_ack = !front.no_ack && (self.en_aa & 0x01) != 0;

            self.arc_cnt = 0;
            let pkt = RfPacket {
                sender_id: self.endpoint_id,
                freq_hz,
                modulation: RfModulation::Gfsk,
                sync_word: sync_word.clone(),
                payload: front.payload.clone(),
                tx_power_dbm: self.tx_power_dbm(),
                sent_at_ps: now_ps,
                airtime_ps,
                rssi_dbm: 0,
                ack_requested: expect_ack,
                is_ack: false,
            };
            self.medium.transmit(pkt);

            if expect_ack {
                let deadline_ps = now_ps
                    .saturating_add(airtime_ps)
                    .saturating_add(self.ard_ps());
                self.pending_esb = Some(PendingEsbTx {
                    freq_hz,
                    sync_word,
                    payload: front.payload,
                    retries_done: 0,
                    deadline_ps,
                });
                // Wait for ACK or retransmit timeout before sending next FIFO entry.
                break;
            } else {
                let _ = self.tx_fifo.pop_front();
                self.status_flags |= STATUS_TX_DS;
                self.update_irq();
            }
        }
    }

    fn on_tick(&mut self, now_ps: SimTimePs) {
        if !self.is_powered_up() || self.is_prx() {
            self.pending_esb = None;
            return;
        }
        let Some(pending) = self.pending_esb.clone() else {
            return;
        };
        if now_ps < pending.deadline_ps {
            return;
        }
        let arc_max = self.arc_max();
        if pending.retries_done < arc_max {
            let next_retry = pending.retries_done + 1;
            self.arc_cnt = next_retry & 0x0F;
            let airtime_ps = self.estimate_airtime_ps(pending.payload.len());
            let pkt = RfPacket {
                sender_id: self.endpoint_id,
                freq_hz: pending.freq_hz,
                modulation: RfModulation::Gfsk,
                sync_word: pending.sync_word.clone(),
                payload: pending.payload.clone(),
                tx_power_dbm: self.tx_power_dbm(),
                sent_at_ps: now_ps,
                airtime_ps,
                rssi_dbm: 0,
                ack_requested: true,
                is_ack: false,
            };
            self.medium.transmit(pkt);
            self.pending_esb = Some(PendingEsbTx {
                retries_done: next_retry,
                deadline_ps: now_ps
                    .saturating_add(airtime_ps)
                    .saturating_add(self.ard_ps()),
                ..pending
            });
        } else {
            // Maximum retries exceeded -> assert MAX_RT, increment PLOS_CNT (saturate at 15),
            // and keep the unacknowledged payload in TX FIFO per datasheet §7.5.2.
            self.plos_cnt = self.plos_cnt.saturating_add(1).min(15);
            self.pending_esb = None;
            self.status_flags |= STATUS_MAX_RT;
            self.update_irq();
        }
    }

    fn on_rf_receive(&mut self, pkt: &RfPacket) {
        if !self.is_powered_up() || pkt.modulation != RfModulation::Gfsk {
            return;
        }
        if pkt.freq_hz != self.freq_hz() {
            return;
        }

        // PTX handling an incoming Enhanced ShockBurst ACK frame.
        if pkt.is_ack {
            if !self.is_prx()
                && let Some(pending) = &self.pending_esb
                && pending.freq_hz == pkt.freq_hz
                && pending.sync_word == pkt.sync_word
            {
                self.pending_esb = None;
                let _ = self.tx_fifo.pop_front();
                self.status_flags |= STATUS_TX_DS;
                if !pkt.payload.is_empty() && self.rx_fifo.len() < MAX_FIFO_DEPTH {
                    let mut ack_data = pkt.payload.clone();
                    ack_data.truncate(MAX_PAYLOAD_LEN);
                    self.rx_fifo.push_back((0, ack_data));
                    self.status_flags |= STATUS_RX_DR;
                }
                self.update_irq();
                self.flush_tx_over_air();
            }
            return;
        }

        // PRX handling an incoming data packet.
        if !self.is_prx() || !self.ce_high {
            return;
        }
        if self.rx_fifo.len() >= MAX_FIFO_DEPTH {
            return;
        }
        // Match against enabled RX pipes 0..=5.
        for pipe in 0..6usize {
            if (self.en_rxaddr & (1 << pipe)) == 0 {
                continue;
            }
            if self.pipe_addr(pipe) == pkt.sync_word {
                let mut data = pkt.payload.clone();
                if data.len() > MAX_PAYLOAD_LEN {
                    data.truncate(MAX_PAYLOAD_LEN);
                }
                let dyn_enabled = (self.feature & 0x04) != 0 && (self.dynpd & (1 << pipe)) != 0;
                if !dyn_enabled {
                    let pw = (self.rx_pw[pipe] & 0x3F) as usize;
                    if pw > 0 {
                        data.resize(pw.min(MAX_PAYLOAD_LEN), 0);
                    }
                }
                self.rx_fifo.push_back((pipe as u8, data));
                // Datasheet §6.4: RPD triggers when received power >= -64 dBm.
                self.rpd = u8::from(pkt.rssi_dbm >= -64);
                self.status_flags |= STATUS_RX_DR;
                self.update_irq();

                // Enhanced ShockBurst Auto-ACK: send hardware ACK back to PTX if EN_AA[pipe] = 1.
                if pkt.ack_requested && (self.en_aa & (1 << pipe)) != 0 {
                    let ack_payload = if (self.feature & 0x02) != 0 {
                        self.ack_payloads[pipe].pop_front().unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    let ack_airtime = us_to_ps(130 + (ack_payload.len() as u64) * 4);
                    let ack_pkt = RfPacket {
                        sender_id: self.endpoint_id,
                        freq_hz: self.freq_hz(),
                        modulation: RfModulation::Gfsk,
                        sync_word: pkt.sync_word.clone(),
                        payload: ack_payload,
                        tx_power_dbm: self.tx_power_dbm(),
                        sent_at_ps: self.medium.now_ps(),
                        airtime_ps: ack_airtime,
                        rssi_dbm: 0,
                        ack_requested: false,
                        is_ack: true,
                    };
                    self.medium.transmit(ack_pkt);
                }
                break;
            }
        }
    }

    fn read_reg_byte(&self, reg: u8, byte_idx: usize) -> u8 {
        match reg {
            REG_CONFIG => self.config,
            REG_EN_AA => self.en_aa,
            REG_EN_RXADDR => self.en_rxaddr,
            REG_SETUP_AW => self.setup_aw,
            REG_SETUP_RETR => self.setup_retr,
            REG_RF_CH => self.rf_ch,
            REG_RF_SETUP => self.rf_setup,
            REG_STATUS => self.status_byte(),
            REG_OBSERVE_TX => self.observe_tx_byte(),
            REG_RPD => self.rpd,
            REG_RX_ADDR_P0 => self.rx_addr_p0.get(byte_idx).copied().unwrap_or(0),
            REG_RX_ADDR_P1 => self.rx_addr_p1.get(byte_idx).copied().unwrap_or(0),
            REG_RX_ADDR_P2..=REG_RX_ADDR_P5 => {
                self.rx_addr_p2_to_5[(reg - REG_RX_ADDR_P2) as usize]
            }
            REG_TX_ADDR => self.tx_addr.get(byte_idx).copied().unwrap_or(0),
            REG_RX_PW_P0..=REG_RX_PW_P5 => self.rx_pw[(reg - REG_RX_PW_P0) as usize],
            REG_FIFO_STATUS => self.fifo_status_byte(),
            REG_DYNPD => self.dynpd,
            REG_FEATURE => self.feature,
            _ => 0,
        }
    }

    fn write_reg_byte(&mut self, reg: u8, byte_idx: usize, val: u8) {
        match reg {
            REG_CONFIG => {
                self.config = val & 0x7F;
                self.update_irq();
                self.flush_tx_over_air();
            }
            REG_EN_AA => self.en_aa = val & 0x3F,
            REG_EN_RXADDR => self.en_rxaddr = val & 0x3F,
            REG_SETUP_AW => self.setup_aw = val & 0x03,
            REG_SETUP_RETR => self.setup_retr = val,
            REG_RF_CH => {
                self.rf_ch = val & 0x7F;
                // Datasheet §9.1: writing RF_CH resets PLOS_CNT.
                self.plos_cnt = 0;
            }
            REG_RF_SETUP => self.rf_setup = val,
            REG_STATUS => {
                // W1C for bits 6:4 (RX_DR, TX_DS, MAX_RT).
                self.status_flags &= !(val & 0x70);
                self.update_irq();
                self.flush_tx_over_air();
            }
            REG_RX_ADDR_P0 => {
                if let Some(slot) = self.rx_addr_p0.get_mut(byte_idx) {
                    *slot = val;
                }
            }
            REG_RX_ADDR_P1 => {
                if let Some(slot) = self.rx_addr_p1.get_mut(byte_idx) {
                    *slot = val;
                }
            }
            REG_RX_ADDR_P2..=REG_RX_ADDR_P5 => {
                self.rx_addr_p2_to_5[(reg - REG_RX_ADDR_P2) as usize] = val;
            }
            REG_TX_ADDR => {
                if let Some(slot) = self.tx_addr.get_mut(byte_idx) {
                    *slot = val;
                }
            }
            REG_RX_PW_P0..=REG_RX_PW_P5 => {
                self.rx_pw[(reg - REG_RX_PW_P0) as usize] = val & 0x3F;
            }
            REG_DYNPD => self.dynpd = val & 0x3F,
            REG_FEATURE => self.feature = val & 0x07,
            _ => {}
        }
    }

    fn finish_spi_transaction(&mut self) {
        match self.cmd_state {
            SpiCmdState::WriteTxPayload { no_ack } if !self.active_tx_buf.is_empty() => {
                let payload = std::mem::take(&mut self.active_tx_buf);
                if self.tx_fifo.len() < MAX_FIFO_DEPTH {
                    self.tx_fifo.push_back(TxFifoEntry { payload, no_ack });
                }
                self.flush_tx_over_air();
            }
            SpiCmdState::WriteAckPayload { pipe } if !self.active_tx_buf.is_empty() => {
                let payload = std::mem::take(&mut self.active_tx_buf);
                let p = usize::from(pipe);
                if p < 6 && self.ack_payloads[p].len() < MAX_FIFO_DEPTH {
                    self.ack_payloads[p].push_back(payload);
                }
            }
            _ => {}
        }
        self.active_tx_buf.clear();
        self.active_rx_buf.clear();
        self.cmd_state = SpiCmdState::Idle;
    }

    fn spi_transfer(&mut self, mosi: u8) -> u8 {
        match self.cmd_state {
            SpiCmdState::Idle => {
                let status = self.status_byte();
                match mosi {
                    0x00..=0x1F => {
                        self.cmd_state = SpiCmdState::ReadReg {
                            reg: mosi & 0x1F,
                            byte_idx: 0,
                        };
                    }
                    0x20..=0x3F => {
                        self.cmd_state = SpiCmdState::WriteReg {
                            reg: mosi & 0x1F,
                            byte_idx: 0,
                        };
                    }
                    CMD_R_RX_PL_WID => {
                        self.cmd_state = SpiCmdState::ReadRxPlWid;
                    }
                    CMD_R_RX_PAYLOAD => {
                        self.active_rx_buf = self
                            .rx_fifo
                            .pop_front()
                            .map(|(_, data)| data)
                            .unwrap_or_default();
                        self.cmd_state = SpiCmdState::ReadRxPayload { byte_idx: 0 };
                    }
                    CMD_W_TX_PAYLOAD => {
                        self.active_tx_buf.clear();
                        self.cmd_state = SpiCmdState::WriteTxPayload { no_ack: false };
                    }
                    CMD_W_TX_PAYLOAD_NOACK => {
                        self.active_tx_buf.clear();
                        self.cmd_state = SpiCmdState::WriteTxPayload { no_ack: true };
                    }
                    CMD_W_ACK_PAYLOAD_BASE..=CMD_W_ACK_PAYLOAD_END => {
                        self.active_tx_buf.clear();
                        self.cmd_state = SpiCmdState::WriteAckPayload {
                            pipe: mosi - CMD_W_ACK_PAYLOAD_BASE,
                        };
                    }
                    CMD_FLUSH_TX => {
                        self.tx_fifo.clear();
                        self.pending_esb = None;
                        self.cmd_state = SpiCmdState::Ignore;
                    }
                    CMD_FLUSH_RX => {
                        self.rx_fifo.clear();
                        self.cmd_state = SpiCmdState::Ignore;
                    }
                    CMD_REUSE_TX_PL | CMD_NOP => {
                        self.cmd_state = SpiCmdState::Ignore;
                    }
                    _ => {
                        self.cmd_state = SpiCmdState::Ignore;
                    }
                }
                status
            }
            SpiCmdState::ReadReg { reg, byte_idx } => {
                let out = self.read_reg_byte(reg, byte_idx);
                self.cmd_state = SpiCmdState::ReadReg {
                    reg,
                    byte_idx: byte_idx + 1,
                };
                out
            }
            SpiCmdState::WriteReg { reg, byte_idx } => {
                self.write_reg_byte(reg, byte_idx, mosi);
                self.cmd_state = SpiCmdState::WriteReg {
                    reg,
                    byte_idx: byte_idx + 1,
                };
                0
            }
            SpiCmdState::ReadRxPlWid => {
                self.cmd_state = SpiCmdState::Ignore;
                self.rx_fifo
                    .front()
                    .map(|(_, d)| d.len() as u8)
                    .unwrap_or(0)
            }
            SpiCmdState::ReadRxPayload { byte_idx } => {
                let out = self.active_rx_buf.get(byte_idx).copied().unwrap_or(0);
                self.cmd_state = SpiCmdState::ReadRxPayload {
                    byte_idx: byte_idx + 1,
                };
                out
            }
            SpiCmdState::WriteTxPayload { .. } | SpiCmdState::WriteAckPayload { .. } => {
                if self.active_tx_buf.len() < MAX_PAYLOAD_LEN {
                    self.active_tx_buf.push(mosi);
                }
                0
            }
            SpiCmdState::Ignore => 0,
        }
    }
}

/// Thread-safe handle for inspecting an [`Nrf24l01`] instance and wiring its `IRQ` output pin.
#[derive(Clone)]
pub struct Nrf24Handle {
    state: Arc<Mutex<Nrf24State>>,
    irq_sink: IrqSink,
}

impl Nrf24Handle {
    /// Installs a callback invoked whenever the active-low `IRQ` pin changes level.
    pub fn set_irq_sink<F>(&self, sink: F)
    where
        F: FnMut(bool) + Send + 'static,
    {
        if let Ok(mut slot) = self.irq_sink.lock() {
            *slot = Some(Box::new(sink));
        }
    }

    /// Manually drives the `CE` (Chip Enable) line (useful in unit tests or GPIO listeners).
    pub fn set_ce(&self, high: bool) {
        if let Ok(mut s) = self.state.lock() {
            s.ce_high = high;
            if high {
                s.flush_tx_over_air();
            }
        }
    }

    /// Returns the registered `RfMedium` endpoint id (for setting 3D position on `RfMedium`).
    pub fn endpoint_id(&self) -> usize {
        self.state.lock().map(|s| s.endpoint_id).unwrap_or(0)
    }

    /// Returns the current `STATUS` register value.
    pub fn status(&self) -> u8 {
        self.state.lock().map(|s| s.status_byte()).unwrap_or(0)
    }

    /// Returns the current `OBSERVE_TX` register value (`PLOS_CNT[7:4] | ARC_CNT[3:0]`).
    pub fn observe_tx(&self) -> u8 {
        self.state.lock().map(|s| s.observe_tx_byte()).unwrap_or(0)
    }

    /// Returns the current `RPD` (Received Power Detector) register value (`0` or `1`).
    pub fn rpd(&self) -> u8 {
        self.state.lock().map(|s| s.rpd).unwrap_or(0)
    }

    /// Returns the current number of queued RX packets.
    pub fn rx_fifo_len(&self) -> usize {
        self.state.lock().map(|s| s.rx_fifo.len()).unwrap_or(0)
    }
}

/// Nordic nRF24L01+ SPI transceiver connected to a shared [`RfMedium`].
#[derive(Clone)]
pub struct Nrf24l01 {
    state: Arc<Mutex<Nrf24State>>,
    config: Nrf24Config,
    irq_sink: IrqSink,
}

impl Nrf24l01 {
    /// Creates a new nRF24L01+ transceiver registered on `medium`.
    pub fn new(medium: RfMedium, config: Nrf24Config) -> Self {
        let irq_sink: IrqSink = Arc::new(Mutex::new(None));
        let state = Arc::new(Mutex::new(Nrf24State::new(
            medium.clone(),
            irq_sink.clone(),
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
            next_tick_state
                .try_lock()
                .ok()?
                .pending_esb
                .as_ref()
                .map(|p| p.deadline_ps)
        });
        if let Ok(mut s) = state.lock() {
            s.endpoint_id = endpoint_id;
        }
        Self {
            state,
            config,
            irq_sink,
        }
    }

    /// Returns a thread-safe handle for inspection and `IRQ` sink wiring.
    pub fn handle(&self) -> Nrf24Handle {
        Nrf24Handle {
            state: self.state.clone(),
            irq_sink: self.irq_sink.clone(),
        }
    }
}

impl SpiSlave for Nrf24l01 {
    fn transfer(&mut self, mosi: u8) -> u8 {
        self.state
            .lock()
            .map(|mut s| s.spi_transfer(mosi))
            .unwrap_or(0)
    }

    fn chip_select(&mut self, active: bool) {
        if let Ok(mut s) = self.state.lock() {
            if !active && s.cs_active {
                s.finish_spi_transaction();
            }
            s.cs_active = active;
            if active {
                s.cmd_state = SpiCmdState::Idle;
            }
        }
    }

    fn reset(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            s.reset_regs();
        }
    }

    fn gpio_pin_changed(&mut self, port: char, pin: u8, high: bool) {
        if self
            .config
            .ce_pin
            .as_ref()
            .is_some_and(|p| p.matches(port, pin))
            && let Ok(mut s) = self.state.lock()
        {
            s.ce_high = high;
            if high {
                s.flush_tx_over_air();
            }
        }
        if self
            .config
            .csn_pin
            .as_ref()
            .is_some_and(|p| p.matches(port, pin))
        {
            // CSN is active-low.
            self.chip_select(!high);
        }
    }

    fn uses_manual_cs(&self) -> bool {
        self.config.csn_pin.is_some()
    }
}

impl GpioListener for Nrf24l01 {
    fn pin_changed(&mut self, port: char, pin: u8, high: bool) {
        self.gpio_pin_changed(port, pin, high);
    }
}
