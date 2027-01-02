//! ESP32-C3 I2C Controller (`I2C0`, `0x6001_3000`, size `0x1000`).
//!
//! Reference: ESP32-C3 TRM Chapter 27 (I2C Controller).
//! Registers: `0x00` SCL_LOW_PERIOD, `0x04` CTR, `0x08` SR (`RESP_REC` bit 0: 1=ACK, 0=NACK on
//! ESP32-C3/C6 v2 controller per `esp-hal`; `BUS_BUSY` bit 4), `0x18` FIFO_CONF (`RX_FIFO_RST`
//! bit 12, `TX_FIFO_RST` bit 13), `0x1C` DATA, `0x20` INT_RAW, `0x24` INT_CLR, `0x28` INT_ENA,
//! `0x2C` INT_ST, `0x38` SCL_HIGH_PERIOD, `0x58..0x74` COMD0..7.
//!
//! Executes `COMD0..7` opcode sequences (`6`=RSTART, `1`=WRITE, `3`=READ, `2`=STOP, `4`=END)
//! when `CTR.TRANS_START` (bit 5) is written, forwarding bytes to `I2cSlave`, with lazy
//! SCL-based bus duration tracking (`EventScheduler` is only used when `INT_TRANS_COMPLETE`
//! interrupt is enabled).

use std::collections::VecDeque;

use rsemu_core::{
    AccessWidth, EventToken, I2cSlave, MmioPeripheral, SimContext, SimTimePs, cycles_to_ps,
};

use crate::{extract_read, merge_write};

const CTR_TRANS_START: u32 = 1 << 5;
const SR_BUS_BUSY: u32 = 1 << 4;
const FIFO_CONF_RX_RST: u32 = 1 << 12;
const FIFO_CONF_TX_RST: u32 = 1 << 13;
const INT_END_DETECT: u32 = 1 << 3;
const INT_TRANS_COMPLETE: u32 = 1 << 7;
const INT_NACK: u32 = 1 << 10;
const TAG_TRANS_COMPLETE: u32 = 1;

/// ESP32-C3 I2C master peripheral.
pub struct Esp32C3I2c {
    name: String,
    irq_source: Option<u32>,
    slave: Option<Box<dyn I2cSlave>>,
    scl_low_period: u32,
    scl_high_period: u32,
    ctr: u32,
    fifo_conf: u32,
    tx_fifo: VecDeque<u8>,
    rx_fifo: VecDeque<u8>,
    int_raw: u32,
    int_ena: u32,
    comd: [u32; 8],
    addressed: bool,
    last_ack: bool,
    busy_until_ps: SimTimePs,
    pending_done_mask: u8,
    trans_complete_pending: bool,
    trans_event: Option<EventToken>,
}

impl Esp32C3I2c {
    /// Creates a new ESP32-C3 I2C peripheral instance.
    pub fn new(
        name: impl Into<String>,
        irq_source: Option<u32>,
        slave: Option<Box<dyn I2cSlave>>,
    ) -> Self {
        Self {
            name: name.into(),
            irq_source,
            slave,
            scl_low_period: 0,
            scl_high_period: 0,
            ctr: 0,
            fifo_conf: 0,
            tx_fifo: VecDeque::new(),
            rx_fifo: VecDeque::new(),
            int_raw: 0,
            int_ena: 0,
            comd: [0; 8],
            addressed: false,
            last_ack: true,
            busy_until_ps: 0,
            pending_done_mask: 0,
            trans_complete_pending: false,
            trans_event: None,
        }
    }

    fn byte_time_ps(&self, ctx: &SimContext<'_>) -> SimTimePs {
        let scl_period = self.scl_low_period.saturating_add(self.scl_high_period);
        let scl_hz = if scl_period > 0 {
            let apb = ctx.clock_hz("apb").max(1);
            (apb / u64::from(scl_period)).max(1)
        } else {
            100_000
        };
        // 8 data bits + 1 ACK bit = 9 SCL cycles per byte.
        cycles_to_ps(9, scl_hz).max(1)
    }

    fn update_timing(&mut self, now_ps: SimTimePs) {
        if now_ps >= self.busy_until_ps {
            if self.pending_done_mask != 0 {
                for i in 0..8 {
                    if (self.pending_done_mask & (1u8 << i)) != 0 {
                        self.comd[i] |= 1 << 31;
                    }
                }
                self.pending_done_mask = 0;
            }
            if self.trans_complete_pending {
                self.trans_complete_pending = false;
                self.int_raw |= INT_TRANS_COMPLETE;
            }
        }
    }

