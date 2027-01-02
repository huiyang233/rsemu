//! Memory-mapped peripheral interface, simulation context, and fallback SVD register bank.

use std::collections::{HashMap, HashSet};

use tracing::debug;

use crate::bus::AccessWidth;
use crate::intc::InterruptController;
use crate::scheduler::{EventScheduler, EventToken, PeriphId};
use crate::target::PeripheralSpec;
use crate::time::{ClockTree, SimTimePs};

/// Memory access interface exposed to DMA-capable peripherals inside `SimContext`.
pub trait DmaMemory: Send {
    /// Reads a contiguous slice of bytes from system RAM/ROM starting at `addr`.
    fn read_bytes(&self, addr: u64, buf: &mut [u8]) -> Result<(), String>;

    /// Writes a contiguous slice of bytes into writable system RAM starting at `addr`.
    fn write_bytes(&mut self, addr: u64, data: &[u8]) -> Result<(), String>;

    /// Writes bytes directly into a backing non-volatile (e.g., Flash) segment during
    /// hardware-gated IAP programming or erase, bypassing the normal CPU read-only check.
    fn write_flash_bytes(&mut self, addr: u64, data: &[u8]) -> Result<(), String> {
        self.write_bytes(addr, data)
    }
}

/// Readiness state of a peripheral data register for DMA request (DRQ) handshaking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DmaReqState {
    /// No DMA request gating applies (e.g., RAM/ROM or un-gated peripheral).
    AlwaysReady,
    /// Peripheral currently asserts a DMA request for one transfer beat.
    Ready,
    /// Peripheral does not currently assert a DMA request; DMA must wait until notified.
    NotReady,
}

/// Bus-level MMIO router exposed to DMA-capable peripherals inside `SimContext`.
///
/// Allows DMA controllers to execute real memory-to-peripheral (M2P) and peripheral-to-memory
/// (P2M) transfers against other registered `MmioPeripheral` slots without re-entering the active
/// DMA controller.
pub trait MmioBusAccess: Send {
    /// Attempts to read `width` from `addr` if `addr` maps to an MMIO peripheral or fallback range.
    ///
    /// Returns `None` when `addr` does not belong to any MMIO region (so caller falls back to RAM/ROM).
    #[allow(clippy::too_many_arguments)]
    fn read_mmio(
        &mut self,
        addr: u64,
        width: AccessWidth,
        now_ps: SimTimePs,
        clocks: &mut ClockTree,
        scheduler: &mut EventScheduler,
        intc: &mut dyn InterruptController,
        stop_requested: &mut bool,
    ) -> Option<Result<u32, String>>;

    /// Attempts to write `value` of `width` to `addr` if `addr` maps to an MMIO peripheral or fallback range.
    ///
    /// Returns `None` when `addr` does not belong to any MMIO region (so caller falls back to RAM/ROM).
    #[allow(clippy::too_many_arguments)]
    fn write_mmio(
        &mut self,
        addr: u64,
        width: AccessWidth,
        value: u32,
        now_ps: SimTimePs,
        clocks: &mut ClockTree,
        scheduler: &mut EventScheduler,
        intc: &mut dyn InterruptController,
        stop_requested: &mut bool,
    ) -> Option<Result<(), String>>;

    /// Queries whether a DMA transfer at `addr` (`is_write`: `true` for M2P, `false` for P2M)
    /// is currently requested/ready by the owning MMIO peripheral.
    ///
    /// Returns `None` when `addr` does not map to a registered MMIO peripheral.
    #[allow(clippy::too_many_arguments)]
    fn dma_req_state(
        &mut self,
        addr: u64,
        is_write: bool,
        now_ps: SimTimePs,
        clocks: &mut ClockTree,
        scheduler: &mut EventScheduler,
        intc: &mut dyn InterruptController,
        stop_requested: &mut bool,
    ) -> Option<DmaReqState> {
        let _ = (
            addr,
            is_write,
            now_ps,
            clocks,
            scheduler,
            intc,
            stop_requested,
        );
        None
    }
}

/// Dynamic CPU core start/halt/reset request emitted by power/system control peripherals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreControlOp {
    Start {
        core: usize,
        entry_addr: Option<u64>,
    },
    Halt {
        core: usize,
    },
    SystemReset,
}

/// Execution context passed to every `MmioPeripheral` read, write, and event callback.
pub struct SimContext<'a> {
    now_ps: SimTimePs,
    clocks: &'a mut ClockTree,
    scheduler: &'a mut EventScheduler,
    intc: &'a mut dyn InterruptController,
    current_periph: PeriphId,
    stop_requested: &'a mut bool,
    dma_mem: Option<&'a mut dyn DmaMemory>,
    mmio_bus: Option<&'a mut dyn MmioBusAccess>,
    core_ops: Option<&'a mut Vec<CoreControlOp>>,
    pending_drq: Option<&'a mut Vec<PeriphId>>,
    pending_mem_fills: Option<&'a mut Vec<(u64, usize, u8)>>,
}

