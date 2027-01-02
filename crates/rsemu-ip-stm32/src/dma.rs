//! STM32 DMA v1 (channel model: F1/G4) and DMA v2 (stream model: F2/F4/F7).
//!
//! References: RM0008 Section 13.4 (v1), RM0090 Section 10.5 (v2).
//! Supports M2M, M2P, and P2M transfers through `SimContext::dma_read_width` /
//! `dma_write_width` (with a bulk fast-path for contiguous equal-width M2M copies),
//! `PINC`/`MINC` address increment flags, `PSIZE`/`MSIZE` widths, `CIRC` circular reload,
//! and scheduled half-transfer (HT) / transfer-complete (TC) interrupt events.

use rsemu_core::{AccessWidth, DmaReqState, EventToken, MmioPeripheral, SimContext, cycles_to_ps};

use crate::{extract_read, merge_write};

const TAG_CH_TC_BASE: u32 = 100;
const TAG_CH_HT_BASE: u32 = 200;

fn width_from_size_bits(bits: u32) -> AccessWidth {
    match bits & 0x3 {
        1 => AccessWidth::HalfWord,
        2 => AccessWidth::Word,
        _ => AccessWidth::Byte,
    }
}

#[allow(clippy::too_many_arguments)]
fn run_dma_transfer(
    ctx: &mut SimContext<'_>,
    src_base: u64,
    dst_base: u64,
    src_inc: bool,
    dst_inc: bool,
    src_width: AccessWidth,
    dst_width: AccessWidth,
    count: usize,
    use_bulk_fast_path: bool,
) {
    if count == 0 {
        return;
    }
    if use_bulk_fast_path && src_inc && dst_inc && src_width == dst_width {
        let total_bytes = count.saturating_mul(src_width.byte_len());
        let mut buf = vec![0u8; total_bytes];
        if ctx.dma_read(src_base, &mut buf).is_ok() {
            let _ = ctx.dma_write(dst_base, &buf);
            return;
        }
    }
    let src_step = if src_inc {
        src_width.byte_len() as u64
    } else {
        0
    };
    let dst_step = if dst_inc {
        dst_width.byte_len() as u64
    } else {
        0
    };
    let mut src = src_base;
    let mut dst = dst_base;
    for _ in 0..count {
        let Ok(val) = ctx.dma_read_width(src, src_width) else {
            break;
        };
        if ctx.dma_write_width(dst, dst_width, val).is_err() {
            break;
        }
        src = src.wrapping_add(src_step);
        dst = dst.wrapping_add(dst_step);
    }
}

/// Single DMA v1 channel register state.
#[derive(Debug, Default, Clone, Copy)]
struct DmaChannel {
    ccr: u32,
    cndtr: u32,
    initial_cndtr: u32,
    cpar: u32,
    cmar: u32,
    cur_cpar: u32,
    cur_cmar: u32,
    waiting_drq: bool,
    circ_tc_wait_ack: bool,
    ht_event: Option<EventToken>,
    tc_event: Option<EventToken>,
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

    fn cancel_channel_events(&mut self, idx: usize, ctx: &mut SimContext<'_>) {
        if let Some(tok) = self.channels[idx].ht_event.take() {
            ctx.cancel_event(tok);
        }
        if let Some(tok) = self.channels[idx].tc_event.take() {
            ctx.cancel_event(tok);
        }
    }

    fn channel_irq_active(&self, idx: usize) -> bool {
        let ccr = self.channels[idx].ccr;
        let shift = idx * 4;
        let tc_active = (self.isr & (1u32 << (shift + 1))) != 0 && (ccr & (1 << 1)) != 0;
        let ht_active = (self.isr & (1u32 << (shift + 2))) != 0 && (ccr & (1 << 2)) != 0;
        let te_active = (self.isr & (1u32 << (shift + 3))) != 0 && (ccr & (1 << 3)) != 0;
        tc_active || ht_active || te_active
    }

