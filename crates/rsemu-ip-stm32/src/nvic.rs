//! ARM Cortex-M System Control Space: NVIC, SysTick, and SCB.
//!
//! Reference: ARMv7-M Architecture Reference Manual (DDI0403E) Section B3.2–B3.4.
//!
//! Views (shared through `Arc<Mutex<ArmNvicState>>`):
//! - `SysTickMmio` at `0xE000_E010` (size `0x10`): CSR, RVR, CVR, CALIB — 1:1 true frequency
//!   driven by `VirtualClock` + `EventScheduler` (zero artificial reload divider).
//! - `NvicMmio` at `0xE000_E100` (size `0xC00`): ISER0..7, ICER0..7, ISPR0..7, ICPR0..7,
//!   IABR0..7, IPR0..59 (up to 240 external interrupts).
//! - `ScbMmio` at `0xE000_ED00` (size `0x100`): CPUID, ICSR (PendSV / SysTick pending),
//!   VTOR, AIRCR, SCR, CCR, SHPR1..3, CPACR, DEMCR.
//! - `FpuMmio` at `0xE000_EF30` (size `0x20`): FPCCR, FPCAR, FPDSCR, MVFR0..2.

use std::sync::{Arc, Mutex};

use rsemu_core::{
    AccessWidth, EventToken, InterruptController, MmioPeripheral, PendingException, SimContext,
    SimTimePs, cycles_to_ps, ps_to_cycles,
};

use crate::{extract_read, merge_write};

const MAX_IRQS: usize = 240;
const IRQ_WORDS: usize = MAX_IRQS / 32 + 1; // 8 words (covers 256 bits)
const EXC_PENDSV: u32 = 14;
const EXC_SYSTICK: u32 = 15;
const EXC_EXTERNAL_BASE: u32 = 16;

const SYSTICK_TAG_TICK: u32 = 1;

/// Shared inner state backing NVIC, SysTick, and SCB views.
#[derive(Debug)]
pub struct ArmNvicState {
    // NVIC
    iser: [u32; IRQ_WORDS],
    ispr: [u32; IRQ_WORDS],
    iabr: [u32; IRQ_WORDS],
    ipr: [u8; MAX_IRQS],
    // SCB
    cpuid: u32,
    vtor: u32,
    aircr: u32,
    scr: u32,
    ccr: u32,
    cpacr: u32,
    demcr: u32,
    shpr: [u8; 12],
    // FPU
    fpccr: u32,
    fpcar: u32,
    fpdscr: u32,
    pendsv_pending: bool,
    systick_pending: bool,
    pendsv_active: bool,
    systick_active: bool,
    // SysTick (1:1 virtual clock)
    stk_ctrl: u32,
    stk_load: u32,
    stk_countflag: bool,
    stk_anchor_ps: SimTimePs,
    stk_anchor_val: u32,
    stk_event: Option<EventToken>,
    stk_reload_pending: bool,
    stk_calib: u32,
}

impl Default for ArmNvicState {
    fn default() -> Self {
        Self::new(0x410F_C241) // Cortex-M4 r0p1 default
    }
}

impl ArmNvicState {
    /// Creates a new shared NVIC/SysTick/SCB state block with the given `CPUID`.
    pub fn new(cpuid: u32) -> Self {
        Self {
            iser: [0; IRQ_WORDS],
            ispr: [0; IRQ_WORDS],
            iabr: [0; IRQ_WORDS],
            ipr: [0; MAX_IRQS],
            cpuid,
            vtor: 0,
            aircr: 0xFA05_0000,
            scr: 0,
            ccr: 0x200,
            cpacr: 0,
            demcr: 0,
            shpr: [0; 12],
            fpccr: 0xC000_0000,
            fpcar: 0,
            fpdscr: 0,
            pendsv_pending: false,
            systick_pending: false,
            pendsv_active: false,
            systick_active: false,
            stk_ctrl: 0,
            stk_load: 0,
            stk_countflag: false,
            stk_anchor_ps: 0,
            stk_anchor_val: 0,
            stk_event: None,
            stk_reload_pending: false,
            stk_calib: 0,
        }
    }