impl<'a> SimContext<'a> {
    /// Constructs a new simulation context for a single peripheral interaction.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        now_ps: SimTimePs,
        clocks: &'a mut ClockTree,
        scheduler: &'a mut EventScheduler,
        intc: &'a mut dyn InterruptController,
        current_periph: PeriphId,
        stop_requested: &'a mut bool,
        dma_mem: Option<&'a mut dyn DmaMemory>,
    ) -> Self {
        Self {
            now_ps,
            clocks,
            scheduler,
            intc,
            current_periph,
            stop_requested,
            dma_mem,
            mmio_bus: None,
            core_ops: None,
            pending_drq: None,
            pending_mem_fills: None,
        }
    }

    /// Attaches a queue for deferred non-volatile memory fills (e.g. Flash erase).
    pub fn with_pending_mem_fills(
        mut self,
        pending_mem_fills: &'a mut Vec<(u64, usize, u8)>,
    ) -> Self {
        self.pending_mem_fills = Some(pending_mem_fills);
        self
    }

    /// Requests filling `[addr, addr + len)` with `byte` on the backing memory space
    /// (used by Flash controllers for sector/mass erase to `0xFF`).
    pub fn request_mem_fill(&mut self, addr: u64, len: usize, byte: u8) {
        if let Some(q) = self.pending_mem_fills.as_deref_mut() {
            q.push((addr, len, byte));
        }
    }

    /// Attaches an MMIO bus router enabling M2P/P2M DMA transfers to other peripherals.
    pub fn with_mmio_bus(mut self, mmio_bus: &'a mut dyn MmioBusAccess) -> Self {
        self.mmio_bus = Some(mmio_bus);
        self
    }

    /// Attaches a queue for dynamic SMP core start/halt requests.
    pub fn with_core_ops(mut self, core_ops: &'a mut Vec<CoreControlOp>) -> Self {
        self.core_ops = Some(core_ops);
        self
    }

    /// Attaches a queue for peripheral DMA request (DRQ) notifications.
    pub fn with_pending_drq(mut self, pending_drq: &'a mut Vec<PeriphId>) -> Self {
        self.pending_drq = Some(pending_drq);
        self
    }

    /// Signals that this peripheral may now assert a DMA request (DRQ), waking any
    /// armed DMA controller targeting this peripheral's address range.
    pub fn notify_dma_req(&mut self) {
        if let Some(q) = self.pending_drq.as_deref_mut()
            && !q.contains(&self.current_periph)
        {
            q.push(self.current_periph);
        }
    }

    /// Queries whether the peripheral owning `addr` currently asserts a DMA request.
    ///
    /// Returns `DmaReqState::AlwaysReady` for RAM/ROM, fallback ranges, or peripherals
    /// without DRQ gating.
    pub fn dma_req_state(&mut self, addr: u64, is_write: bool) -> DmaReqState {
        if let Some(bus) = self.mmio_bus.as_deref_mut()
            && let Some(state) = bus.dma_req_state(
                addr,
                is_write,
                self.now_ps,
                self.clocks,
                self.scheduler,
                self.intc,
                self.stop_requested,
            )
        {
            return state;
        }
        DmaReqState::AlwaysReady
    }

    /// Requests starting (and optionally resetting to `entry_addr`) a CPU core.
    pub fn request_core_start(&mut self, core: usize, entry_addr: Option<u64>) {
        if let Some(ops) = self.core_ops.as_deref_mut() {
            ops.push(CoreControlOp::Start { core, entry_addr });
        }
        *self.stop_requested = true;
    }

    /// Requests halting a CPU core.
    pub fn request_core_halt(&mut self, core: usize) {
        if let Some(ops) = self.core_ops.as_deref_mut() {
            ops.push(CoreControlOp::Halt { core });
        }
        *self.stop_requested = true;
    }

    /// Requests a warm system reset (resets CPU cores, INTCs, peripherals, and scheduler while
    /// preserving non-volatile memory and monotonic virtual time).
    pub fn request_system_reset(&mut self) {
        if let Some(ops) = self.core_ops.as_deref_mut() {
            ops.push(CoreControlOp::SystemReset);
        }
        *self.stop_requested = true;
    }

    /// Returns the current global virtual time in picoseconds.
    #[inline]
    pub fn now_ps(&self) -> SimTimePs {
        self.now_ps
    }

    /// Queries the current frequency of a named clock domain in Hz.
    #[inline]
    pub fn clock_hz(&self, domain: &str) -> u64 {
        self.clocks.hz(domain)
    }

    /// Updates a named clock domain frequency and requests CPU budget refresh.
    pub fn set_clock_hz(&mut self, domain: &str, hz: u64) {
        let prev = self.clocks.hz(domain);
        self.clocks.set_hz(domain, hz);
        if prev != hz {
            *self.stop_requested = true;
        }
    }

    /// Schedules an event for the currently executing peripheral after `delay_ps`.
    pub fn schedule_after(&mut self, delay_ps: SimTimePs, tag: u32) -> EventToken {
        self.scheduler
            .schedule_after(self.now_ps, delay_ps, self.current_periph, tag)
    }

    /// Schedules an event targeting an explicit peripheral after `delay_ps`.
    pub fn schedule_for_after(
        &mut self,
        target: PeriphId,
        delay_ps: SimTimePs,
        tag: u32,
    ) -> EventToken {
        self.scheduler
            .schedule_after(self.now_ps, delay_ps, target, tag)
    }

    /// Cancels a previously scheduled event token.
    pub fn cancel_event(&mut self, token: EventToken) {
        self.scheduler.cancel(token);
    }

    /// Asserts an interrupt line and interrupts the current CPU batch so it can be serviced promptly.
    pub fn raise_irq(&mut self, irq: u32) {
        self.intc.raise_irq(irq);
        *self.stop_requested = true;
    }

    /// Deasserts an interrupt line.
    pub fn lower_irq(&mut self, irq: u32) {
        self.intc.lower_irq(irq);
    }

    /// Requests the CPU backend to stop its current execution budget cleanly after this MMIO access.
    pub fn request_cpu_stop(&mut self) {
        *self.stop_requested = true;
    }

    /// Returns the `PeriphId` of the peripheral currently being accessed.
    #[inline]
    pub fn current_periph(&self) -> PeriphId {
        self.current_periph
    }

    /// Executes a bulk DMA read from RAM/ROM into `buf`.
    pub fn dma_read(&self, addr: u64, buf: &mut [u8]) -> Result<(), String> {
        let mem = self
            .dma_mem
            .as_deref()
            .ok_or_else(|| "DMA memory interface unavailable".to_string())?;
        mem.read_bytes(addr, buf)
    }

    /// Executes a bulk DMA write from `data` into writable RAM.
    pub fn dma_write(&mut self, addr: u64, data: &[u8]) -> Result<(), String> {
        let mem = self
            .dma_mem
            .as_deref_mut()
            .ok_or_else(|| "DMA memory interface unavailable".to_string())?;
        mem.write_bytes(addr, data)
    }

    /// Writes `data` directly into a backing Flash/ROM segment (e.g. IAP or Flash MMU mapping),
    /// bypassing normal CPU read-only protection.
    pub fn dma_write_flash(&mut self, addr: u64, data: &[u8]) -> Result<(), String> {
        let mem = self
            .dma_mem
            .as_deref_mut()
            .ok_or_else(|| "DMA memory interface unavailable".to_string())?;
        mem.write_flash_bytes(addr, data)
    }

    /// Reads a single element of `width` from either an MMIO peripheral or RAM/ROM.
    ///
    /// Checks MMIO mappings first so peripheral data registers (e.g. `ADC.DR`, `SPI.DR`,
    /// `USART.DR`) are serviced with exact access width and never touch cached RAM.
    pub fn dma_read_width(&mut self, addr: u64, width: AccessWidth) -> Result<u32, String> {
        if let Some(bus) = self.mmio_bus.as_deref_mut()
            && let Some(res) = bus.read_mmio(
                addr,
                width,
                self.now_ps,
                self.clocks,
                self.scheduler,
                self.intc,
                self.stop_requested,
            )
        {
            return res;
        }
        let mut buf = [0u8; 4];
        let len = width.byte_len();
        self.dma_read(addr, &mut buf[..len])?;
        Ok(u32::from_le_bytes(buf) & width.mask())
    }

    /// Writes a single element of `width` to either an MMIO peripheral or writable RAM.
    ///
    /// Checks MMIO mappings first so peripheral data registers (e.g. `USART.DR`, `SPI.DR`)
    /// trigger real hardware transfers with exact access width.
    pub fn dma_write_width(
        &mut self,
        addr: u64,
        width: AccessWidth,
        value: u32,
    ) -> Result<(), String> {
        if let Some(bus) = self.mmio_bus.as_deref_mut()
            && let Some(res) = bus.write_mmio(
                addr,
                width,
                value & width.mask(),
                self.now_ps,
                self.clocks,
                self.scheduler,
                self.intc,
                self.stop_requested,
            )
        {
            return res;
        }
        let bytes = value.to_le_bytes();
        let len = width.byte_len();
        self.dma_write(addr, &bytes[..len])
    }
}

