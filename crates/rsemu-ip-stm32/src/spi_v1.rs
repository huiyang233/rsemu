//! STM32 SPI v1 IP block (STM32F1/F2/F4).
//!
//! Reference: RM0008 Section 25.5, RM0090 Section 28.5.
//! Register map: `0x00` CR1, `0x04` CR2, `0x08` SR, `0x0C` DR.
//!
//! Full-duplex timing:
//! - Transfers immediately call `SpiSlave::transfer(mosi)` and latch MISO for the next DR read.
//! - Uses lazy timestamp `busy_until_ps` based on `pclk / (2 << BR)` in polling mode.
//! - Schedules an event only when `TXEIE` or `RXNEIE` is enabled.

use rsemu_core::{
    AccessWidth, DmaReqState, EventToken, MmioPeripheral, SimContext, SimTimePs, SpiSlave,
    cycles_to_ps,
};

use crate::{extract_read, merge_write};

const CR1_SPE: u32 = 1 << 6;
const SR_RXNE: u32 = 1 << 0;
const SR_TXE: u32 = 1 << 1;
const SR_BSY: u32 = 1 << 7;
const CR2_RXDMAEN: u32 = 1 << 0;
const CR2_TXDMAEN: u32 = 1 << 1;
const CR2_RXNEIE: u32 = 1 << 6;
const CR2_TXEIE: u32 = 1 << 7;
const TAG_DONE: u32 = 1;

/// STM32 SPI v1 peripheral.
pub struct Stm32SpiV1 {
    name: String,
    clock_domain: String,
    irq: Option<u32>,
    slave: Option<Box<dyn SpiSlave>>,
    cr1: u32,
    cr2: u32,
    rx_latch: Option<u16>,
    busy_until_ps: SimTimePs,
    event: Option<EventToken>,
}

impl Stm32SpiV1 {
    /// Creates a new SPI v1 peripheral instance.
    pub fn new(
        name: impl Into<String>,
        clock_domain: impl Into<String>,
        irq: Option<u32>,
        slave: Option<Box<dyn SpiSlave>>,
    ) -> Self {
        Self {
            name: name.into(),
            clock_domain: clock_domain.into(),
            irq,
            slave,
            cr1: 0,
            cr2: 0,
            rx_latch: None,
            busy_until_ps: 0,
            event: None,
        }
    }

    fn byte_time_ps(&self, ctx: &SimContext<'_>) -> SimTimePs {
        let pclk = ctx.clock_hz(&self.clock_domain).max(1);
        let br = (self.cr1 >> 3) & 0x7;
        let div = 2u64 << br;
        let sck_hz = (pclk / div).max(1);
        let bits = if (self.cr1 & (1 << 11)) != 0 { 16 } else { 8 };
        cycles_to_ps(bits, sck_hz).max(1)
    }

    fn status_word(&self, ctx: &SimContext<'_>) -> u32 {
        let done = ctx.now_ps() >= self.busy_until_ps;
        let mut sr = 0u32;
        if done {
            sr |= SR_TXE;
            if self.rx_latch.is_some() {
                sr |= SR_RXNE;
            }
        } else {
            sr |= SR_BSY;
        }
        sr
    }

    fn dma_enabled(&self) -> bool {
        (self.cr2 & (CR2_RXDMAEN | CR2_TXDMAEN)) != 0
    }

    fn irq_enabled(&self) -> bool {
        (self.cr2 & (CR2_RXNEIE | CR2_TXEIE)) != 0
    }

    fn maybe_notify_dma(&self, ctx: &mut SimContext<'_>) {
        if (self.cr1 & CR1_SPE) == 0 || !self.dma_enabled() {
            return;
        }
        let done = ctx.now_ps() >= self.busy_until_ps;
        let tx_ready = (self.cr2 & CR2_TXDMAEN) != 0 && done;
        let rx_ready = (self.cr2 & CR2_RXDMAEN) != 0 && done && self.rx_latch.is_some();
        if tx_ready || rx_ready {
            ctx.notify_dma_req();
        }
    }
}