    /// Wraps this state in an `Arc<Mutex<_>>` for sharing between INTC and MMIO views.
    pub fn shared(cpuid: u32) -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self::new(cpuid)))
    }

    /// Computes the current SysTick down-counter value lazily from `now_ps` and clock rate.
    ///
    /// Clamps at `0` once `elapsed_ticks >= cur` so software polling `(g_ticks, SYST_CVR)`
    /// cannot observe a pre-wrapped reload value before `on_event()` fires Exception 15.
    fn current_systick_val(&self, now_ps: SimTimePs, clk_hz: u64) -> u32 {
        if (self.stk_ctrl & 1) == 0 || clk_hz == 0 {
            return self.stk_anchor_val;
        }
        let elapsed_ps = now_ps.saturating_sub(self.stk_anchor_ps);
        let elapsed_ticks = ps_to_cycles(elapsed_ps, clk_hz);
        if elapsed_ticks == 0 {
            return self.stk_anchor_val;
        }
        let cur = u64::from(self.stk_anchor_val);
        cur.saturating_sub(elapsed_ticks) as u32
    }

    fn systick_clock_hz(&self, ctx: &SimContext<'_>) -> u64 {
        let base = ctx.clock_hz("hclk").max(ctx.clock_hz("cpu"));
        if (self.stk_ctrl & (1 << 2)) != 0 {
            base
        } else {
            // CLKSOURCE=0 uses external reference clock (typically HCLK / 8 on STM32).
            (base / 8).max(1)
        }
    }

    fn reschedule_systick(&mut self, ctx: &mut SimContext<'_>, periph_id: rsemu_core::PeriphId) {
        if let Some(tok) = self.stk_event.take() {
            ctx.cancel_event(tok);
        }
        if (self.stk_ctrl & 1) == 0 {
            return;
        }
        let clk_hz = self.systick_clock_hz(ctx);
        if clk_hz == 0 {
            return;
        }
        let period = u64::from((self.stk_load & 0x00FF_FFFF).saturating_add(1)).max(1);
        let ticks_to_fire = if self.stk_reload_pending || self.stk_anchor_val == 0 {
            period
        } else {
            u64::from(self.stk_anchor_val).saturating_add(1)
        };
        let delay_ps = cycles_to_ps(ticks_to_fire, clk_hz).max(1);
        let tok = ctx.schedule_for_after(periph_id, delay_ps, SYSTICK_TAG_TICK);
        self.stk_event = Some(tok);
    }

    fn reset_all(&mut self) {
        let cpuid = self.cpuid;
        *self = Self::new(cpuid);
    }
}

/// `InterruptController` view over `ArmNvicState`.
#[derive(Debug, Clone)]
pub struct ArmNvicController {
    state: Arc<Mutex<ArmNvicState>>,
}

impl ArmNvicController {
    /// Creates an interrupt controller backed by `state`.
    pub fn new(state: Arc<Mutex<ArmNvicState>>) -> Self {
        Self { state }
    }
}

impl InterruptController for ArmNvicController {
    fn raise_irq(&mut self, irq: u32) {
        let idx = irq as usize;
        if idx >= MAX_IRQS {
            return;
        }
        if let Ok(mut s) = self.state.lock() {
            s.ispr[idx / 32] |= 1u32 << (idx % 32);
        }
    }

    fn lower_irq(&mut self, irq: u32) {
        let idx = irq as usize;
        if idx >= MAX_IRQS {
            return;
        }
        if let Ok(mut s) = self.state.lock() {
            s.ispr[idx / 32] &= !(1u32 << (idx % 32));
        }
    }