/// Uniform interface implemented by all on-chip IP blocks (timers, UARTs, SPI, GPIO, INTC views, etc.).
pub trait MmioPeripheral: Send {
    /// Human-readable instance name (e.g., `"USART1"`, `"TIM2"`).
    fn name(&self) -> &str;

    /// Handles a read at `offset` relative to the peripheral's registered base address.
    fn read(&mut self, offset: u64, width: AccessWidth, ctx: &mut SimContext<'_>) -> u32;

    /// Handles a write at `offset` relative to the peripheral's registered base address.
    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>);

    /// Handles a discrete event fired by `EventScheduler`.
    fn on_event(&mut self, _tag: u32, _ctx: &mut SimContext<'_>) {}

    /// Polls asynchronous external inputs (e.g., UART RX bytes, GPIO pin injections)
    /// and raises enabled interrupts so sleeping CPUs wake promptly.
    fn poll_external(&mut self, _ctx: &mut SimContext<'_>) {}

    /// Queries whether this peripheral currently asserts a DMA request at `offset`.
    ///
    /// `is_write` is `true` for memory-to-peripheral (M2P) writes and `false` for
    /// peripheral-to-memory (P2M) reads.
    fn dma_req_state(
        &mut self,
        _offset: u64,
        _is_write: bool,
        _ctx: &mut SimContext<'_>,
    ) -> DmaReqState {
        DmaReqState::AlwaysReady
    }

    /// Returns `true` if this peripheral acts as a DMA controller and should receive
    /// `on_dma_notify` signals when other peripherals assert DMA requests.
    fn handles_dma_notify(&self) -> bool {
        false
    }

    /// Notifies a DMA controller that a peripheral covering
    /// `[periph_base, periph_base + periph_size)` may now have an asserted DMA request.
    fn on_dma_notify(&mut self, _periph_base: u64, _periph_size: u64, _ctx: &mut SimContext<'_>) {}

    /// Resets the peripheral back to its hardware power-on defaults.
    fn reset(&mut self) {}
}

/// Word-backed register bank storing SVD reset values for unmodeled MMIO addresses.
///
/// Logs each unmodeled address at most once via `tracing::debug!` to prevent log spam.
#[derive(Debug, Default)]
pub struct FallbackMmioBank {
    words: HashMap<u64, u32>,
    logged_reads: HashSet<u64>,
    logged_writes: HashSet<u64>,
}

impl FallbackMmioBank {
    /// Creates an empty fallback MMIO register bank.
    pub fn new() -> Self {
        Self::default()
    }

    /// Seeds register reset values from parsed SVD peripheral descriptions.
    pub fn seed_from_svd(&mut self, peripherals: &[PeripheralSpec]) {
        for p in peripherals {
            for r in &p.registers {
                let word_addr = r.address & !3;
                let shift = ((r.address & 3) * 8) as u32;
                let entry = self.words.entry(word_addr).or_insert(0);
                *entry |= (r.reset_value as u32) << shift;
            }
        }
    }

    /// Reads an unmodeled address respecting access width and alignment.
    pub fn read(&mut self, addr: u64, width: AccessWidth) -> u32 {
        let word_addr = addr & !3;
        if self.logged_reads.insert(addr) {
            debug!(addr = format_args!("0x{addr:08x}"), "unmodeled MMIO read");
        }
        let word = self.words.get(&word_addr).copied().unwrap_or(0);
        let shift = ((addr & 3) * 8) as u32;
        (word >> shift) & width.mask()
    }

    /// Writes an unmodeled address respecting access width and alignment.
    pub fn write(&mut self, addr: u64, width: AccessWidth, value: u32) {
        let word_addr = addr & !3;
        if self.logged_writes.insert(addr) {
            debug!(
                addr = format_args!("0x{addr:08x}"),
                value = format_args!("0x{value:08x}"),
                "unmodeled MMIO write"
            );
        }
        let shift = ((addr & 3) * 8) as u32;
        let mask = width.mask().wrapping_shl(shift);
        let entry = self.words.entry(word_addr).or_insert(0);
        *entry = (*entry & !mask) | ((value & width.mask()).wrapping_shl(shift));
    }

    /// Clears all stored values (caller should re-seed from SVD if needed).
    pub fn clear(&mut self) {
        self.words.clear();
        self.logged_reads.clear();
        self.logged_writes.clear();
    }
}
