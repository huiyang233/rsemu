//! STM32 DMA v1 (channel model: F1/G4) and DMA v2 (stream model: F2/F4/F7).
//!
//! References: RM0008 Section 13.4 (v1), RM0090 Section 10.5 (v2).
//! Executes bulk RAM-to-RAM transfers directly through `SimContext::dma_read` / `dma_write`
//! and schedules half-transfer (HT) and transfer-complete (TC) interrupt events via
//! `EventScheduler`.

use rsemu_core::{AccessWidth, MmioPeripheral, SimContext, cycles_to_ps};

use crate::{extract_read, merge_write};

const TAG_CH_TC_BASE: u32 = 100;
const TAG_CH_HT_BASE: u32 = 200;

/// Single DMA v1 channel register state.
#[derive(Debug, Default, Clone, Copy)]
struct DmaChannel {
    ccr: u32,
    cndtr: u32,
    cpar: u32,
    cmar: u32,
}

/// STM32 DMA v1 controller (up to 7 channels per controller).
pub struct Stm32DmaV1 {
    name: String,
    clock_domain: String,
    irqs: [Option<u32>; 7],
    isr: u32,
    channels: [DmaChannel; 7],
}

impl Stm32DmaV1 {
    /// Creates a new DMA v1 controller.
    pub fn new(
        name: impl Into<String>,
        clock_domain: impl Into<String>,
        irqs: [Option<u32>; 7],
    ) -> Self {
        Self {
            name: name.into(),
            clock_domain: clock_domain.into(),
            irqs,
            isr: 0,
            channels: [DmaChannel::default(); 7],
        }
    }

    fn start_channel(&mut self, idx: usize, ctx: &mut SimContext<'_>) {
        let ch = self.channels[idx];
        let count = ch.cndtr as usize;
        if count == 0 {
            return;
        }
        let m2m = (ch.ccr & (1 << 14)) != 0;
        let elem_bytes = match (ch.ccr >> 8) & 0x3 {
            1 => 2,
            2 => 4,
            _ => 1,
        };
        let total_bytes = count.saturating_mul(elem_bytes);
        if m2m {
            let dir_m2p = (ch.ccr & (1 << 4)) != 0;
            let (src, dst) = if dir_m2p {
                (u64::from(ch.cmar), u64::from(ch.cpar))
            } else {
                (u64::from(ch.cpar), u64::from(ch.cmar))
            };
            let mut buf = vec![0u8; total_bytes];
            if ctx.dma_read(src, &mut buf).is_ok() {
                let _ = ctx.dma_write(dst, &buf);
            }
        }
        let hclk = ctx.clock_hz(&self.clock_domain).max(1);
        let dur_ps = cycles_to_ps(count as u64, hclk).max(1);
        if (ch.ccr & (1 << 2)) != 0 {
            ctx.schedule_after((dur_ps / 2).max(1), TAG_CH_HT_BASE + idx as u32);
        }
        ctx.schedule_after(dur_ps, TAG_CH_TC_BASE + idx as u32);
    }
}