    fn execute_commands(&mut self, ctx: &mut SimContext<'_>) {
        let mut bytes_transferred = 0u64;
        let mut saw_stop = false;
        let mut done_mask = 0u8;
        for i in 0..8 {
            let cmd = self.comd[i];
            let opcode = (cmd >> 11) & 0x7;
            let byte_num = (cmd & 0xFF) as usize;
            match opcode {
                6 => {
                    // RSTART / START
                    self.addressed = false;
                }
                1 => {
                    // WRITE bytes from TX FIFO
                    for _ in 0..byte_num {
                        let Some(b) = self.tx_fifo.pop_front() else {
                            break;
                        };
                        bytes_transferred += 1;
                        if !self.addressed {
                            let ack = self
                                .slave
                                .as_mut()
                                .is_some_and(|s| s.address(b >> 1, (b & 1) != 0));
                            self.last_ack = ack;
                            if !ack {
                                self.int_raw |= INT_NACK;
                            }
                            self.addressed = true;
                        } else if let Some(s) = self.slave.as_mut() {
                            s.write_byte(b);
                            self.last_ack = true;
                        }
                    }
                }
                3 => {
                    // READ bytes into RX FIFO
                    for _ in 0..byte_num {
                        bytes_transferred += 1;
                        let b = self.slave.as_mut().map_or(0xFF, |s| s.read_byte());
                        self.rx_fifo.push_back(b);
                    }
                }
                2 => {
                    // STOP
                    if let Some(s) = self.slave.as_mut() {
                        s.stop();
                    }
                    self.addressed = false;
                    done_mask |= 1u8 << i;
                    saw_stop = true;
                    break;
                }
                4 => {
                    // END
                    done_mask |= 1u8 << i;
                    self.int_raw |= INT_END_DETECT;
                    break;
                }
                _ => break,
            }
            done_mask |= 1u8 << i;
        }
        let dur_ps = self
            .byte_time_ps(ctx)
            .saturating_mul(bytes_transferred.max(1));
        self.busy_until_ps = ctx.now_ps().saturating_add(dur_ps);
        self.pending_done_mask = done_mask;
        if saw_stop {
            self.trans_complete_pending = true;
            if (self.int_ena & INT_TRANS_COMPLETE) != 0 {
                if let Some(tok) = self.trans_event.take() {
                    ctx.cancel_event(tok);
                }
                self.trans_event = Some(ctx.schedule_after(dur_ps.max(1), TAG_TRANS_COMPLETE));
            }
        }
        if (self.int_raw & self.int_ena) != 0
            && let Some(src) = self.irq_source
        {
            ctx.raise_irq(src);
        }
    }
}

impl MmioPeripheral for Esp32C3I2c {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        self.update_timing(ctx.now_ps());
        let word = match reg {
            0x00 => self.scl_low_period,
            0x04 => self.ctr,
            0x08 => {
                let rx_cnt = (self.rx_fifo.len().min(31)) as u32;
                let tx_cnt = (self.tx_fifo.len().min(31)) as u32;
                let busy = if ctx.now_ps() < self.busy_until_ps {
                    SR_BUS_BUSY
                } else {
                    0
                };
                // ESP32-C3/C6 I2C v2 controller: `esp-hal` treats RESP_REC=1 as ACK, 0 as NACK.
                u32::from(self.last_ack) | busy | (rx_cnt << 8) | (tx_cnt << 18)
            }
            0x18 => self.fifo_conf,
            0x1C => u32::from(self.rx_fifo.pop_front().unwrap_or(0)),
            0x20 => self.int_raw,
            0x28 => self.int_ena,
            0x2C => self.int_raw & self.int_ena,
            0x38 => self.scl_high_period,
            0x58..=0x74 => self.comd[((reg - 0x58) / 4) as usize],
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        let w = merge_write(0, offset, width, value);
        match reg {
            0x00 => self.scl_low_period = w & 0x1FF,
            0x04 => {
                self.ctr = w & !CTR_TRANS_START;
                if (w & CTR_TRANS_START) != 0 {
                    self.execute_commands(ctx);
                }
            }
            0x18 => {
                self.fifo_conf = w;
                if (w & FIFO_CONF_RX_RST) != 0 {
                    self.rx_fifo.clear();
                }
                if (w & FIFO_CONF_TX_RST) != 0 {
                    self.tx_fifo.clear();
                }
            }
            0x1C => {
                if self.tx_fifo.len() < 32 {
                    self.tx_fifo.push_back((value & 0xFF) as u8);
                }
            }
            0x24 => {
                // INT_CLR (W1C)
                self.int_raw &= !w;
                if (w & INT_TRANS_COMPLETE) != 0 {
                    self.trans_complete_pending = false;
                    if let Some(tok) = self.trans_event.take() {
                        ctx.cancel_event(tok);
                    }
                }
                if (self.int_raw & self.int_ena) == 0
                    && let Some(src) = self.irq_source
                {
                    ctx.lower_irq(src);
                }
            }
            0x28 => {
                self.int_ena = w;
                self.update_timing(ctx.now_ps());
                if self.trans_complete_pending
                    && (self.int_ena & INT_TRANS_COMPLETE) != 0
                    && self.trans_event.is_none()
                {
                    let delay = self.busy_until_ps.saturating_sub(ctx.now_ps()).max(1);
                    self.trans_event = Some(ctx.schedule_after(delay, TAG_TRANS_COMPLETE));
                }
                if let Some(src) = self.irq_source {
                    if (self.int_raw & self.int_ena) != 0 {
                        ctx.raise_irq(src);
                    } else {
                        ctx.lower_irq(src);
                    }
                }
            }
            0x38 => self.scl_high_period = w & 0x1FF,
            0x58..=0x74 => self.comd[((reg - 0x58) / 4) as usize] = w,
            _ => {}
        }
    }

    fn on_event(&mut self, tag: u32, ctx: &mut SimContext<'_>) {
        if tag == TAG_TRANS_COMPLETE {
            self.trans_event = None;
            self.update_timing(self.busy_until_ps);
            if (self.int_raw & self.int_ena) != 0
                && let Some(src) = self.irq_source
            {
                ctx.raise_irq(src);
            }
        }
    }

    fn reset(&mut self) {
        self.scl_low_period = 0;
        self.scl_high_period = 0;
        self.ctr = 0;
        self.fifo_conf = 0;
        self.tx_fifo.clear();
        self.rx_fifo.clear();
        self.int_raw = 0;
        self.int_ena = 0;
        self.comd = [0; 8];
        self.addressed = false;
        self.last_ack = true;
        self.busy_until_ps = 0;
        self.pending_done_mask = 0;
        self.trans_complete_pending = false;
        self.trans_event = None;
        if let Some(slave) = self.slave.as_mut() {
            slave.reset();
        }
    }
}