    fn sync_channel_irq(&self, idx: usize, ctx: &mut SimContext<'_>) {
        if let Some(irq) = self.irqs[idx] {
            if self.channel_irq_active(idx) {
                ctx.raise_irq(irq);
            } else {
                ctx.lower_irq(irq);
            }
        }
    }

    fn execute_channel(&mut self, idx: usize, ctx: &mut SimContext<'_>) {
        let ch = self.channels[idx];
        let count = ch.cndtr as usize;
        if count == 0 {
            return;
        }
        self.cancel_channel_events(idx, ctx);
        let dir_m2p = (ch.ccr & (1 << 4)) != 0;
        let pinc = (ch.ccr & (1 << 6)) != 0;
        let minc = (ch.ccr & (1 << 7)) != 0;
        let pwidth = width_from_size_bits(ch.ccr >> 8);
        let mwidth = width_from_size_bits(ch.ccr >> 10);
        let m2m = (ch.ccr & (1 << 14)) != 0;

        let (src, dst, src_inc, dst_inc, src_w, dst_w) = if dir_m2p {
            (
                u64::from(ch.cmar),
                u64::from(ch.cpar),
                minc,
                pinc,
                mwidth,
                pwidth,
            )
        } else {
            (
                u64::from(ch.cpar),
                u64::from(ch.cmar),
                pinc,
                minc,
                pwidth,
                mwidth,
            )
        };
        run_dma_transfer(ctx, src, dst, src_inc, dst_inc, src_w, dst_w, count, m2m);

        let hclk = ctx.clock_hz(&self.clock_domain).max(1);
        let dur_ps = cycles_to_ps(count as u64, hclk).max(1);
        if (ch.ccr & (1 << 2)) != 0 {
            let tok = ctx.schedule_after((dur_ps / 2).max(1), TAG_CH_HT_BASE + idx as u32);
            self.channels[idx].ht_event = Some(tok);
        }
        let tok = ctx.schedule_after(dur_ps, TAG_CH_TC_BASE + idx as u32);
        self.channels[idx].tc_event = Some(tok);
    }

    fn service_peripheral_channel(&mut self, idx: usize, ctx: &mut SimContext<'_>) {
        loop {
            let ch = self.channels[idx];
            if (ch.ccr & 1) == 0 || ch.cndtr == 0 {
                self.channels[idx].waiting_drq = false;
                break;
            }
            let dir_m2p = (ch.ccr & (1 << 4)) != 0;
            let circ = (ch.ccr & (1 << 5)) != 0;
            let pinc = (ch.ccr & (1 << 6)) != 0;
            let minc = (ch.ccr & (1 << 7)) != 0;
            let pwidth = width_from_size_bits(ch.ccr >> 8);
            let mwidth = width_from_size_bits(ch.ccr >> 10);

            match ctx.dma_req_state(u64::from(ch.cur_cpar), dir_m2p) {
                DmaReqState::AlwaysReady => {
                    self.channels[idx].waiting_drq = false;
                    self.execute_channel(idx, ctx);
                    break;
                }
                DmaReqState::NotReady => {
                    self.channels[idx].waiting_drq = true;
                    break;
                }
                DmaReqState::Ready => {
                    self.channels[idx].waiting_drq = false;
                    let ok = if dir_m2p {
                        ctx.dma_read_width(u64::from(ch.cur_cmar), mwidth)
                            .and_then(|val| {
                                ctx.dma_write_width(u64::from(ch.cur_cpar), pwidth, val)
                            })
                            .is_ok()
                    } else {
                        ctx.dma_read_width(u64::from(ch.cur_cpar), pwidth)
                            .and_then(|val| {
                                ctx.dma_write_width(u64::from(ch.cur_cmar), mwidth, val)
                            })
                            .is_ok()
                    };
                    if !ok {
                        self.isr |= (1u32 << (idx * 4)) | (1u32 << (idx * 4 + 3)); // GIF + TEIF
                        self.channels[idx].ccr &= !1;
                        self.channels[idx].waiting_drq = false;
                        if (ch.ccr & (1 << 3)) != 0
                            && let Some(irq) = self.irqs[idx]
                        {
                            ctx.raise_irq(irq);
                        }
                        break;
                    }
                    if pinc {
                        self.channels[idx].cur_cpar = self.channels[idx]
                            .cur_cpar
                            .wrapping_add(pwidth.byte_len() as u32);
                    }
                    if minc {
                        self.channels[idx].cur_cmar = self.channels[idx]
                            .cur_cmar
                            .wrapping_add(mwidth.byte_len() as u32);
                    }
                    self.channels[idx].cndtr = self.channels[idx].cndtr.saturating_sub(1);
                    let remaining = self.channels[idx].cndtr;
                    let initial = self.channels[idx].initial_cndtr;
                    if initial >= 2 && remaining == initial / 2 {
                        self.isr |= (1u32 << (idx * 4)) | (1u32 << (idx * 4 + 2)); // GIF + HTIF
                        if (ch.ccr & (1 << 2)) != 0
                            && let Some(irq) = self.irqs[idx]
                        {
                            ctx.raise_irq(irq);
                        }
                    }
                    if remaining == 0 {
                        self.isr |= (1u32 << (idx * 4)) | (1u32 << (idx * 4 + 1)); // GIF + TCIF
                        if circ && initial > 0 {
                            self.channels[idx].cndtr = initial;
                            self.channels[idx].cur_cpar = self.channels[idx].cpar;
                            self.channels[idx].cur_cmar = self.channels[idx].cmar;
                            self.channels[idx].waiting_drq = true;
                        } else {
                            self.channels[idx].ccr &= !1;
                            self.channels[idx].waiting_drq = false;
                        }
                        if (ch.ccr & (1 << 1)) != 0
                            && let Some(irq) = self.irqs[idx]
                        {
                            ctx.raise_irq(irq);
                        }
                        break;
                    }
                }
            }
        }
    }