    fn next_pending(&self) -> Option<PendingException> {
        let s = self.state.lock().ok()?;
        let mut best: Option<PendingException> = None;

        // Consider external IRQs.
        for word_idx in 0..IRQ_WORDS {
            let mut ready = s.iser[word_idx] & s.ispr[word_idx] & !s.iabr[word_idx];
            while ready != 0 {
                let bit = ready.trailing_zeros() as usize;
                ready &= ready - 1;
                let irq = word_idx * 32 + bit;
                if irq >= MAX_IRQS {
                    continue;
                }
                let prio = s.ipr[irq];
                let candidate = PendingException {
                    number: EXC_EXTERNAL_BASE + irq as u32,
                    priority: prio,
                };
                if best.is_none_or(|b| {
                    candidate.priority < b.priority
                        || (candidate.priority == b.priority && candidate.number < b.number)
                }) {
                    best = Some(candidate);
                }
            }
        }

        // Consider SysTick (exception 15, SHPR3[31:24] -> shpr[11]).
        if s.systick_pending && !s.systick_active {
            let candidate = PendingException {
                number: EXC_SYSTICK,
                priority: s.shpr[11],
            };
            if best.is_none_or(|b| {
                candidate.priority < b.priority
                    || (candidate.priority == b.priority && candidate.number < b.number)
            }) {
                best = Some(candidate);
            }
        }

        // Consider PendSV (exception 14, SHPR3[23:16] -> shpr[10]).
        if s.pendsv_pending && !s.pendsv_active {
            let candidate = PendingException {
                number: EXC_PENDSV,
                priority: s.shpr[10],
            };
            if best.is_none_or(|b| {
                candidate.priority < b.priority
                    || (candidate.priority == b.priority && candidate.number < b.number)
            }) {
                best = Some(candidate);
            }
        }

        best
    }

    fn acknowledge(&mut self, exc_num: u32) {
        if let Ok(mut s) = self.state.lock() {
            match exc_num {
                EXC_PENDSV => {
                    s.pendsv_pending = false;
                    s.pendsv_active = true;
                }
                EXC_SYSTICK => {
                    s.systick_pending = false;
                    s.systick_active = true;
                }
                n if n >= EXC_EXTERNAL_BASE => {
                    let irq = (n - EXC_EXTERNAL_BASE) as usize;
                    if irq < MAX_IRQS {
                        s.ispr[irq / 32] &= !(1u32 << (irq % 32));
                        s.iabr[irq / 32] |= 1u32 << (irq % 32);
                    }
                }
                _ => {}
            }
        }
    }

    fn complete(&mut self, exc_num: u32) {
        if let Ok(mut s) = self.state.lock() {
            match exc_num {
                EXC_PENDSV => s.pendsv_active = false,
                EXC_SYSTICK => s.systick_active = false,
                n if n >= EXC_EXTERNAL_BASE => {
                    let irq = (n - EXC_EXTERNAL_BASE) as usize;
                    if irq < MAX_IRQS {
                        s.iabr[irq / 32] &= !(1u32 << (irq % 32));
                    }
                }
                _ => {}
            }
        }
    }

    fn has_wake_event(&self) -> bool {
        self.next_pending().is_some()
    }

    fn reset(&mut self) {
        if let Ok(mut s) = self.state.lock() {
            s.reset_all();
        }
    }
}

/// SysTick MMIO view (`0xE000_E010`, size `0x10`).
pub struct SysTickMmio {
    state: Arc<Mutex<ArmNvicState>>,
}

impl SysTickMmio {
    /// Creates a SysTick MMIO view backed by `state`.
    pub fn new(state: Arc<Mutex<ArmNvicState>>) -> Self {
        Self { state }
    }
}

impl MmioPeripheral for SysTickMmio {
    fn name(&self) -> &str {
        "SYSTICK"
    }

