//! STM32 USART v1 IP block (STM32F1/F2/F4).
//!
//! Reference: RM0008 Section 27.6, RM0090 Section 30.6.
//! Register map: `0x00` SR, `0x04` DR, `0x08` BRR, `0x0C` CR1, `0x10` CR2, `0x14` CR3, `0x18` GTPR.
//!
//! Timing model:
//! - Computes frame duration from `pclk` and `BRR` (10 bits per 8N1 frame).
//! - **Polling mode** (no TXEIE/TCIE enabled): uses lazy timestamp (`tx_done_ps`) — never schedules
//!   a global event per byte.
//! - **Interrupt mode**: schedules a completion event via `EventScheduler` to raise `irq`.

use rsemu_core::{
    AccessWidth, DmaReqState, EventToken, MmioPeripheral, SimContext, SimTimePs, UartDevice,
    cycles_to_ps,
};

use crate::{extract_read, merge_write};

const SR_RXNE: u32 = 1 << 5;
const SR_TC: u32 = 1 << 6;
const SR_TXE: u32 = 1 << 7;
const CR1_RE: u32 = 1 << 2;
const CR1_RXNEIE: u32 = 1 << 5;
const CR1_TCIE: u32 = 1 << 6;
const CR1_TXEIE: u32 = 1 << 7;
const CR1_UE: u32 = 1 << 13;
const CR3_DMAR: u32 = 1 << 6;
const CR3_DMAT: u32 = 1 << 7;

const TAG_TX_DONE: u32 = 1;
const TAG_RX_READY: u32 = 2;

/// STM32 USART v1 peripheral.
pub struct Stm32UsartV1 {
    name: String,
    clock_domain: String,
    irq: Option<u32>,
    device: Option<Box<dyn UartDevice>>,
    brr: u32,
    cr1: u32,
    cr2: u32,
    cr3: u32,
    gtpr: u32,
    last_rx: Option<u8>,
    tx_done_ps: SimTimePs,
    tx_event: Option<EventToken>,
    rx_ready_after_ps: SimTimePs,
    rx_event: Option<EventToken>,
    tx_busy: bool,
    tc_latched: bool,
    txe_latched: bool,
}

impl Stm32UsartV1 {
    /// Creates a new USART v1 peripheral instance.
    pub fn new(
        name: impl Into<String>,
        clock_domain: impl Into<String>,
        irq: Option<u32>,
        device: Option<Box<dyn UartDevice>>,
    ) -> Self {
        Self {
            name: name.into(),
            clock_domain: clock_domain.into(),
            irq,
            device,
            brr: 0,
            cr1: 0,
            cr2: 0,
            cr3: 0,
            gtpr: 0,
            last_rx: None,
            tx_done_ps: 0,
            tx_event: None,
            rx_ready_after_ps: 0,
            rx_event: None,
            tx_busy: false,
            tc_latched: true,
            txe_latched: true,
        }
    }

    fn frame_time_ps(&self, ctx: &SimContext<'_>) -> SimTimePs {
        let pclk = ctx.clock_hz(&self.clock_domain).max(1);
        let div = u64::from((self.brr & 0xFFFF).max(1));
        let baud = (pclk / div).max(1);
        cycles_to_ps(10, baud).max(1)
    }

    fn rx_gate_open(&self, ctx: &SimContext<'_>) -> bool {
        self.brr == 0
            || (self.cr1 & (CR1_UE | CR1_RE)) != (CR1_UE | CR1_RE)
            || ctx.now_ps() >= self.rx_ready_after_ps
    }

    fn schedule_rx_ready_if_needed(&mut self, ctx: &mut SimContext<'_>) {
        if ((self.cr3 & CR3_DMAR) != 0 || (self.cr1 & CR1_RXNEIE) != 0)
            && !self.rx_gate_open(ctx)
            && self.rx_event.is_none()
        {
            let delay = self.rx_ready_after_ps.saturating_sub(ctx.now_ps()).max(1);
            self.rx_event = Some(ctx.schedule_after(delay, TAG_RX_READY));
        }
    }

    fn status_word(&mut self, ctx: &SimContext<'_>) -> u32 {
        if self.tx_busy && ctx.now_ps() >= self.tx_done_ps {
            self.tx_busy = false;
            self.txe_latched = true;
            self.tc_latched = true;
        }
        let mut sr = 0u32;
        if self.txe_latched {
            sr |= SR_TXE;
        }
        if self.tc_latched {
            sr |= SR_TC;
        }
        if self.last_rx.is_none()
            && self.rx_gate_open(ctx)
            && let Some(dev) = self.device.as_mut()
        {
            // Peek lazily: pull next RX byte only when none buffered yet and first frame elapsed.
            self.last_rx = dev.poll_rx();
        }
        if self.rx_gate_open(ctx) && self.last_rx.is_some() {
            sr |= SR_RXNE;
        }
        sr
    }

    fn tx_irq_enabled(&self) -> bool {
        (self.cr1 & (CR1_TXEIE | CR1_TCIE)) != 0
    }

    fn tx_async_enabled(&self) -> bool {
        self.tx_irq_enabled() || (self.cr3 & CR3_DMAT) != 0
    }
}

