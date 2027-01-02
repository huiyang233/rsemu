//! STM32 SPI v2 IP block with byte-packing FIFO (`FRXTH`) support (STM32F0/F3/F7/G0/G4/L4).
//!
//! Reference: STM32G4xx RM0440 Section 39.6.
//! Register map: `0x00` CR1, `0x04` CR2, `0x08` SR, `0x0C` DR (8-bit or 16-bit FIFO access).

use std::collections::VecDeque;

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
const CR2_FRXTH: u32 = 1 << 12;
const TAG_DONE: u32 = 1;

/// STM32 SPI v2 peripheral supporting 8-bit and 16-bit FIFO transfers.
pub struct Stm32SpiV2 {
    name: String,
    clock_domain: String,
    irq: Option<u32>,
    slave: Option<Box<dyn SpiSlave>>,
    cr1: u32,
    cr2: u32,
    rx_fifo: VecDeque<u8>,
    busy_until_ps: SimTimePs,
    event: Option<EventToken>,
}

impl Stm32SpiV2 {
    /// Creates a new SPI v2 peripheral instance.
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
            cr2: 0x0700, // 8-bit data size reset default
            rx_fifo: VecDeque::new(),
            busy_until_ps: 0,
            event: None,
        }
    }

    fn byte_time_ps(&self, ctx: &SimContext<'_>, count: u64) -> SimTimePs {
        let pclk = ctx.clock_hz(&self.clock_domain).max(1);
        let br = (self.cr1 >> 3) & 0x7;
        let div = 2u64 << br;
        let sck_hz = (pclk / div).max(1);
        cycles_to_ps(8 * count, sck_hz).max(1)
    }

    fn status_word(&self, ctx: &SimContext<'_>) -> u32 {
        let done = ctx.now_ps() >= self.busy_until_ps;
        let mut sr = 0u32;
        if done {
            sr |= SR_TXE;
        } else {
            sr |= SR_BSY;
        }
        let rx_threshold = if (self.cr2 & CR2_FRXTH) != 0 { 1 } else { 2 };
        if self.rx_fifo.len() >= rx_threshold && done {
            sr |= SR_RXNE;
        }
        let fifo_lvl = (self.rx_fifo.len().min(3)) as u32;
        sr |= fifo_lvl << 9; // FRLVL
        sr
    }

    fn dma_enabled(&self) -> bool {
        (self.cr2 & (CR2_RXDMAEN | CR2_TXDMAEN)) != 0
    }

    fn irq_enabled(&self) -> bool {
        (self.cr2 & (CR2_RXNEIE | CR2_TXEIE)) != 0
    }

    fn rx_threshold(&self) -> usize {
        if (self.cr2 & CR2_FRXTH) != 0 { 1 } else { 2 }
    }

    fn maybe_notify_dma(&self, ctx: &mut SimContext<'_>) {
        if (self.cr1 & CR1_SPE) == 0 || !self.dma_enabled() {
            return;
        }
        let done = ctx.now_ps() >= self.busy_until_ps;
        let tx_ready = (self.cr2 & CR2_TXDMAEN) != 0 && done;
        let rx_ready =
            (self.cr2 & CR2_RXDMAEN) != 0 && done && self.rx_fifo.len() >= self.rx_threshold();
        if tx_ready || rx_ready {
            ctx.notify_dma_req();
        }
    }
}

impl MmioPeripheral for Stm32SpiV2 {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = match reg {
            0x00 => self.cr1,
            0x04 => self.cr2,
            0x08 => self.status_word(ctx),
            0x0C => {
                let ds_bits = ((self.cr2 >> 8) & 0xF) + 1;
                let lsbfirst = (self.cr1 & (1 << 7)) != 0;
                if width == AccessWidth::Byte {
                    u32::from(self.rx_fifo.pop_front().unwrap_or(0xFF))
                } else {
                    let b0 = u32::from(self.rx_fifo.pop_front().unwrap_or(0xFF));
                    let b1 = u32::from(self.rx_fifo.pop_front().unwrap_or(0xFF));
                    if ds_bits > 8 && !lsbfirst {
                        // 16-bit MSB-first frame: first received byte is the high byte.
                        (b0 << 8) | b1
                    } else {
                        // 8-bit data packing or LSB-first frame: first received byte is the low byte.
                        b0 | (b1 << 8)
                    }
                }
            }
            _ => 0,
        };
        if reg == 0x0C {
            word
        } else {
            extract_read(word, offset, width)
        }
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
                let ds_bits = ((self.cr2 >> 8) & 0xF) + 1;
                let lsbfirst = (self.cr1 & (1 << 7)) != 0;
                let n = if width == AccessWidth::Byte { 1 } else { 2 };
                if n == 2 && ds_bits > 8 && !lsbfirst {
                    let hi = ((value >> 8) & 0xFF) as u8;
                    let lo = (value & 0xFF) as u8;
                    for mosi in [hi, lo] {
                        let miso = self.slave.as_mut().map_or(0xFF, |s| s.transfer(mosi));
                        if self.rx_fifo.len() < 4 {
                            self.rx_fifo.push_back(miso);
                        }
                    }
                } else {
                    for i in 0..n {
                        let mosi = ((value >> (i * 8)) & 0xFF) as u8;
                        let miso = self.slave.as_mut().map_or(0xFF, |s| s.transfer(mosi));
                        if self.rx_fifo.len() < 4 {
                            self.rx_fifo.push_back(miso);
                        }
                    }
                }
                let transfer_ps = self.byte_time_ps(ctx, n as u64);
                let start = ctx.now_ps().max(self.busy_until_ps);
                self.busy_until_ps = start.saturating_add(transfer_ps);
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
            (self.cr2 & CR2_RXDMAEN) != 0 && done && self.rx_fifo.len() >= self.rx_threshold()
        };
        if ready {
            DmaReqState::Ready
        } else {
            DmaReqState::NotReady
        }
    }

    fn reset(&mut self) {
        self.cr1 = 0;
        self.cr2 = 0x0700;
        self.rx_fifo.clear();
        self.busy_until_ps = 0;
        self.event = None;
        if let Some(slave) = self.slave.as_mut() {
            slave.reset();
        }
    }
}