    fn read(&mut self, offset: u64, width: AccessWidth, ctx: &mut SimContext<'_>) -> u32 {
        let Ok(mut s) = self.state.lock() else {
            return 0;
        };
        let reg = offset & !3;
        let word = match reg {
            0x00 => {
                let val = (s.stk_ctrl & 0x7) | if s.stk_countflag { 1 << 16 } else { 0 };
                s.stk_countflag = false;
                val
            }
            0x04 => s.stk_load & 0x00FF_FFFF,
            0x08 => {
                let clk_hz = s.systick_clock_hz(ctx);
                s.current_systick_val(ctx.now_ps(), clk_hz)
            }
            0x0C => s.stk_calib,
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let periph_id = ctx.current_periph();
        let Ok(mut s) = self.state.lock() else {
            return;
        };
        let reg = offset & !3;
        match reg {
            0x00 => {
                let clk_hz = s.systick_clock_hz(ctx);
                let was_enabled = (s.stk_ctrl & 1) != 0;
                if was_enabled {
                    s.stk_anchor_val = s.current_systick_val(ctx.now_ps(), clk_hz);
                }
                s.stk_anchor_ps = ctx.now_ps();
                let next = merge_write(s.stk_ctrl, offset, width, value);
                s.stk_ctrl = next & 0x7;
                let now_enabled = (s.stk_ctrl & 1) != 0;
                if !was_enabled && now_enabled && (s.stk_reload_pending || s.stk_anchor_val == 0) {
                    // ARMv7-M B3.3.1: enabling after CVR clear loads RVR on the first tick.
                    s.stk_anchor_val = s.stk_load & 0x00FF_FFFF;
                    s.stk_reload_pending = false;
                }
                s.reschedule_systick(ctx, periph_id);
            }
            0x04 => {
                let next = merge_write(s.stk_load, offset, width, value);
                s.stk_load = next & 0x00FF_FFFF;
                s.reschedule_systick(ctx, periph_id);
            }
            0x08 => {
                // Any write to CVR clears current value, COUNTFLAG, and schedules a clean reload.
                s.stk_anchor_val = 0;
                s.stk_anchor_ps = ctx.now_ps();
                s.stk_countflag = false;
                s.systick_pending = false;
                s.stk_reload_pending = true;
                s.reschedule_systick(ctx, periph_id);
            }
            _ => {}
        }
    }

    fn on_event(&mut self, tag: u32, ctx: &mut SimContext<'_>) {
        if tag != SYSTICK_TAG_TICK {
            return;
        }
        let periph_id = ctx.current_periph();
        let Ok(mut s) = self.state.lock() else {
            return;
        };
        if (s.stk_ctrl & 1) == 0 {
            return;
        }
        let period = (s.stk_load & 0x00FF_FFFF).saturating_add(1).max(1);
        s.stk_anchor_ps = ctx.now_ps();
        s.stk_anchor_val = period.saturating_sub(1);
        s.stk_reload_pending = false;
        s.stk_countflag = true;
        if (s.stk_ctrl & (1 << 1)) != 0 {
            s.systick_pending = true;
            ctx.request_cpu_stop();
        }
        s.reschedule_systick(ctx, periph_id);
    }
}

/// NVIC MMIO view (`0xE000_E100`, size `0xC00`).
pub struct NvicMmio {
    state: Arc<Mutex<ArmNvicState>>,
}

impl NvicMmio {
    /// Creates an NVIC MMIO view backed by `state`.
    pub fn new(state: Arc<Mutex<ArmNvicState>>) -> Self {
        Self { state }
    }
}

impl MmioPeripheral for NvicMmio {
    fn name(&self) -> &str {
        "NVIC"
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let Ok(s) = self.state.lock() else {
            return 0;
        };
        let reg = offset & !3;
        let word = match reg {
            0x000..=0x01C => s.iser[(reg / 4) as usize],
            0x080..=0x09C => s.iser[((reg - 0x080) / 4) as usize],
            0x100..=0x11C => s.ispr[((reg - 0x100) / 4) as usize],
            0x180..=0x19C => s.ispr[((reg - 0x180) / 4) as usize],
            0x200..=0x21C => s.iabr[((reg - 0x200) / 4) as usize],
            0x300..=0x3EC => {
                let base = (reg - 0x300) as usize;
                let mut w = 0u32;
                for i in 0..4 {
                    if let Some(&b) = s.ipr.get(base + i) {
                        w |= u32::from(b) << (i * 8);
                    }
                }
                w
            }
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let Ok(mut s) = self.state.lock() else {
            return;
        };
        let reg = offset & !3;
        let word_val = merge_write(0, offset, width, value);
        match reg {
            0x000..=0x01C => {
                let idx = (reg / 4) as usize;
                s.iser[idx] |= word_val;
                if (s.iser[idx] & s.ispr[idx]) != 0 {
                    ctx.request_cpu_stop();
                }
            }
            0x080..=0x09C => {
                s.iser[((reg - 0x080) / 4) as usize] &= !word_val;
            }
            0x100..=0x11C => {
                let idx = ((reg - 0x100) / 4) as usize;
                s.ispr[idx] |= word_val;
                if (s.iser[idx] & s.ispr[idx]) != 0 {
                    ctx.request_cpu_stop();
                }
            }
            0x180..=0x19C => {
                s.ispr[((reg - 0x180) / 4) as usize] &= !word_val;
            }
            0x300..=0x3EC => {
                let base = (reg - 0x300) as usize;
                let shift = ((offset & 3) * 8) as usize;
                for i in 0..width.byte_len() {
                    if let Some(slot) = s.ipr.get_mut(base + shift / 8 + i) {
                        *slot = ((value >> (i * 8)) & 0xFF) as u8;
                    }
                }
            }
            _ => {}
        }
    }
}

/// `DWT` (Data Watchpoint and Trace) MMIO view (`0xE000_1000`, size `0x1000`).
///
/// Reference: ARMv7-M DDI0403E Section C1.8 and CoreSight lock registers (`LAR`/`LSR`).
/// Returns exact CPU cycle count at `CYCCNT` (`0x04`).
pub struct DwtMmio {
    ctrl: u32,
    cyccnt_offset: u32,
    anchor_ps: SimTimePs,
    locked: bool,
}

impl Default for DwtMmio {
    fn default() -> Self {
        Self::new()
    }
}

impl DwtMmio {
    /// Creates a new DWT peripheral view.
    pub fn new() -> Self {
        Self {
            ctrl: 0,
            cyccnt_offset: 0,
            anchor_ps: 0,
            locked: false,
        }
    }