impl MmioPeripheral for Stm32UsartV1 {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = match reg {
            0x00 => self.status_word(ctx),
            0x04 => {
                if !self.rx_gate_open(ctx) {
                    0
                } else {
                    let b = self
                        .last_rx
                        .take()
                        .or_else(|| self.device.as_mut().and_then(|d| d.poll_rx()))
                        .unwrap_or(0);
                    u32::from(b)
                }
            }
            0x08 => self.brr,
            0x0C => self.cr1,
            0x10 => self.cr2,
            0x14 => self.cr3,
            0x18 => self.gtpr,
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        match reg {
            0x00 => {
                let w = merge_write(0xFFFF_FFFF, offset, width, value);
                if (w & SR_TC) == 0 {
                    self.tc_latched = false;
                }
            }
            0x04 => {
                let byte = (value & 0xFF) as u8;
                if let Some(dev) = self.device.as_mut() {
                    dev.on_tx(byte);
                }
                let frame_ps = self.frame_time_ps(ctx);
                let start = ctx.now_ps().max(self.tx_done_ps);
                self.tx_done_ps = start.saturating_add(frame_ps);
                self.tx_busy = true;
                self.txe_latched = false;
                self.tc_latched = false;
                if self.tx_async_enabled() {
                    if let Some(tok) = self.tx_event.take() {
                        ctx.cancel_event(tok);
                    }
                    let delay = self.tx_done_ps.saturating_sub(ctx.now_ps()).max(1);
                    self.tx_event = Some(ctx.schedule_after(delay, TAG_TX_DONE));
                }
            }
            0x08 => {
                let prev_brr = self.brr;
                self.brr = merge_write(self.brr, offset, width, value) & 0xFFFF;
                if prev_brr == 0
                    && self.brr > 0
                    && (self.cr1 & (CR1_UE | CR1_RE)) == (CR1_UE | CR1_RE)
                {
                    self.rx_ready_after_ps = ctx.now_ps().saturating_add(self.frame_time_ps(ctx));
                    if let Some(tok) = self.rx_event.take() {
                        ctx.cancel_event(tok);
                    }
                    self.schedule_rx_ready_if_needed(ctx);
                }
            }
            0x0C => {
                let prev_rx_on = (self.cr1 & (CR1_UE | CR1_RE)) == (CR1_UE | CR1_RE);
                self.cr1 = merge_write(self.cr1, offset, width, value);
                let now_rx_on = (self.cr1 & (CR1_UE | CR1_RE)) == (CR1_UE | CR1_RE);
                if !prev_rx_on && now_rx_on && self.brr > 0 {
                    // Model one 8N1 frame time after enabling RX so immediate __HAL_UART_CLEAR_OREFLAG
                    // reads during HAL_UART_Receive_DMA do not consume pre-buffered bytes.
                    self.rx_ready_after_ps = ctx.now_ps().saturating_add(self.frame_time_ps(ctx));
                    if let Some(tok) = self.rx_event.take() {
                        ctx.cancel_event(tok);
                    }
                }
                let _ = self.status_word(ctx);
                if self.tx_busy && self.tx_irq_enabled() && self.tx_event.is_none() {
                    let delay = self.tx_done_ps.saturating_sub(ctx.now_ps()).max(1);
                    self.tx_event = Some(ctx.schedule_after(delay, TAG_TX_DONE));
                }
                self.schedule_rx_ready_if_needed(ctx);
                if (self.cr1 & CR1_RXNEIE) != 0
                    && self.last_rx.is_some()
                    && let Some(irq) = self.irq
                {
                    ctx.raise_irq(irq);
                }
                if (((self.cr1 & CR1_TXEIE) != 0 && self.txe_latched)
                    || ((self.cr1 & CR1_TCIE) != 0 && self.tc_latched))
                    && let Some(irq) = self.irq
                {
                    ctx.raise_irq(irq);
                }
            }
            0x10 => self.cr2 = merge_write(self.cr2, offset, width, value),
            0x14 => {
                self.cr3 = merge_write(self.cr3, offset, width, value);
                let sr = self.status_word(ctx);
                if self.tx_busy && (self.cr3 & CR3_DMAT) != 0 && self.tx_event.is_none() {
                    let delay = self.tx_done_ps.saturating_sub(ctx.now_ps()).max(1);
                    self.tx_event = Some(ctx.schedule_after(delay, TAG_TX_DONE));
                }
                if ((self.cr3 & CR3_DMAT) != 0 && (sr & SR_TXE) != 0)
                    || ((self.cr3 & CR3_DMAR) != 0 && (sr & SR_RXNE) != 0)
                {
                    ctx.notify_dma_req();
                }
                self.schedule_rx_ready_if_needed(ctx);
            }
            0x18 => self.gtpr = merge_write(self.gtpr, offset, width, value),
            _ => {}
        }
    }