    fn start_channel(&mut self, idx: usize, ctx: &mut SimContext<'_>) {
        self.cancel_channel_events(idx, ctx);
        if self.channels[idx].cndtr == 0 && self.channels[idx].initial_cndtr > 0 {
            self.channels[idx].cndtr = self.channels[idx].initial_cndtr;
        }
        self.channels[idx].cur_cpar = self.channels[idx].cpar;
        self.channels[idx].cur_cmar = self.channels[idx].cmar;
        self.channels[idx].waiting_drq = false;
        self.channels[idx].circ_tc_wait_ack = false;
        if self.channels[idx].cndtr == 0 {
            return;
        }
        let m2m = (self.channels[idx].ccr & (1 << 14)) != 0;
        if m2m {
            self.execute_channel(idx, ctx);
        } else {
            self.service_peripheral_channel(idx, ctx);
        }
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
                // IFCR (W1C); CGIFx clears all 4 flags for channel x (RM0008 §13.4.2).
                let clr = merge_write(0, offset, width, value);
                self.isr &= !clr;
                for idx in 0..7 {
                    let gif_bit = 1u32 << (idx * 4);
                    let tcif_bit = 1u32 << (idx * 4 + 1);
                    if (clr & gif_bit) != 0 {
                        self.isr &= !(0xFu32 << (idx * 4));
                    } else if (self.isr & (0xEu32 << (idx * 4))) == 0 {
                        // Clear GIFx automatically once TCIFx/HTIFx/TEIFx are all cleared.
                        self.isr &= !gif_bit;
                    }
                    if self.channels[idx].circ_tc_wait_ack
                        && (clr & (tcif_bit | gif_bit)) != 0
                        && (self.channels[idx].ccr & 1) != 0
                        && (self.channels[idx].ccr & (1 << 5)) != 0
                        && self.channels[idx].initial_cndtr > 0
                    {
                        self.channels[idx].circ_tc_wait_ack = false;
                        self.execute_channel(idx, ctx);
                    }
                    // DMA channel IRQ line is level-sensitive: keep NVIC asserted iff an enabled
                    // flag remains set, and lower it once all enabled flags are cleared.
                    self.sync_channel_irq(idx, ctx);
                }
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
                        let now_en = (next & 1) != 0;
                        if !prev_en && now_en {
                            self.start_channel(idx, ctx);
                        } else if prev_en && !now_en {
                            self.cancel_channel_events(idx, ctx);
                            self.channels[idx].waiting_drq = false;
                            self.channels[idx].circ_tc_wait_ack = false;
                            self.sync_channel_irq(idx, ctx);
                        } else {
                            self.sync_channel_irq(idx, ctx);
                        }
                    }
                    0x04 => {
                        let v =
                            merge_write(self.channels[idx].cndtr, offset, width, value) & 0xFFFF;
                        self.channels[idx].cndtr = v;
                        self.channels[idx].initial_cndtr = v;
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
            self.channels[idx].ht_event = None;
            if (self.channels[idx].ccr & 1) == 0 {
                return;
            }
            self.isr |= (1u32 << (idx * 4)) | (1u32 << (idx * 4 + 2)); // GIF + HTIF
            if (self.channels[idx].ccr & (1 << 2)) != 0
                && let Some(irq) = self.irqs[idx]
            {
                ctx.raise_irq(irq);
            }
        } else if (TAG_CH_TC_BASE..TAG_CH_TC_BASE + 7).contains(&tag) {
            let idx = (tag - TAG_CH_TC_BASE) as usize;
            self.channels[idx].tc_event = None;
            let ccr = self.channels[idx].ccr;
            if (ccr & 1) == 0 {
                return;
            }
            let circ = (ccr & (1 << 5)) != 0;
            let tc_irq = (ccr & (1 << 1)) != 0;
            self.isr |= (1u32 << (idx * 4)) | (1u32 << (idx * 4 + 1)); // GIF + TCIF
            if circ && self.channels[idx].initial_cndtr > 0 {
                self.channels[idx].cndtr = self.channels[idx].initial_cndtr;
            } else {
                self.channels[idx].cndtr = 0;
                self.channels[idx].ccr &= !1;
                self.cancel_channel_events(idx, ctx);
            }
            if tc_irq && let Some(irq) = self.irqs[idx] {
                ctx.raise_irq(irq);
            }
            if circ && self.channels[idx].initial_cndtr > 0 && (self.channels[idx].ccr & 1) != 0 {
                if tc_irq {
                    // Defer next circular round until firmware clears TCIF/GIF via IFCR so HTIF
                    // from round N+1 cannot starve TCIF in F1/G4 HAL_DMA_IRQHandler's `else if`.
                    self.channels[idx].circ_tc_wait_ack = true;
                } else {
                    self.execute_channel(idx, ctx);
                }
            }
        }
    }

    fn handles_dma_notify(&self) -> bool {
        true
    }

    fn on_dma_notify(&mut self, periph_base: u64, periph_size: u64, ctx: &mut SimContext<'_>) {
        let periph_end = periph_base.saturating_add(periph_size);
        let mut candidates = Vec::new();
        for idx in 0..7 {
            let ch = self.channels[idx];
            if (ch.ccr & 1) != 0 && ch.waiting_drq && (ch.ccr & (1 << 14)) == 0 {
                let p_addr = u64::from(ch.cur_cpar);
                if p_addr >= periph_base && p_addr < periph_end {
                    let prio = (ch.ccr >> 12) & 0x3;
                    let dir_m2p = (ch.ccr & (1 << 4)) != 0;
                    candidates.push((prio, dir_m2p, idx));
                }
            }
        }
        // Service P2M (RX) before M2P (TX) to avoid overwriting latched full-duplex RX data
        // regardless of relative channel priority; within the same direction honor PL then index.
        candidates.sort_by_key(|&(prio, dir_m2p, idx)| (dir_m2p, std::cmp::Reverse(prio), idx));
        for (_, _, idx) in candidates {
            if (self.channels[idx].ccr & 1) != 0 && self.channels[idx].waiting_drq {
                self.service_peripheral_channel(idx, ctx);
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
    initial_ndtr: u32,
    par: u32,
    m0ar: u32,
    m1ar: u32,
    fcr: u32,
    cur_par: u32,
    cur_m0ar: u32,
    waiting_drq: bool,
    ht_event: Option<EventToken>,
    tc_event: Option<EventToken>,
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

    fn cancel_stream_events(&mut self, idx: usize, ctx: &mut SimContext<'_>) {
        if let Some(tok) = self.streams[idx].ht_event.take() {
            ctx.cancel_event(tok);
        }
        if let Some(tok) = self.streams[idx].tc_event.take() {
            ctx.cancel_event(tok);
        }
    }

    fn stream_irq_active(&self, stream: usize) -> bool {
        let cr = self.streams[stream].cr;
        let base_shift = match stream % 4 {
            0 => 0,
            1 => 6,
            2 => 16,
            _ => 22,
        };
        let isr = if stream < 4 { self.lisr } else { self.hisr };
        let ht_active = (isr & (1u32 << (base_shift + 4))) != 0 && (cr & (1 << 3)) != 0;
        let tc_active = (isr & (1u32 << (base_shift + 5))) != 0 && (cr & (1 << 4)) != 0;
        let te_active = (isr & (1u32 << (base_shift + 3))) != 0 && (cr & (1 << 2)) != 0;
        ht_active || tc_active || te_active
    }

    fn sync_stream_irq(&self, idx: usize, ctx: &mut SimContext<'_>) {
        if let Some(irq) = self.irqs[idx] {
            if self.stream_irq_active(idx) {
                ctx.raise_irq(irq);
            } else {
                ctx.lower_irq(irq);
            }
        }
    }

    fn execute_stream(&mut self, idx: usize, ctx: &mut SimContext<'_>) {
        let st = self.streams[idx];
        let count = st.ndtr as usize;
        if count == 0 {
            return;
        }
        self.cancel_stream_events(idx, ctx);
        let dir = (st.cr >> 6) & 0x3; // 0=P2M, 1=M2P, 2=M2M
        let pinc = (st.cr & (1 << 9)) != 0;
        let minc = (st.cr & (1 << 10)) != 0;
        let pwidth = width_from_size_bits(st.cr >> 11);
        let mwidth = width_from_size_bits(st.cr >> 13);

        let (src, dst, src_inc, dst_inc, src_w, dst_w, bulk_ok) = match dir {
            1 => (
                u64::from(st.m0ar),
                u64::from(st.par),
                minc,
                pinc,
                mwidth,
                pwidth,
                false,
            ),
            2 => (
                u64::from(st.par),
                u64::from(st.m0ar),
                pinc,
                minc,
                pwidth,
                mwidth,
                true,
            ),
            _ => (
                u64::from(st.par),
                u64::from(st.m0ar),
                pinc,
                minc,
                pwidth,
                mwidth,
                false,
            ),
        };
        run_dma_transfer(
            ctx, src, dst, src_inc, dst_inc, src_w, dst_w, count, bulk_ok,
        );

        let hclk = ctx.clock_hz(&self.clock_domain).max(1);
        let dur_ps = cycles_to_ps(count as u64, hclk).max(1);
        if (st.cr & (1 << 3)) != 0 {
            let tok = ctx.schedule_after((dur_ps / 2).max(1), TAG_CH_HT_BASE + idx as u32);
            self.streams[idx].ht_event = Some(tok);
        }
        let tok = ctx.schedule_after(dur_ps, TAG_CH_TC_BASE + idx as u32);
        self.streams[idx].tc_event = Some(tok);
    }

    fn service_peripheral_stream(&mut self, idx: usize, ctx: &mut SimContext<'_>) {
        loop {
            let st = self.streams[idx];
            if (st.cr & 1) == 0 || st.ndtr == 0 {
                self.streams[idx].waiting_drq = false;
                break;
            }
            let dir = (st.cr >> 6) & 0x3; // 0=P2M, 1=M2P, 2=M2M
            let dir_m2p = dir == 1;
            let circ = (st.cr & (1 << 8)) != 0;
            let pinc = (st.cr & (1 << 9)) != 0;
            let minc = (st.cr & (1 << 10)) != 0;
            let pwidth = width_from_size_bits(st.cr >> 11);
            let mwidth = width_from_size_bits(st.cr >> 13);

            match ctx.dma_req_state(u64::from(st.cur_par), dir_m2p) {
                DmaReqState::AlwaysReady => {
                    self.streams[idx].waiting_drq = false;
                    self.execute_stream(idx, ctx);
                    break;
                }
                DmaReqState::NotReady => {
                    self.streams[idx].waiting_drq = true;
                    break;
                }
                DmaReqState::Ready => {
                    self.streams[idx].waiting_drq = false;
                    let ok = if dir_m2p {
                        ctx.dma_read_width(u64::from(st.cur_m0ar), mwidth)
                            .and_then(|val| ctx.dma_write_width(u64::from(st.cur_par), pwidth, val))
                            .is_ok()
                    } else {
                        ctx.dma_read_width(u64::from(st.cur_par), pwidth)
                            .and_then(|val| {
                                ctx.dma_write_width(u64::from(st.cur_m0ar), mwidth, val)
                            })
                            .is_ok()
                    };
                    if !ok {
                        self.set_stream_flag(idx, 3); // TEIF
                        self.streams[idx].cr &= !1;
                        self.streams[idx].waiting_drq = false;
                        if (st.cr & (1 << 2)) != 0
                            && let Some(irq) = self.irqs[idx]
                        {
                            ctx.raise_irq(irq);
                        }
                        break;
                    }
                    if pinc {
                        self.streams[idx].cur_par = self.streams[idx]
                            .cur_par
                            .wrapping_add(pwidth.byte_len() as u32);
                    }
                    if minc {
                        self.streams[idx].cur_m0ar = self.streams[idx]
                            .cur_m0ar
                            .wrapping_add(mwidth.byte_len() as u32);
                    }
                    self.streams[idx].ndtr = self.streams[idx].ndtr.saturating_sub(1);
                    let remaining = self.streams[idx].ndtr;
                    let initial = self.streams[idx].initial_ndtr;
                    if initial >= 2 && remaining == initial / 2 {
                        self.set_stream_flag(idx, 4); // HTIF
                        if (st.cr & (1 << 3)) != 0
                            && let Some(irq) = self.irqs[idx]
                        {
                            ctx.raise_irq(irq);
                        }
                    }
                    if remaining == 0 {
                        self.set_stream_flag(idx, 5); // TCIF
                        if circ && initial > 0 {
                            self.streams[idx].ndtr = initial;
                            self.streams[idx].cur_par = self.streams[idx].par;
                            self.streams[idx].cur_m0ar = self.streams[idx].m0ar;
                            self.streams[idx].waiting_drq = true;
                        } else {
                            self.streams[idx].cr &= !1;
                            self.streams[idx].waiting_drq = false;
                        }
                        if (st.cr & (1 << 4)) != 0
                            && let Some(irq) = self.irqs[idx]
                        {
                            ctx.raise_irq(irq);
                        }
                        break;
                    }
                }
            }
        }
    }

    fn start_stream(&mut self, idx: usize, ctx: &mut SimContext<'_>) {
        self.cancel_stream_events(idx, ctx);
        // RM0090 §10.5.6: in normal mode NDTR stays 0 after completion and reloads from the
        // previously programmed value on stream re-enable (EN: 0 -> 1).
        if self.streams[idx].ndtr == 0 && self.streams[idx].initial_ndtr > 0 {
            self.streams[idx].ndtr = self.streams[idx].initial_ndtr;
        }
        self.streams[idx].cur_par = self.streams[idx].par;
        self.streams[idx].cur_m0ar = self.streams[idx].m0ar;
        self.streams[idx].waiting_drq = false;
        if self.streams[idx].ndtr == 0 {
            return;
        }
        let dir = (self.streams[idx].cr >> 6) & 0x3;
        if dir == 2 {
            self.execute_stream(idx, ctx);
        } else {
            self.service_peripheral_stream(idx, ctx);
        }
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
            0x08 => {
                self.lisr &= !merge_write(0, offset, width, value);
                for idx in 0..4 {
                    self.sync_stream_irq(idx, ctx);
                }
            }
            0x0C => {
                self.hisr &= !merge_write(0, offset, width, value);
                for idx in 4..8 {
                    self.sync_stream_irq(idx, ctx);
                }
            }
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
                        let now_en = (next & 1) != 0;
                        if !prev_en && now_en {
                            self.start_stream(idx, ctx);
                        } else if prev_en && !now_en {
                            self.cancel_stream_events(idx, ctx);
                            self.streams[idx].waiting_drq = false;
                            self.sync_stream_irq(idx, ctx);
                        } else {
                            self.sync_stream_irq(idx, ctx);
                        }
                    }
                    0x04 => {
                        let v = merge_write(self.streams[idx].ndtr, offset, width, value) & 0xFFFF;
                        self.streams[idx].ndtr = v;
                        self.streams[idx].initial_ndtr = v;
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
            self.streams[idx].ht_event = None;
            if (self.streams[idx].cr & 1) == 0 {
                return;
            }
            self.set_stream_flag(idx, 4); // HTIF
            if (self.streams[idx].cr & (1 << 3)) != 0
                && let Some(irq) = self.irqs[idx]
            {
                ctx.raise_irq(irq);
            }
        } else if (TAG_CH_TC_BASE..TAG_CH_TC_BASE + 8).contains(&tag) {
            let idx = (tag - TAG_CH_TC_BASE) as usize;
            self.streams[idx].tc_event = None;
            let cr = self.streams[idx].cr;
            if (cr & 1) == 0 {
                return;
            }
            let circ = (cr & (1 << 8)) != 0;
            self.set_stream_flag(idx, 5); // TCIF
            if circ && self.streams[idx].initial_ndtr > 0 {
                self.streams[idx].ndtr = self.streams[idx].initial_ndtr;
            } else {
                self.streams[idx].ndtr = 0;
                self.streams[idx].cr &= !1;
                self.cancel_stream_events(idx, ctx);
            }
            if (cr & (1 << 4)) != 0
                && let Some(irq) = self.irqs[idx]
            {
                ctx.raise_irq(irq);
            }
            if circ && self.streams[idx].initial_ndtr > 0 && (self.streams[idx].cr & 1) != 0 {
                self.execute_stream(idx, ctx);
            }
        }
    }

    fn handles_dma_notify(&self) -> bool {
        true
    }

    fn on_dma_notify(&mut self, periph_base: u64, periph_size: u64, ctx: &mut SimContext<'_>) {
        let periph_end = periph_base.saturating_add(periph_size);
        let mut candidates = Vec::new();
        for idx in 0..8 {
            let st = self.streams[idx];
            let dir = (st.cr >> 6) & 0x3;
            if (st.cr & 1) != 0 && st.waiting_drq && dir != 2 {
                let p_addr = u64::from(st.cur_par);
                if p_addr >= periph_base && p_addr < periph_end {
                    let prio = (st.cr >> 16) & 0x3;
                    let dir_m2p = dir == 1;
                    candidates.push((prio, dir_m2p, idx));
                }
            }
        }
        // Service P2M (RX) before M2P (TX) to avoid overwriting latched full-duplex RX data
        // regardless of relative stream priority; within the same direction honor PL then index.
        candidates.sort_by_key(|&(prio, dir_m2p, idx)| (dir_m2p, std::cmp::Reverse(prio), idx));
        for (_, _, idx) in candidates {
            if (self.streams[idx].cr & 1) != 0 && self.streams[idx].waiting_drq {
                self.service_peripheral_stream(idx, ctx);
            }
        }
    }

    fn reset(&mut self) {
        self.lisr = 0;
        self.hisr = 0;
        self.streams = [DmaStream::default(); 8];
    }
}