    fn current_cyccnt(&self, ctx: &SimContext<'_>) -> u32 {
        if (self.ctrl & 1) == 0 {
            return self.cyccnt_offset;
        }
        let cpu_hz = ctx.clock_hz("cpu").max(1);
        let elapsed_ps = ctx.now_ps().saturating_sub(self.anchor_ps);
        self.cyccnt_offset
            .wrapping_add(ps_to_cycles(elapsed_ps, cpu_hz) as u32)
    }
}

impl MmioPeripheral for DwtMmio {
    fn name(&self) -> &str {
        "DWT"
    }

    fn read(&mut self, offset: u64, width: AccessWidth, ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = match reg {
            0x00 => self.ctrl,
            0x04 => self.current_cyccnt(ctx),
            // CoreSight Lock Status Register (LSR): bit 0 = lock present, bit 1 = locked.
            0xFB4 => 0x1 | (u32::from(self.locked) << 1),
            // CoreSight CIDR0..3 default identifiers for DWT.
            0xFF0 => 0x0D,
            0xFF4 => 0xE0,
            0xFF8 => 0x05,
            0xFFC => 0xB1,
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        match reg {
            0x00 => {
                let cur = self.current_cyccnt(ctx);
                self.cyccnt_offset = cur;
                self.anchor_ps = ctx.now_ps();
                self.ctrl = merge_write(self.ctrl, offset, width, value);
            }
            0x04 => {
                self.cyccnt_offset = merge_write(self.cyccnt_offset, offset, width, value);
                self.anchor_ps = ctx.now_ps();
            }
            // CoreSight Lock Access Register (LAR): writing 0xC5AC_CE55 unlocks DWT.
            0xFB0 => {
                let key = merge_write(0, offset, width, value);
                self.locked = key != 0xC5AC_CE55;
            }
            _ => {}
        }
    }

    fn reset(&mut self) {
        self.ctrl = 0;
        self.cyccnt_offset = 0;
        self.anchor_ps = 0;
        self.locked = false;
    }
}

/// `NVIC->STIR` (Software Triggered Interrupt Register) MMIO view (`0xE000_EF00`, size `0x4`).
///
/// Reference: ARMv7-M Architecture Reference Manual (DDI0403E) §B3.4.13.
/// Writing `intid` (`bits[8:0]`) pends external interrupt `intid` in `NVIC->ISPR`.
pub struct StirMmio {
    state: Arc<Mutex<ArmNvicState>>,
}

impl StirMmio {
    /// Creates an STIR MMIO view backed by `state`.
    pub fn new(state: Arc<Mutex<ArmNvicState>>) -> Self {
        Self { state }
    }
}

impl MmioPeripheral for StirMmio {
    fn name(&self) -> &str {
        "NVIC_STIR"
    }