    fn on_event(&mut self, tag: u32, ctx: &mut SimContext<'_>) {
        if tag == TAG_RX_READY {
            self.rx_event = None;
            if self.last_rx.is_none()
                && self.rx_gate_open(ctx)
                && let Some(dev) = self.device.as_mut()
            {
                self.last_rx = dev.poll_rx();
            }
            if self.last_rx.is_some() {
                if (self.cr1 & CR1_RXNEIE) != 0
                    && let Some(irq) = self.irq
                {
                    ctx.raise_irq(irq);
                }
                if (self.cr3 & CR3_DMAR) != 0 {
                    ctx.notify_dma_req();
                }
            }
            return;
        }
        if tag == TAG_TX_DONE {
            self.tx_event = None;
            self.tx_busy = false;
            self.txe_latched = true;
            self.tc_latched = true;
            if self.tx_irq_enabled()
                && let Some(irq) = self.irq
            {
                ctx.raise_irq(irq);
            }
            if (self.cr3 & CR3_DMAT) != 0 {
                ctx.notify_dma_req();
            }
        }
    }

    fn poll_external(&mut self, ctx: &mut SimContext<'_>) {
        let want_rx = (self.cr1 & CR1_RXNEIE) != 0 || (self.cr3 & CR3_DMAR) != 0;
        if !want_rx || self.last_rx.is_some() || !self.rx_gate_open(ctx) {
            return;
        }
        if let Some(dev) = self.device.as_mut()
            && let Some(b) = dev.poll_rx()
        {
            self.last_rx = Some(b);
            if (self.cr1 & CR1_RXNEIE) != 0
                && let Some(irq) = self.irq
            {
                ctx.raise_irq(irq);
            }
            if (self.cr3 & CR3_DMAR) != 0 {
                ctx.notify_dma_req();
            }
        }
    }

    fn dma_req_state(
        &mut self,
        offset: u64,
        is_write: bool,
        ctx: &mut SimContext<'_>,
    ) -> DmaReqState {
        if (offset & !3) != 0x04 {
            return DmaReqState::AlwaysReady;
        }
        let sr = self.status_word(ctx);
        let ready = if is_write {
            (self.cr3 & CR3_DMAT) != 0 && (sr & SR_TXE) != 0
        } else {
            (self.cr3 & CR3_DMAR) != 0 && (sr & SR_RXNE) != 0
        };
        if ready {
            DmaReqState::Ready
        } else {
            DmaReqState::NotReady
        }
    }

    fn reset(&mut self) {
        self.brr = 0;
        self.cr1 = 0;
        self.cr2 = 0;
        self.cr3 = 0;
        self.gtpr = 0;
        self.last_rx = None;
        self.tx_done_ps = 0;
        self.tx_event = None;
        self.rx_ready_after_ps = 0;
        self.rx_event = None;
        self.tx_busy = false;
        self.tc_latched = true;
        self.txe_latched = true;
        if let Some(dev) = self.device.as_mut() {
            dev.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use rsemu_core::{ClockTree, EventScheduler, InterruptController, PeriphId};

    use crate::{ArmNvicController, ArmNvicState, NvicMmio};

    use super::*;

    #[test]
    fn late_tcie_enable_after_dma_tx_schedules_tc_irq() {
        let state = ArmNvicState::shared(0x410F_C241);
        let mut intc = ArmNvicController::new(state.clone());
        let mut nvic = NvicMmio::new(state);
        let mut usart = Stm32UsartV1::new("USART1", "pclk2", Some(37), None);
        let mut clocks = ClockTree::new();
        clocks.set_hz("pclk2", 16_000_000);
        let mut sched = EventScheduler::new();
        let mut stop = false;

        {
            let mut ctx = SimContext::new(
                0,
                &mut clocks,
                &mut sched,
                &mut intc,
                PeriphId(0),
                &mut stop,
                None,
            );
            nvic.write(0x04, AccessWidth::Word, 1 << (37 - 32), &mut ctx); // enable IRQ 37
            usart.write(0x08, AccessWidth::Word, 16_000_000 / 115_200, &mut ctx);
            // DMA writes DR while TCIE=0: no event scheduled yet.
            usart.write(0x04, AccessWidth::Byte, b'X' as u32, &mut ctx);
        }
        assert!(sched.next_fire_time().is_none());

        // Firmware enables CR1.TCIE before tx_done_ps.
        {
            let mut ctx = SimContext::new(
                1000,
                &mut clocks,
                &mut sched,
                &mut intc,
                PeriphId(0),
                &mut stop,
                None,
            );
            usart.write(0x0C, AccessWidth::Word, CR1_TCIE, &mut ctx);
        }
        let fire_at = sched
            .next_fire_time()
            .expect("expected TAG_TX_DONE to be scheduled when TCIE enabled mid-TX");
        let ev = sched.pop_due(fire_at).unwrap();
        {
            let mut ctx = SimContext::new(
                ev.fire_at_ps,
                &mut clocks,
                &mut sched,
                &mut intc,
                PeriphId(0),
                &mut stop,
                None,
            );
            usart.on_event(ev.tag, &mut ctx);
            assert_ne!(usart.read(0x00, AccessWidth::Word, &mut ctx) & SR_TC, 0);
        }
        assert_eq!(intc.next_pending().map(|p| p.number), Some(37 + 16));
    }
}