impl MmioPeripheral for Stm32SpiV1 {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let dff16 = (self.cr1 & (1 << 11)) != 0;
        let word = match reg {
            0x00 => self.cr1,
            0x04 => self.cr2,
            0x08 => self.status_word(ctx),
            0x0C => {
                let default_miso = if dff16 { 0xFFFF } else { 0xFF };
                u32::from(self.rx_latch.take().unwrap_or(default_miso))
            }
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        match reg {
            0x00 => {
                self.cr1 = merge_write(self.cr1, offset, width, value);
                self.maybe_notify_dma(ctx);
                if (self.cr1 & CR1_SPE) != 0
                    && self.dma_enabled()
                    && ctx.now_ps() < self.busy_until_ps
                    && self.event.is_none()
                {
                    let delay = self.busy_until_ps.saturating_sub(ctx.now_ps()).max(1);
                    self.event = Some(ctx.schedule_after(delay, TAG_DONE));
                }
            }
            0x04 => {
                self.cr2 = merge_write(self.cr2, offset, width, value);
                self.maybe_notify_dma(ctx);
                if (self.cr1 & CR1_SPE) != 0
                    && self.dma_enabled()
                    && ctx.now_ps() < self.busy_until_ps
                    && self.event.is_none()
                {
                    let delay = self.busy_until_ps.saturating_sub(ctx.now_ps()).max(1);
                    self.event = Some(ctx.schedule_after(delay, TAG_DONE));
                }
            }
            0x0C => {
                let dff16 = (self.cr1 & (1 << 11)) != 0;
                let lsbfirst = (self.cr1 & (1 << 7)) != 0;
                let miso_word = if dff16 {
                    let lo = (value & 0xFF) as u8;
                    let hi = ((value >> 8) & 0xFF) as u8;
                    if lsbfirst {
                        let m0 = self.slave.as_mut().map_or(0xFF, |s| s.transfer(lo));
                        let m1 = self.slave.as_mut().map_or(0xFF, |s| s.transfer(hi));
                        u16::from(m0) | (u16::from(m1) << 8)
                    } else {
                        let m0 = self.slave.as_mut().map_or(0xFF, |s| s.transfer(hi));
                        let m1 = self.slave.as_mut().map_or(0xFF, |s| s.transfer(lo));
                        (u16::from(m0) << 8) | u16::from(m1)
                    }
                } else {
                    let mosi = (value & 0xFF) as u8;
                    u16::from(self.slave.as_mut().map_or(0xFF, |s| s.transfer(mosi)))
                };
                self.rx_latch = Some(miso_word);
                let byte_ps = self.byte_time_ps(ctx);
                let start = ctx.now_ps().max(self.busy_until_ps);
                self.busy_until_ps = start.saturating_add(byte_ps);
                if self.irq_enabled() || self.dma_enabled() {
                    if let Some(tok) = self.event.take() {
                        ctx.cancel_event(tok);
                    }
                    let delay = self.busy_until_ps.saturating_sub(ctx.now_ps()).max(1);
                    self.event = Some(ctx.schedule_after(delay, TAG_DONE));
                }
            }
            _ => {}
        }
    }

    fn on_event(&mut self, tag: u32, ctx: &mut SimContext<'_>) {
        if tag == TAG_DONE {
            self.event = None;
            if self.irq_enabled()
                && let Some(irq) = self.irq
            {
                ctx.raise_irq(irq);
            }
            self.maybe_notify_dma(ctx);
        }
    }

    fn dma_req_state(
        &mut self,
        offset: u64,
        is_write: bool,
        ctx: &mut SimContext<'_>,
    ) -> DmaReqState {
        if (offset & !3) != 0x0C {
            return DmaReqState::AlwaysReady;
        }
        if (self.cr1 & CR1_SPE) == 0 {
            return DmaReqState::NotReady;
        }
        let done = ctx.now_ps() >= self.busy_until_ps;
        let ready = if is_write {
            (self.cr2 & CR2_TXDMAEN) != 0 && done
        } else {
            (self.cr2 & CR2_RXDMAEN) != 0 && done && self.rx_latch.is_some()
        };
        if ready {
            DmaReqState::Ready
        } else {
            DmaReqState::NotReady
        }
    }

    fn reset(&mut self) {
        self.cr1 = 0;
        self.cr2 = 0;
        self.rx_latch = None;
        self.busy_until_ps = 0;
        self.event = None;
        if let Some(slave) = self.slave.as_mut() {
            slave.reset();
        }
    }
}