    fn read(&mut self, _offset: u64, _width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        0 // WO register
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        if (offset & !3) != 0 {
            return;
        }
        let intid = (merge_write(0, offset, width, value) & 0x1FF) as usize;
        if intid >= MAX_IRQS {
            return;
        }
        let Ok(mut s) = self.state.lock() else {
            return;
        };
        let word = intid / 32;
        let bit = 1u32 << (intid % 32);
        s.ispr[word] |= bit;
        if (s.iser[word] & bit) != 0 {
            ctx.request_cpu_stop();
        }
    }
}

/// SCB MMIO view (`0xE000_ED00`, size `0x100`, including `DEMCR` at `0xFC`).
pub struct ScbMmio {
    state: Arc<Mutex<ArmNvicState>>,
}

impl ScbMmio {
    /// Creates an SCB MMIO view backed by `state`.
    pub fn new(state: Arc<Mutex<ArmNvicState>>) -> Self {
        Self { state }
    }
}

impl MmioPeripheral for ScbMmio {
    fn name(&self) -> &str {
        "SCB"
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let Ok(s) = self.state.lock() else {
            return 0;
        };
        let reg = offset & !3;
        let word = match reg {
            0x00 => s.cpuid,
            0x04 => {
                let mut icsr = 0u32;
                if s.pendsv_pending {
                    icsr |= 1 << 28;
                }
                if s.systick_pending {
                    icsr |= 1 << 26;
                }
                icsr
            }
            0x08 => s.vtor,
            0x0C => s.aircr,
            0x10 => s.scr,
            0x14 => s.ccr,
            0x88 => s.cpacr,
            0xFC => s.demcr,
            0x18..=0x20 => {
                let base = (reg - 0x18) as usize;
                u32::from_le_bytes([
                    s.shpr[base],
                    s.shpr[base + 1],
                    s.shpr[base + 2],
                    s.shpr[base + 3],
                ])
            }
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let Ok(mut s) = self.state.lock() else {
            return;
        };
        let reg = offset & !3;
        match reg {
            0x04 => {
                let w = merge_write(0, offset, width, value);
                if (w & (1 << 28)) != 0 {
                    s.pendsv_pending = true;
                    ctx.request_cpu_stop();
                }
                if (w & (1 << 27)) != 0 {
                    s.pendsv_pending = false;
                }
                if (w & (1 << 26)) != 0 {
                    s.systick_pending = true;
                    ctx.request_cpu_stop();
                }
                if (w & (1 << 25)) != 0 {
                    s.systick_pending = false;
                }
            }
            0x08 => {
                s.vtor = merge_write(s.vtor, offset, width, value) & 0xFFFF_FF80;
            }
            0x0C => {
                if (value >> 16) == 0x05FA {
                    s.aircr = (value & 0x0000_FFFF) | 0xFA05_0000;
                    if (value & (1 << 2)) != 0 {
                        // SYSRESETREQ (ARMv7-M §B3.2.6): trigger a warm system reset.
                        ctx.request_system_reset();
                    }
                }
            }
            0x10 => s.scr = merge_write(s.scr, offset, width, value),
            0x14 => s.ccr = merge_write(s.ccr, offset, width, value),
            0x88 => s.cpacr = merge_write(s.cpacr, offset, width, value),
            0xFC => s.demcr = merge_write(s.demcr, offset, width, value),
            0x18..=0x20 => {
                let base = (reg - 0x18) as usize;
                let cur = u32::from_le_bytes([
                    s.shpr[base],
                    s.shpr[base + 1],
                    s.shpr[base + 2],
                    s.shpr[base + 3],
                ]);
                let next = merge_write(cur, offset, width, value).to_le_bytes();
                s.shpr[base..base + 4].copy_from_slice(&next);
            }
            _ => {}
        }
    }
}

/// FPU (Floating-Point Unit) MMIO view (`0xE000_EF30`, size `0x20`).
pub struct FpuMmio {
    state: Arc<Mutex<ArmNvicState>>,
}

impl FpuMmio {
    /// Creates an FPU MMIO view backed by `state`.
    pub fn new(state: Arc<Mutex<ArmNvicState>>) -> Self {
        Self { state }
    }
}

impl MmioPeripheral for FpuMmio {
    fn name(&self) -> &str {
        "FPU"
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let Ok(s) = self.state.lock() else {
            return 0;
        };
        let reg = offset & !3;
        let word = match reg {
            0x04 => s.fpccr,
            0x08 => s.fpcar,
            0x0C => s.fpdscr,
            0x10 => 0x1011_0021, // MVFR0
            0x14 => 0x1100_0011, // MVFR1
            0x18 => 0x0000_0000, // MVFR2
            _ => 0,
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, _ctx: &mut SimContext<'_>) {
        let Ok(mut s) = self.state.lock() else {
            return;
        };
        let reg = offset & !3;
        match reg {
            0x04 => s.fpccr = merge_write(s.fpccr, offset, width, value),
            0x08 => s.fpcar = merge_write(s.fpcar, offset, width, value),
            0x0C => s.fpdscr = merge_write(s.fpdscr, offset, width, value),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsemu_core::{ClockTree, EventScheduler, PeriphId};

    #[test]
    fn scb_cpacr_and_fpu_mmio_registers() {
        let state = ArmNvicState::shared(0x410F_C241);
        let mut scb = ScbMmio::new(Arc::clone(&state));
        let mut fpu = FpuMmio::new(Arc::clone(&state));
        let mut clocks = ClockTree::new();
        let mut sched = EventScheduler::new();
        let mut intc = ArmNvicController::new(Arc::clone(&state));
        let mut stop = false;
        let mut ctx = SimContext::new(
            0,
            &mut clocks,
            &mut sched,
            &mut intc,
            PeriphId(0),
            &mut stop,
            None,
        );

        assert_eq!(scb.read(0x88, AccessWidth::Word, &mut ctx), 0);
        scb.write(0x88, AccessWidth::Word, 0x00F0_0000, &mut ctx);
        assert_eq!(scb.read(0x88, AccessWidth::Word, &mut ctx), 0x00F0_0000);

        assert_eq!(fpu.read(0x04, AccessWidth::Word, &mut ctx), 0xC000_0000);
        fpu.write(0x04, AccessWidth::Word, 0x8000_0001, &mut ctx);
        assert_eq!(fpu.read(0x04, AccessWidth::Word, &mut ctx), 0x8000_0001);

        fpu.write(0x08, AccessWidth::Word, 0x2000_1000, &mut ctx);
        assert_eq!(fpu.read(0x08, AccessWidth::Word, &mut ctx), 0x2000_1000);

        fpu.write(0x0C, AccessWidth::Word, 0x0300_0000, &mut ctx);
        assert_eq!(fpu.read(0x0C, AccessWidth::Word, &mut ctx), 0x0300_0000);

        assert_eq!(fpu.read(0x10, AccessWidth::Word, &mut ctx), 0x1011_0021);
        assert_eq!(fpu.read(0x14, AccessWidth::Word, &mut ctx), 0x1100_0011);
        assert_eq!(fpu.read(0x18, AccessWidth::Word, &mut ctx), 0x0000_0000);
        // RO MVFR registers ignore writes
        fpu.write(0x10, AccessWidth::Word, 0, &mut ctx);
        assert_eq!(fpu.read(0x10, AccessWidth::Word, &mut ctx), 0x1011_0021);
    }

    #[test]
    fn scb_aircr_sysresetreq_emits_system_reset() {
        let state = ArmNvicState::shared(0x410F_C241);
        let mut scb = ScbMmio::new(Arc::clone(&state));
        let mut clocks = ClockTree::new();
        let mut sched = EventScheduler::new();
        let mut intc = ArmNvicController::new(Arc::clone(&state));
        let mut stop = false;
        let mut ops = Vec::new();
        // Wrong VECTKEY must be ignored.
        {
            let mut ctx = SimContext::new(
                0,
                &mut clocks,
                &mut sched,
                &mut intc,
                PeriphId(0),
                &mut stop,
                None,
            )
            .with_core_ops(&mut ops);
            scb.write(0x0C, AccessWidth::Word, 0x1234_0004, &mut ctx);
        }
        assert!(ops.is_empty());

        // Valid VECTKEY (0x05FA) + SYSRESETREQ (bit 2) must queue CoreControlOp::SystemReset.
        {
            let mut ctx = SimContext::new(
                0,
                &mut clocks,
                &mut sched,
                &mut intc,
                PeriphId(0),
                &mut stop,
                None,
            )
            .with_core_ops(&mut ops);
            scb.write(0x0C, AccessWidth::Word, 0x05FA_0004, &mut ctx);
        }
        assert_eq!(ops, vec![rsemu_core::CoreControlOp::SystemReset]);
        assert!(stop);
    }
}
