//! ESP32-C3 General-Purpose SPI2 (`GPSPI2`, `0x6002_4000`, size `0x1000`).
//!
//! Reference: ESP32-C3 TRM Chapter 25 (SPI Controller).
//! Executes user-defined half/full-duplex transfers from `W0..W15` on `CMD.USR` (bit 24)
//! and tracks real transfer duration from `CLOCK` prescaler via lazy timestamps.

use rsemu_core::{
    AccessWidth, EventToken, MmioPeripheral, SimContext, SimTimePs, SpiSlave, cycles_to_ps,
};

use crate::{extract_read, merge_write};

const CMD_UPDATE: u32 = 1 << 23;
const CMD_USR: u32 = 1 << 24;
const INT_TRANS_DONE: u32 = 1 << 12;
const TAG_DONE: u32 = 1;

/// ESP32-C3 GPSPI2 peripheral connected to an optional `SpiSlave`.
pub struct Esp32C3Spi {
    name: String,
    clock_domain: String,
    irq_source: Option<u32>,
    slave: Option<Box<dyn SpiSlave>>,
    cmd: u32,
    addr: u32,
    ctrl: u32,
    clock: u32,
    user: u32,
    ms_dlen: u32,
    data_buf: [u32; 16],
    int_ena: u32,
    int_raw: u32,
    busy_until_ps: SimTimePs,
    event: Option<EventToken>,
}

impl Esp32C3Spi {
    /// Creates a new ESP32-C3 GPSPI2 peripheral instance.
    pub fn new(
        name: impl Into<String>,
        clock_domain: impl Into<String>,
        irq_source: Option<u32>,
        slave: Option<Box<dyn SpiSlave>>,
    ) -> Self {
        Self {
            name: name.into(),
            clock_domain: clock_domain.into(),
            irq_source,
            slave,
            cmd: 0,
            addr: 0,
            ctrl: 0,
            clock: 1 << 31, // CLK_EQU_SYSCLK
            user: 0,
            ms_dlen: 0,
            data_buf: [0; 16],
            int_ena: 0,
            int_raw: 0,
            busy_until_ps: 0,
            event: None,
        }
    }

    fn sck_hz(&self, ctx: &SimContext<'_>) -> u64 {
        let base = ctx.clock_hz(&self.clock_domain).max(1);
        if (self.clock & (1 << 31)) != 0 {
            return base;
        }
        let pre = u64::from(((self.clock >> 18) & 0xF) + 1);
        let cnt = u64::from(((self.clock >> 12) & 0x3F) + 1);
        (base / (pre * cnt)).max(1)
    }

    fn start_usr_transfer(&mut self, ctx: &mut SimContext<'_>) {
        let bits = (self.ms_dlen & 0x0003_FFFF).saturating_add(1);
        let nbytes = bits.div_ceil(8).min(64) as usize;
        if let Some(slave) = self.slave.as_mut() {
            let manual_cs = slave.uses_manual_cs();
            if !manual_cs {
                slave.chip_select(true);
            }
            for i in 0..nbytes {
                let word_idx = i / 4;
                let shift = (i % 4) * 8;
                let mosi = ((self.data_buf[word_idx] >> shift) & 0xFF) as u8;
                let miso = slave.transfer(mosi);
                self.data_buf[word_idx] =
                    (self.data_buf[word_idx] & !(0xFFu32 << shift)) | (u32::from(miso) << shift);
            }
            if !manual_cs {
                slave.chip_select(false);
            }
        }
        let sck = self.sck_hz(ctx);
        let dur_ps = cycles_to_ps(u64::from(bits), sck).max(1);
        self.busy_until_ps = ctx.now_ps().saturating_add(dur_ps);
        self.int_raw &= !INT_TRANS_DONE;
        if (self.int_ena & INT_TRANS_DONE) != 0 {
            if let Some(tok) = self.event.take() {
                ctx.cancel_event(tok);
            }
            self.event = Some(ctx.schedule_after(dur_ps, TAG_DONE));
        }
    }
}

impl MmioPeripheral for Esp32C3Spi {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        if ctx.now_ps() >= self.busy_until_ps && (self.cmd & CMD_USR) != 0 {
            self.cmd &= !CMD_USR;
            self.int_raw |= INT_TRANS_DONE;
        }
        let word = match reg {
            0x00 => self.cmd,
            0x04 => self.addr,
            0x08 => self.ctrl,
            0x0C => self.clock,
            0x10 => self.user,
            0x1C => self.ms_dlen,
            0x34 => self.int_ena,
            0x3C => self.int_raw,
            0x40 => self.int_raw & self.int_ena,
            0x98..=0xD4 => self.data_buf[((reg - 0x98) / 4) as usize],
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        let w = merge_write(0, offset, width, value);
        match reg {
            0x00 => {
                // TRM: CMD.UPDATE (bit 23) synchronizes APB->SPI registers and self-clears immediately.
                self.cmd = w & !CMD_UPDATE;
                if (w & CMD_USR) != 0 {
                    self.start_usr_transfer(ctx);
                }
            }
            0x04 => self.addr = w,
            0x08 => self.ctrl = w,
            0x0C => self.clock = w,
            0x10 => self.user = w,
            0x1C => self.ms_dlen = w,
            0x34 => {
                self.int_ena = w;
                if let Some(src) = self.irq_source {
                    if (self.int_raw & self.int_ena) != 0 {
                        ctx.raise_irq(src);
                    } else {
                        ctx.lower_irq(src);
                    }
                }
            }
            0x38 => {
                self.int_raw &= !w;
                if (self.int_raw & self.int_ena) == 0
                    && let Some(src) = self.irq_source
                {
                    ctx.lower_irq(src);
                }
            }
            0x98..=0xD4 => {
                let idx = ((reg - 0x98) / 4) as usize;
                self.data_buf[idx] = merge_write(self.data_buf[idx], offset, width, value);
            }
            _ => {}
        }
    }

    fn on_event(&mut self, tag: u32, ctx: &mut SimContext<'_>) {
        if tag == TAG_DONE {
            self.event = None;
            self.cmd &= !CMD_USR;
            self.int_raw |= INT_TRANS_DONE;
            if (self.int_ena & INT_TRANS_DONE) != 0
                && let Some(src) = self.irq_source
            {
                ctx.raise_irq(src);
            }
        }
    }

    fn reset(&mut self) {
        self.cmd = 0;
        self.addr = 0;
        self.ctrl = 0;
        self.clock = 1 << 31;
        self.user = 0;
        self.ms_dlen = 0;
        self.data_buf = [0; 16];
        self.int_ena = 0;
        self.int_raw = 0;
        self.busy_until_ps = 0;
        self.event = None;
        if let Some(slave) = self.slave.as_mut() {
            slave.reset();
        }
    }
}