impl MmioPeripheral for Stm32DmaV1 {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = match reg {
            0x00 => self.isr,
            0x08..=0x90 => {
                let rel = reg - 0x08;
                let idx = (rel / 0x14) as usize;
                let sub = rel % 0x14;
                if idx < 7 {
                    match sub {
                        0x00 => self.channels[idx].ccr,
                        0x04 => self.channels[idx].cndtr,
                        0x08 => self.channels[idx].cpar,
                        0x0C => self.channels[idx].cmar,
                        _ => 0,
                    }
                } else {
                    0
                }
            }
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        match reg {
            0x04 => {
                // IFCR (W1C)
                let clr = merge_write(0, offset, width, value);
                self.isr &= !clr;
            }
            0x08..=0x90 => {
                let rel = reg - 0x08;
                let idx = (rel / 0x14) as usize;
                let sub = rel % 0x14;
                if idx >= 7 {
                    return;
                }
                match sub {
                    0x00 => {
                        let prev_en = (self.channels[idx].ccr & 1) != 0;
                        let next = merge_write(self.channels[idx].ccr, offset, width, value);
                        self.channels[idx].ccr = next;
                        if !prev_en && (next & 1) != 0 {
                            self.start_channel(idx, ctx);
                        }
                    }
                    0x04 => {
                        self.channels[idx].cndtr =
                            merge_write(self.channels[idx].cndtr, offset, width, value) & 0xFFFF;
                    }
                    0x08 => {
                        self.channels[idx].cpar =
                            merge_write(self.channels[idx].cpar, offset, width, value);
                    }
                    0x0C => {
                        self.channels[idx].cmar =
                            merge_write(self.channels[idx].cmar, offset, width, value);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn on_event(&mut self, tag: u32, ctx: &mut SimContext<'_>) {
        if (TAG_CH_HT_BASE..TAG_CH_HT_BASE + 7).contains(&tag) {
            let idx = (tag - TAG_CH_HT_BASE) as usize;
            self.isr |= 1u32 << (idx * 4 + 2); // HTIF
            if (self.channels[idx].ccr & (1 << 2)) != 0
                && let Some(irq) = self.irqs[idx]
            {
                ctx.raise_irq(irq);
            }
        } else if (TAG_CH_TC_BASE..TAG_CH_TC_BASE + 7).contains(&tag) {
            let idx = (tag - TAG_CH_TC_BASE) as usize;
            self.channels[idx].cndtr = 0;
            self.channels[idx].ccr &= !1;
            self.isr |= (1u32 << (idx * 4)) | (1u32 << (idx * 4 + 1)); // GIF + TCIF
            if (self.channels[idx].ccr & (1 << 1)) != 0
                && let Some(irq) = self.irqs[idx]
            {
                ctx.raise_irq(irq);
            }
        }
    }

    fn reset(&mut self) {
        self.isr = 0;
        self.channels = [DmaChannel::default(); 7];
    }
}

/// Single DMA v2 stream register state.
#[derive(Debug, Default, Clone, Copy)]
struct DmaStream {
    cr: u32,
    ndtr: u32,
    par: u32,
    m0ar: u32,
    m1ar: u32,
    fcr: u32,
}

/// STM32 DMA v2 controller (8 streams per controller, e.g., STM32F407 DMA1/DMA2).
pub struct Stm32DmaV2 {
    name: String,
    clock_domain: String,
    irqs: [Option<u32>; 8],
    lisr: u32,
    hisr: u32,
    streams: [DmaStream; 8],
}

impl Stm32DmaV2 {
    /// Creates a new DMA v2 stream controller.
    pub fn new(
        name: impl Into<String>,
        clock_domain: impl Into<String>,
        irqs: [Option<u32>; 8],
    ) -> Self {
        Self {
            name: name.into(),
            clock_domain: clock_domain.into(),
            irqs,
            lisr: 0,
            hisr: 0,
            streams: [DmaStream::default(); 8],
        }
    }

    fn set_stream_flag(&mut self, stream: usize, bit_off: u32) {
        let shift = match stream % 4 {
            0 => 0,
            1 => 6,
            2 => 16,
            _ => 22,
        } + bit_off;
        if stream < 4 {
            self.lisr |= 1u32 << shift;
        } else {
            self.hisr |= 1u32 << shift;
        }
    }

    fn start_stream(&mut self, idx: usize, ctx: &mut SimContext<'_>) {
        let st = self.streams[idx];
        let count = st.ndtr as usize;
        if count == 0 {
            return;
        }
        let dir = (st.cr >> 6) & 0x3; // 0=P2M, 1=M2P, 2=M2M
        let psize = match (st.cr >> 11) & 0x3 {
            1 => 2,
            2 => 4,
            _ => 1,
        };
        let total_bytes = count.saturating_mul(psize);
        if dir == 2 {
            let mut buf = vec![0u8; total_bytes];
            if ctx.dma_read(u64::from(st.par), &mut buf).is_ok() {
                let _ = ctx.dma_write(u64::from(st.m0ar), &buf);
            }
        }
        let hclk = ctx.clock_hz(&self.clock_domain).max(1);
        let dur_ps = cycles_to_ps(count as u64, hclk).max(1);
        if (st.cr & (1 << 3)) != 0 {
            ctx.schedule_after((dur_ps / 2).max(1), TAG_CH_HT_BASE + idx as u32);
        }
        ctx.schedule_after(dur_ps, TAG_CH_TC_BASE + idx as u32);
    }
}

impl MmioPeripheral for Stm32DmaV2 {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = match reg {
            0x00 => self.lisr,
            0x04 => self.hisr,
            0x10..=0xCC => {
                let rel = reg - 0x10;
                let idx = (rel / 0x18) as usize;
                let sub = rel % 0x18;
                if idx < 8 {
                    match sub {
                        0x00 => self.streams[idx].cr,
                        0x04 => self.streams[idx].ndtr,
                        0x08 => self.streams[idx].par,
                        0x0C => self.streams[idx].m0ar,
                        0x10 => self.streams[idx].m1ar,
                        0x14 => self.streams[idx].fcr,
                        _ => 0,
                    }
                } else {
                    0
                }
            }
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        match reg {
            0x08 => self.lisr &= !merge_write(0, offset, width, value),
            0x0C => self.hisr &= !merge_write(0, offset, width, value),
            0x10..=0xCC => {
                let rel = reg - 0x10;
                let idx = (rel / 0x18) as usize;
                let sub = rel % 0x18;
                if idx >= 8 {
                    return;
                }
                match sub {
                    0x00 => {
                        let prev_en = (self.streams[idx].cr & 1) != 0;
                        let next = merge_write(self.streams[idx].cr, offset, width, value);
                        self.streams[idx].cr = next;
                        if !prev_en && (next & 1) != 0 {
                            self.start_stream(idx, ctx);
                        }
                    }
                    0x04 => {
                        self.streams[idx].ndtr =
                            merge_write(self.streams[idx].ndtr, offset, width, value) & 0xFFFF;
                    }
                    0x08 => {
                        self.streams[idx].par =
                            merge_write(self.streams[idx].par, offset, width, value)
                    }
                    0x0C => {
                        self.streams[idx].m0ar =
                            merge_write(self.streams[idx].m0ar, offset, width, value)
                    }
                    0x10 => {
                        self.streams[idx].m1ar =
                            merge_write(self.streams[idx].m1ar, offset, width, value)
                    }
                    0x14 => {
                        self.streams[idx].fcr =
                            merge_write(self.streams[idx].fcr, offset, width, value)
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn on_event(&mut self, tag: u32, ctx: &mut SimContext<'_>) {
        if (TAG_CH_HT_BASE..TAG_CH_HT_BASE + 8).contains(&tag) {
            let idx = (tag - TAG_CH_HT_BASE) as usize;
            self.set_stream_flag(idx, 4); // HTIF
            if (self.streams[idx].cr & (1 << 3)) != 0
                && let Some(irq) = self.irqs[idx]
            {
                ctx.raise_irq(irq);
            }
        } else if (TAG_CH_TC_BASE..TAG_CH_TC_BASE + 8).contains(&tag) {
            let idx = (tag - TAG_CH_TC_BASE) as usize;
            self.streams[idx].ndtr = 0;
            self.streams[idx].cr &= !1;
            self.set_stream_flag(idx, 5); // TCIF
            if (self.streams[idx].cr & (1 << 4)) != 0
                && let Some(irq) = self.irqs[idx]
            {
                ctx.raise_irq(irq);
            }
        }
    }

    fn reset(&mut self) {
        self.lisr = 0;
        self.hisr = 0;
        self.streams = [DmaStream::default(); 8];
    }
}
