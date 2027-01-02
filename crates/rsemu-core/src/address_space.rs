//! Declarative, vendor-agnostic address space routing for RAM/ROM, aliases, bit-bands, and MMIO.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::bus::AccessWidth;
use crate::intc::InterruptController;
use crate::mmio::{
    CoreControlOp, DmaMemory, DmaReqState, FallbackMmioBank, MmioBusAccess, MmioPeripheral,
    SimContext,
};
use crate::scheduler::{EventScheduler, PeriphId};
use crate::target::PeripheralSpec;
use crate::time::{ClockTree, SimTimePs};

/// Backing storage descriptor for a contiguous RAM or ROM/Flash region.
#[derive(Debug, Clone)]
pub struct MemorySegment {
    /// Human-readable name (e.g., `"flash"`, `"sram"`, `"iram"`).
    pub name: String,
    /// Starting physical address.
    pub base: u64,
    /// Whether CPU and DMA writes are permitted.
    pub writable: bool,
    /// Whether CPU instruction fetches are permitted.
    pub executable: bool,
    /// Optional hardware write-enable gate allowing IAP programming (NOR AND semantics)
    /// into an otherwise read-only segment (e.g. on-chip Flash while `CR.PG=1`).
    pub program_gate: Option<Arc<AtomicBool>>,
    /// Byte storage backing this segment.
    pub data: Vec<u8>,
}

impl MemorySegment {
    /// Creates a zero-initialized memory segment of `size` bytes.
    pub fn new(
        name: impl Into<String>,
        base: u64,
        size: usize,
        writable: bool,
        executable: bool,
    ) -> Self {
        Self {
            name: name.into(),
            base,
            writable,
            executable,
            program_gate: None,
            data: vec![0u8; size],
        }
    }

    /// Inclusive start address.
    #[inline]
    pub fn base(&self) -> u64 {
        self.base
    }

    /// Length in bytes.
    #[inline]
    pub fn len(&self) -> usize {
        self.data.len()
    }

    /// Returns `true` if segment length is zero.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// Exclusive end address.
    #[inline]
    pub fn end(&self) -> u64 {
        self.base.saturating_add(self.data.len() as u64)
    }

    /// Returns `true` if `addr` falls within `[base, end)`.
    #[inline]
    pub fn contains(&self, addr: u64) -> bool {
        addr >= self.base && addr < self.end()
    }
}

/// Address alias mapping `[alias_start, alias_start + size)` to `[target_start, ...)`.
#[derive(Debug, Clone)]
pub struct AliasRegion {
    pub alias_start: u64,
    pub size: u64,
    pub target_start: u64,
}

impl AliasRegion {
    /// Translates `addr` if it falls inside this alias window.
    #[inline]
    pub fn translate(&self, addr: u64) -> Option<u64> {
        let end = self.alias_start.saturating_add(self.size);
        if (self.alias_start..end).contains(&addr) {
            Some(self.target_start.saturating_add(addr - self.alias_start))
        } else {
            None
        }
    }
}

/// Optional peripheral bit-band alias region declared by SoC configuration.
#[derive(Debug, Clone)]
pub struct BitBandRegion {
    pub alias_start: u64,
    pub alias_end: u64,
    pub target_base: u64,
}

impl BitBandRegion {
    /// Resolves a bit-band alias write into `(target_word_addr, bit_index)`.
    #[inline]
    pub fn resolve(&self, addr: u64) -> Option<(u64, u8)> {
        if !(self.alias_start..self.alias_end).contains(&addr) {
            return None;
        }
        let bit_word_offset = addr - self.alias_start;
        let byte_offset = bit_word_offset / 32;
        let bit = ((bit_word_offset % 32) / 4) as u8;
        Some((self.target_base.saturating_add(byte_offset), bit))
    }
}

struct PeripheralSlot {
    base: u64,
    size: u64,
    periph: Option<Box<dyn MmioPeripheral>>,
}

impl PeripheralSlot {
    #[inline]
    fn contains(&self, addr: u64) -> bool {
        addr >= self.base && addr < self.base.saturating_add(self.size)
    }
}

/// Shared view over `AddressSpace`'s RAM/ROM segments implementing `DmaMemory`.
struct RamRomDmaView<'a> {
    segments: &'a mut [MemorySegment],
}

impl DmaMemory for RamRomDmaView<'_> {
    fn read_bytes(&self, addr: u64, buf: &mut [u8]) -> Result<(), String> {
        let end = addr
            .checked_add(buf.len() as u64)
            .ok_or_else(|| format!("DMA read overflow at 0x{addr:08x}"))?;
        let seg = self
            .segments
            .iter()
            .find(|s| addr >= s.base() && end <= s.end())
            .ok_or_else(|| format!("DMA read out of bounds: 0x{addr:08x}..0x{end:08x}"))?;
        let off = (addr - seg.base()) as usize;
        buf.copy_from_slice(&seg.data[off..off + buf.len()]);
        Ok(())
    }

    fn write_bytes(&mut self, addr: u64, data: &[u8]) -> Result<(), String> {
        let end = addr
            .checked_add(data.len() as u64)
            .ok_or_else(|| format!("DMA write overflow at 0x{addr:08x}"))?;
        let seg = self
            .segments
            .iter_mut()
            .find(|s| addr >= s.base() && end <= s.end())
            .ok_or_else(|| format!("DMA write out of bounds: 0x{addr:08x}..0x{end:08x}"))?;
        if !seg.writable {
            return Err(format!(
                "DMA write to read-only region '{}' at 0x{addr:08x}",
                seg.name
            ));
        }
        let off = (addr - seg.base()) as usize;
        seg.data[off..off + data.len()].copy_from_slice(data);
        Ok(())
    }
}

/// Disjoint view over `AddressSpace`'s MMIO slots and fallback bank implementing `MmioBusAccess`.
struct MmioBusRouter<'a> {
    aliases: &'a [AliasRegion],
    peripherals: &'a mut [PeripheralSlot],
    fallback_ranges: &'a [Range<u64>],
    fallback_bank: &'a mut FallbackMmioBank,
    pending_drq: &'a mut Vec<PeriphId>,
}

impl MmioBusRouter<'_> {
    fn resolve_alias(&self, addr: u64) -> u64 {
        for alias in self.aliases {
            if let Some(target) = alias.translate(addr) {
                return target;
            }
        }
        addr
    }
}

impl MmioBusAccess for MmioBusRouter<'_> {
    fn read_mmio(
        &mut self,
        addr: u64,
        width: AccessWidth,
        now_ps: SimTimePs,
        clocks: &mut ClockTree,
        scheduler: &mut EventScheduler,
        intc: &mut dyn InterruptController,
        stop_requested: &mut bool,
    ) -> Option<Result<u32, String>> {
        let resolved = self.resolve_alias(addr);
        if let Some(idx) = self.peripherals.iter().position(|s| s.contains(resolved)) {
            let base = self.peripherals[idx].base;
            let Some(mut periph) = self.peripherals[idx].periph.take() else {
                return Some(Err(format!("re-entrant DMA MMIO read at 0x{addr:08x}")));
            };
            let offset = resolved - base;
            let val = {
                let mut ctx = SimContext::new(
                    now_ps,
                    clocks,
                    scheduler,
                    intc,
                    PeriphId(idx),
                    stop_requested,
                    None,
                )
                .with_pending_drq(&mut *self.pending_drq);
                periph.read(offset, width, &mut ctx)
            };
            self.peripherals[idx].periph = Some(periph);
            return Some(Ok(val & width.mask()));
        }
        if self.fallback_ranges.iter().any(|r| r.contains(&resolved)) {
            return Some(Ok(self.fallback_bank.read(resolved, width)));
        }
        None
    }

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
    ) -> Option<Result<(), String>> {
        let resolved = self.resolve_alias(addr);
        if let Some(idx) = self.peripherals.iter().position(|s| s.contains(resolved)) {
            let base = self.peripherals[idx].base;
            let Some(mut periph) = self.peripherals[idx].periph.take() else {
                return Some(Err(format!("re-entrant DMA MMIO write at 0x{addr:08x}")));
            };
            let offset = resolved - base;
            {
                let mut ctx = SimContext::new(
                    now_ps,
                    clocks,
                    scheduler,
                    intc,
                    PeriphId(idx),
                    stop_requested,
                    None,
                )
                .with_pending_drq(&mut *self.pending_drq);
                periph.write(offset, width, value & width.mask(), &mut ctx);
            }
            self.peripherals[idx].periph = Some(periph);
            return Some(Ok(()));
        }
        if self.fallback_ranges.iter().any(|r| r.contains(&resolved)) {
            self.fallback_bank.write(resolved, width, value);
            return Some(Ok(()));
        }
        None
    }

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
        let resolved = self.resolve_alias(addr);
        if let Some(idx) = self.peripherals.iter().position(|s| s.contains(resolved)) {
            let base = self.peripherals[idx].base;
            let mut periph = self.peripherals[idx].periph.take()?;
            let offset = resolved - base;
            let state = {
                let mut ctx = SimContext::new(
                    now_ps,
                    clocks,
                    scheduler,
                    intc,
                    PeriphId(idx),
                    stop_requested,
                    None,
                )
                .with_pending_drq(&mut *self.pending_drq);
                periph.dma_req_state(offset, is_write, &mut ctx)
            };
            self.peripherals[idx].periph = Some(periph);
            return Some(state);
        }
        if self.fallback_ranges.iter().any(|r| r.contains(&resolved)) {
            return Some(DmaReqState::AlwaysReady);
        }
        None
    }
}

/// Bundle of runtime references needed to route an MMIO access or scheduled event.
pub struct DispatchEnv<'a> {
    pub now_ps: SimTimePs,
    pub clocks: &'a mut ClockTree,
    pub scheduler: &'a mut EventScheduler,
    pub intc: &'a mut dyn InterruptController,
    pub stop_requested: &'a mut bool,
    /// Optional host/CPU memory override for live DMA coherence during JIT execution.
    pub dma_override: Option<&'a mut dyn DmaMemory>,
}

/// Vendor-agnostic physical address space router.
/// Per-register MMIO access summary recorded when `AddressSpace` tracing is enabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MmioAccessEntry {
    pub last_read_seq: u64,
    pub last_write_seq: u64,
    pub read_count: u64,
    pub write_count: u64,
    pub last_value: u32,
}

#[derive(Debug, Default)]
struct MmioTrace {
    enabled: bool,
    seq: u64,
    entries: HashMap<u64, MmioAccessEntry>,
}

impl MmioTrace {
    fn record_read(&mut self, addr: u64, value: u32) {
        if !self.enabled {
            return;
        }
        self.seq = self.seq.saturating_add(1);
        let entry = self.entries.entry(addr & !3).or_default();
        entry.last_read_seq = self.seq;
        entry.read_count = entry.read_count.saturating_add(1);
        entry.last_value = value;
    }

    fn record_write(&mut self, addr: u64, value: u32) {
        if !self.enabled {
            return;
        }
        self.seq = self.seq.saturating_add(1);
        let entry = self.entries.entry(addr & !3).or_default();
        entry.last_write_seq = self.seq;
        entry.write_count = entry.write_count.saturating_add(1);
        entry.last_value = value;
    }

    fn clear(&mut self) {
        self.seq = 0;
        self.entries.clear();
    }
}

pub struct AddressSpace {
    segments: Vec<MemorySegment>,
    aliases: Vec<AliasRegion>,
    bitbands: Vec<BitBandRegion>,
    peripherals: Vec<PeripheralSlot>,
    fallback_ranges: Vec<Range<u64>>,
    fallback_bank: FallbackMmioBank,
    mmio_trace: Option<MmioTrace>,
    pending_core_ops: Vec<CoreControlOp>,
    dma_controllers: Vec<PeriphId>,
    pending_drq: Vec<PeriphId>,
    pending_mem_fills: Vec<(u64, usize, u8)>,
}

impl Default for AddressSpace {
    fn default() -> Self {
        Self::new()
    }
}

impl AddressSpace {
    /// Creates an empty address space.
    pub fn new() -> Self {
        Self {
            segments: Vec::new(),
            aliases: Vec::new(),
            bitbands: Vec::new(),
            peripherals: Vec::new(),
            fallback_ranges: Vec::new(),
            fallback_bank: FallbackMmioBank::new(),
            mmio_trace: None,
            pending_core_ops: Vec::new(),
            dma_controllers: Vec::new(),
            pending_drq: Vec::new(),
            pending_mem_fills: Vec::new(),
        }
    }

    fn drain_mem_fills(&mut self, env: &mut DispatchEnv<'_>) {
        if self.pending_mem_fills.is_empty() {
            return;
        }
        let fills = std::mem::take(&mut self.pending_mem_fills);
        for (addr, len, byte) in fills {
            let end = addr.saturating_add(len as u64);
            if let Some(seg) = self
                .segments
                .iter_mut()
                .find(|s| addr >= s.base() && end <= s.end())
            {
                let off = (addr - seg.base()) as usize;
                seg.data[off..off + len].fill(byte);
                if let Some(override_mem) = env.dma_override.as_deref_mut() {
                    let _ = override_mem.write_flash_bytes(addr, &seg.data[off..off + len]);
                }
            }
        }
    }

    /// Drains pending dynamic core start/halt requests emitted by MMIO peripherals.
    pub fn take_core_ops(&mut self) -> Vec<CoreControlOp> {
        std::mem::take(&mut self.pending_core_ops)
    }

    /// Enables or disables lightweight MMIO access tracking for SVD live heatmaps.
    pub fn enable_mmio_trace(&mut self, enabled: bool) {
        if enabled {
            let trace = self.mmio_trace.get_or_insert_with(MmioTrace::default);
            trace.enabled = true;
        } else if let Some(trace) = &mut self.mmio_trace {
            trace.enabled = false;
        }
    }

    /// Clears recorded MMIO access history while keeping the enabled state.
    pub fn clear_mmio_trace(&mut self) {
        if let Some(trace) = &mut self.mmio_trace {
            trace.clear();
        }
    }

    /// Returns the monotonic MMIO access sequence counter (`0` when disabled/empty).
    pub fn mmio_trace_seq(&self) -> u64 {
        self.mmio_trace.as_ref().map_or(0, |t| t.seq)
    }

    /// Returns access statistics for a word-aligned register address.
    pub fn mmio_access(&self, addr: u64) -> Option<MmioAccessEntry> {
        self.mmio_trace.as_ref()?.entries.get(&(addr & !3)).copied()
    }

    /// Summarizes MMIO accesses inside `[start, end)` as `(latest_seq, read_seen, write_seen)`.
    pub fn mmio_range_summary(&self, start: u64, end: u64) -> Option<(u64, bool, bool)> {
        let trace = self.mmio_trace.as_ref()?;
        let mut latest = 0u64;
        let mut read = false;
        let mut write = false;
        for (&addr, entry) in &trace.entries {
            if addr >= start && addr < end {
                if entry.read_count > 0 {
                    read = true;
                    latest = latest.max(entry.last_read_seq);
                }
                if entry.write_count > 0 {
                    write = true;
                    latest = latest.max(entry.last_write_seq);
                }
            }
        }
        (latest > 0).then_some((latest, read, write))
    }

    /// Runs `f` with MMIO access tracing temporarily suppressed (for debugger/UI inspection reads).
    pub fn with_trace_suppressed<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let prev = self.mmio_trace.as_ref().is_some_and(|t| t.enabled);
        if let Some(trace) = &mut self.mmio_trace {
            trace.enabled = false;
        }
        let out = f(self);
        if let Some(trace) = &mut self.mmio_trace {
            trace.enabled = prev;
        }
        out
    }

    /// Registers a RAM or ROM/Flash memory segment.
    pub fn add_segment(&mut self, segment: MemorySegment) {
        self.segments.push(segment);
    }

    /// Returns all registered RAM/ROM segments.
    pub fn segments(&self) -> &[MemorySegment] {
        &self.segments
    }

    /// Registers an address alias window (e.g., boot flash alias or IROM/DROM mirror).
    pub fn add_alias(&mut self, alias: AliasRegion) {
        self.aliases.push(alias);
    }

    /// Returns all registered alias windows.
    pub fn aliases(&self) -> &[AliasRegion] {
        &self.aliases
    }

    /// Registers a peripheral bit-band alias region.
    pub fn add_bitband(&mut self, bitband: BitBandRegion) {
        self.bitbands.push(bitband);
    }

    /// Adds an MMIO address range backed by SVD reset defaults when no IP owns the address.
    pub fn add_fallback_range(&mut self, range: Range<u64>) {
        self.fallback_ranges.push(range);
    }

    /// Seeds unmodeled register reset values from parsed SVD peripheral specs.
    pub fn seed_fallback_from_svd(&mut self, peripherals: &[PeripheralSpec]) {
        self.fallback_bank.seed_from_svd(peripherals);
    }

    /// Registers an MMIO peripheral covering `[base, base + size)` and returns its `PeriphId`.
    pub fn register_peripheral(
        &mut self,
        base: u64,
        size: u64,
        periph: Box<dyn MmioPeripheral>,
    ) -> PeriphId {
        let id = PeriphId(self.peripherals.len());
        if periph.handles_dma_notify() {
            self.dma_controllers.push(id);
        }
        self.peripherals.push(PeripheralSlot {
            base,
            size,
            periph: Some(periph),
        });
        id
    }

    /// Loads firmware bytes into the RAM/ROM segment covering `[addr, addr + data.len())`.
    pub fn load_bytes(&mut self, addr: u64, data: &[u8]) -> Result<(), String> {
        let end = addr
            .checked_add(data.len() as u64)
            .ok_or_else(|| format!("load_bytes overflow at 0x{addr:08x}"))?;
        let seg = self
            .segments
            .iter_mut()
            .find(|s| addr >= s.base() && end <= s.end())
            .ok_or_else(|| {
                format!("firmware segment 0x{addr:08x}..0x{end:08x} does not fit any memory region")
            })?;
        let off = (addr - seg.base()) as usize;
        seg.data[off..off + data.len()].copy_from_slice(data);
        Ok(())
    }

    /// Reads directly from a RAM/ROM segment (resolving aliases).
    pub fn read_mem_bytes(&self, addr: u64, buf: &mut [u8]) -> Result<(), String> {
        let resolved = self.resolve_alias(addr);
        let end = resolved
            .checked_add(buf.len() as u64)
            .ok_or_else(|| format!("read_mem_bytes overflow at 0x{resolved:08x}"))?;
        let seg = self
            .segments
            .iter()
            .find(|s| resolved >= s.base() && end <= s.end())
            .ok_or_else(|| format!("unmapped memory read 0x{addr:08x}..0x{end:08x}"))?;
        let off = (resolved - seg.base()) as usize;
        buf.copy_from_slice(&seg.data[off..off + buf.len()]);
        Ok(())
    }

    /// Writes directly into a writable RAM segment (resolving aliases).
    pub fn write_mem_bytes(&mut self, addr: u64, data: &[u8]) -> Result<(), String> {
        let resolved = self.resolve_alias(addr);
        let end = resolved
            .checked_add(data.len() as u64)
            .ok_or_else(|| format!("write_mem_bytes overflow at 0x{resolved:08x}"))?;
        let seg = self
            .segments
            .iter_mut()
            .find(|s| resolved >= s.base() && end <= s.end())
            .ok_or_else(|| format!("unmapped memory write 0x{addr:08x}..0x{end:08x}"))?;
        if !seg.writable {
            return Err(format!(
                "write to read-only segment '{}' at 0x{resolved:08x}",
                seg.name
            ));
        }
        let off = (resolved - seg.base()) as usize;
        seg.data[off..off + data.len()].copy_from_slice(data);
        Ok(())
    }

    /// Reads a value of `width` from RAM/ROM, alias, registered peripheral, or fallback bank.
    pub fn read(
        &mut self,
        addr: u64,
        width: AccessWidth,
        env: &mut DispatchEnv<'_>,
    ) -> Result<u32, String> {
        let resolved = self.resolve_alias(addr);
        if let Some(val) = self.read_ram_rom(resolved, width) {
            return Ok(val);
        }

        if let Some((target_byte_addr, bit)) = self.resolve_bitband(resolved) {
            let word_addr = target_byte_addr & !3;
            let byte_shift = ((target_byte_addr & 3) * 8) as u32;
            if let Some(dma) = env.dma_override.as_deref() {
                let mut buf = [0u8; 4];
                if dma.read_bytes(word_addr, &mut buf).is_ok() {
                    return Ok((u32::from_le_bytes(buf) >> (byte_shift + u32::from(bit))) & 1);
                }
            }
            let word = self.read(word_addr, AccessWidth::Word, env)?;
            return Ok((word >> (byte_shift + u32::from(bit))) & 1);
        }

        if let Some(idx) = self.find_peripheral_idx(resolved) {
            let base = self.peripherals[idx].base;
            let Some(mut periph) = self.peripherals[idx].periph.take() else {
                return Err(format!("re-entrant MMIO read at 0x{addr:08x}"));
            };
            let offset = resolved - base;
            let mut nested_drq = Vec::new();
            let val = {
                let mut local_dma = RamRomDmaView {
                    segments: &mut self.segments,
                };
                let dma_ref: &mut dyn DmaMemory = match env.dma_override.as_deref_mut() {
                    Some(override_mem) => override_mem,
                    None => &mut local_dma,
                };
                let mut mmio_router = MmioBusRouter {
                    aliases: &self.aliases,
                    peripherals: &mut self.peripherals,
                    fallback_ranges: &self.fallback_ranges,
                    fallback_bank: &mut self.fallback_bank,
                    pending_drq: &mut nested_drq,
                };
                let mut ctx = SimContext::new(
                    env.now_ps,
                    env.clocks,
                    env.scheduler,
                    env.intc,
                    PeriphId(idx),
                    env.stop_requested,
                    Some(dma_ref),
                )
                .with_mmio_bus(&mut mmio_router)
                .with_core_ops(&mut self.pending_core_ops)
                .with_pending_drq(&mut self.pending_drq);
                periph.read(offset, width, &mut ctx)
            };
            self.peripherals[idx].periph = Some(periph);
            self.pending_drq.extend(nested_drq);
            self.drain_dma_notifications(env);
            let masked = val & width.mask();
            if let Some(trace) = &mut self.mmio_trace {
                trace.record_read(resolved, masked);
            }
            return Ok(masked);
        }

        if self.in_fallback_range(resolved) {
            let val = self.fallback_bank.read(resolved, width);
            if let Some(trace) = &mut self.mmio_trace {
                trace.record_read(resolved, val);
            }
            return Ok(val);
        }

        Err(format!("read from unmapped address 0x{addr:08x}"))
    }

    /// Writes a value of `width` to RAM/ROM, bit-band alias, registered peripheral, or fallback bank.
    pub fn write(
        &mut self,
        addr: u64,
        width: AccessWidth,
        value: u32,
        env: &mut DispatchEnv<'_>,
    ) -> Result<(), String> {
        let resolved = self.resolve_alias(addr);
        if let Some((programmed, gated)) = self.write_ram_rom_or_gated(resolved, width, value)? {
            if gated && let Some(override_mem) = env.dma_override.as_deref_mut() {
                let _ = override_mem.write_flash_bytes(resolved, &programmed[..width.byte_len()]);
            }
            return Ok(());
        }

        if let Some((target_byte_addr, bit)) = self.resolve_bitband(resolved) {
            let word_addr = target_byte_addr & !3;
            let byte_shift = ((target_byte_addr & 3) * 8) as u32;
            let bit_mask = 1u32 << (byte_shift + u32::from(bit));
            if let Some(dma) = env.dma_override.as_deref_mut() {
                let mut buf = [0u8; 4];
                if dma.read_bytes(word_addr, &mut buf).is_ok() {
                    let cur = u32::from_le_bytes(buf);
                    let next = if value & 1 != 0 {
                        cur | bit_mask
                    } else {
                        cur & !bit_mask
                    };
                    dma.write_bytes(word_addr, &next.to_le_bytes())?;
                    return Ok(());
                }
            }
            let cur = self.read(word_addr, AccessWidth::Word, env)?;
            let next = if value & 1 != 0 {
                cur | bit_mask
            } else {
                cur & !bit_mask
            };
            return self.write(word_addr, AccessWidth::Word, next, env);
        }

        if let Some(idx) = self.find_peripheral_idx(resolved) {
            let base = self.peripherals[idx].base;
            let Some(mut periph) = self.peripherals[idx].periph.take() else {
                return Err(format!("re-entrant MMIO write at 0x{addr:08x}"));
            };
            let offset = resolved - base;
            let mut nested_drq = Vec::new();
            {
                let mut local_dma = RamRomDmaView {
                    segments: &mut self.segments,
                };
                let dma_ref: &mut dyn DmaMemory = match env.dma_override.as_deref_mut() {
                    Some(override_mem) => override_mem,
                    None => &mut local_dma,
                };
                let mut mmio_router = MmioBusRouter {
                    aliases: &self.aliases,
                    peripherals: &mut self.peripherals,
                    fallback_ranges: &self.fallback_ranges,
                    fallback_bank: &mut self.fallback_bank,
                    pending_drq: &mut nested_drq,
                };
                let mut ctx = SimContext::new(
                    env.now_ps,
                    env.clocks,
                    env.scheduler,
                    env.intc,
                    PeriphId(idx),
                    env.stop_requested,
                    Some(dma_ref),
                )
                .with_mmio_bus(&mut mmio_router)
                .with_core_ops(&mut self.pending_core_ops)
                .with_pending_drq(&mut self.pending_drq)
                .with_pending_mem_fills(&mut self.pending_mem_fills);
                periph.write(offset, width, value & width.mask(), &mut ctx);
            }
            self.peripherals[idx].periph = Some(periph);
            self.pending_drq.extend(nested_drq);
            self.drain_mem_fills(env);
            self.drain_dma_notifications(env);
            if let Some(trace) = &mut self.mmio_trace {
                trace.record_write(resolved, value & width.mask());
            }
            return Ok(());
        }

        if self.in_fallback_range(resolved) {
            self.fallback_bank.write(resolved, width, value);
            if let Some(trace) = &mut self.mmio_trace {
                trace.record_write(resolved, value & width.mask());
            }
            return Ok(());
        }

        Err(format!("write to unmapped address 0x{addr:08x}"))
    }

    /// Dispatches a due scheduler event to its target peripheral.
    pub fn dispatch_event(&mut self, target: PeriphId, tag: u32, env: &mut DispatchEnv<'_>) {
        let Some(mut periph) = self
            .peripherals
            .get_mut(target.0)
            .and_then(|slot| slot.periph.take())
        else {
            return;
        };
        let mut nested_drq = Vec::new();
        {
            let mut local_dma = RamRomDmaView {
                segments: &mut self.segments,
            };
            let dma_ref: &mut dyn DmaMemory = match env.dma_override.as_deref_mut() {
                Some(override_mem) => override_mem,
                None => &mut local_dma,
            };
            let mut mmio_router = MmioBusRouter {
                aliases: &self.aliases,
                peripherals: &mut self.peripherals,
                fallback_ranges: &self.fallback_ranges,
                fallback_bank: &mut self.fallback_bank,
                pending_drq: &mut nested_drq,
            };
            let mut ctx = SimContext::new(
                env.now_ps,
                env.clocks,
                env.scheduler,
                env.intc,
                target,
                env.stop_requested,
                Some(dma_ref),
            )
            .with_mmio_bus(&mut mmio_router)
            .with_core_ops(&mut self.pending_core_ops)
            .with_pending_drq(&mut self.pending_drq);
            periph.on_event(tag, &mut ctx);
        }
        if let Some(slot) = self.peripherals.get_mut(target.0) {
            slot.periph = Some(periph);
        }
        self.pending_drq.extend(nested_drq);
        self.drain_dma_notifications(env);
    }

    /// Polls all registered peripherals for asynchronous external inputs (UART RX, GPIO edges, etc.).
    pub fn poll_external(&mut self, env: &mut DispatchEnv<'_>) {
        for idx in 0..self.peripherals.len() {
            let Some(mut periph) = self.peripherals[idx].periph.take() else {
                continue;
            };
            {
                let mut local_dma = RamRomDmaView {
                    segments: &mut self.segments,
                };
                let dma_ref: &mut dyn DmaMemory = match env.dma_override.as_deref_mut() {
                    Some(override_mem) => override_mem,
                    None => &mut local_dma,
                };
                let mut ctx = SimContext::new(
                    env.now_ps,
                    env.clocks,
                    env.scheduler,
                    env.intc,
                    PeriphId(idx),
                    env.stop_requested,
                    Some(dma_ref),
                )
                .with_pending_drq(&mut self.pending_drq);
                periph.poll_external(&mut ctx);
            }
            self.peripherals[idx].periph = Some(periph);
        }
        self.drain_dma_notifications(env);
    }

    fn drain_dma_notifications(&mut self, env: &mut DispatchEnv<'_>) {
        if self.dma_controllers.is_empty() || self.pending_drq.is_empty() {
            self.pending_drq.clear();
            return;
        }
        const MAX_DRQ_ROUNDS: usize = 64;
        for _ in 0..MAX_DRQ_ROUNDS {
            let Some(src_id) = self.pending_drq.pop() else {
                break;
            };
            let Some(slot) = self.peripherals.get(src_id.0) else {
                continue;
            };
            let src_base = slot.base;
            let src_size = slot.size;
            for dma_idx in 0..self.dma_controllers.len() {
                let dma_id = self.dma_controllers[dma_idx];
                if dma_id == src_id {
                    continue;
                }
                let Some(mut dma) = self
                    .peripherals
                    .get_mut(dma_id.0)
                    .and_then(|s| s.periph.take())
                else {
                    continue;
                };
                let mut nested_drq = Vec::new();
                {
                    let mut local_dma = RamRomDmaView {
                        segments: &mut self.segments,
                    };
                    let dma_ref: &mut dyn DmaMemory = match env.dma_override.as_deref_mut() {
                        Some(override_mem) => override_mem,
                        None => &mut local_dma,
                    };
                    let mut mmio_router = MmioBusRouter {
                        aliases: &self.aliases,
                        peripherals: &mut self.peripherals,
                        fallback_ranges: &self.fallback_ranges,
                        fallback_bank: &mut self.fallback_bank,
                        pending_drq: &mut nested_drq,
                    };
                    let mut ctx = SimContext::new(
                        env.now_ps,
                        env.clocks,
                        env.scheduler,
                        env.intc,
                        dma_id,
                        env.stop_requested,
                        Some(dma_ref),
                    )
                    .with_mmio_bus(&mut mmio_router)
                    .with_core_ops(&mut self.pending_core_ops)
                    .with_pending_drq(&mut self.pending_drq);
                    dma.on_dma_notify(src_base, src_size, &mut ctx);
                }
                if let Some(slot) = self.peripherals.get_mut(dma_id.0) {
                    slot.periph = Some(dma);
                }
                self.pending_drq.extend(nested_drq);
            }
        }
        self.pending_drq.clear();
    }

    /// Resets all registered MMIO peripherals.
    pub fn reset_peripherals(&mut self) {
        self.clear_mmio_trace();
        self.pending_core_ops.clear();
        self.pending_drq.clear();
        for slot in &mut self.peripherals {
            if let Some(p) = slot.periph.as_mut() {
                p.reset();
            }
        }
    }

    /// Returns `true` if `addr` resolves to a mapped RAM/ROM segment.
    pub fn is_ram_or_rom(&self, addr: u64) -> bool {
        let resolved = self.resolve_alias(addr);
        self.segments.iter().any(|s| s.contains(resolved))
    }

    /// Returns `true` if `addr` belongs to a peripheral slot, bit-band alias, or fallback range.
    pub fn is_mmio(&self, addr: u64) -> bool {
        let resolved = self.resolve_alias(addr);
        self.resolve_bitband(resolved).is_some()
            || self.find_peripheral_idx(resolved).is_some()
            || self.in_fallback_range(resolved)
    }

    /// Returns the number of registered peripherals.
    pub fn peripheral_count(&self) -> usize {
        self.peripherals.len()
    }

    /// Returns all `(start, end_inclusive)` ranges requiring MMIO read/write hooks.
    pub fn mmio_hook_ranges(&self) -> Vec<(u64, u64)> {
        let mut ranges: Vec<(u64, u64)> = Vec::new();
        for slot in &self.peripherals {
            if slot.size > 0 {
                ranges.push((slot.base, slot.base.saturating_add(slot.size - 1)));
            }
        }
        for bb in &self.bitbands {
            if bb.alias_end > bb.alias_start {
                ranges.push((bb.alias_start, bb.alias_end - 1));
            }
        }
        for r in &self.fallback_ranges {
            if r.end > r.start {
                ranges.push((r.start, r.end - 1));
            }
        }
        if ranges.is_empty() {
            return ranges;
        }
        ranges.sort_unstable_by_key(|&(start, _)| start);
        let mut merged = vec![ranges[0]];
        for &(start, end) in &ranges[1..] {
            if let Some(last) = merged.last_mut() {
                if start <= last.1.saturating_add(1) {
                    last.1 = last.1.max(end);
                } else {
                    merged.push((start, end));
                }
            }
        }
        merged
    }

    fn resolve_alias(&self, addr: u64) -> u64 {
        for alias in &self.aliases {
            if let Some(target) = alias.translate(addr) {
                return target;
            }
        }
        addr
    }

    fn resolve_bitband(&self, addr: u64) -> Option<(u64, u8)> {
        for bb in &self.bitbands {
            if let Some(resolved) = bb.resolve(addr) {
                return Some(resolved);
            }
        }
        None
    }

    fn find_peripheral_idx(&self, addr: u64) -> Option<usize> {
        self.peripherals.iter().position(|slot| slot.contains(addr))
    }

    fn in_fallback_range(&self, addr: u64) -> bool {
        self.fallback_ranges.iter().any(|r| r.contains(&addr))
    }

    fn read_ram_rom(&self, addr: u64, width: AccessWidth) -> Option<u32> {
        let len = width.byte_len();
        let end = addr.checked_add(len as u64)?;
        let seg = self
            .segments
            .iter()
            .find(|s| addr >= s.base() && end <= s.end())?;
        let off = (addr - seg.base()) as usize;
        let mut val = 0u32;
        for i in 0..len {
            val |= u32::from(seg.data[off + i]) << (i * 8);
        }
        Some(val)
    }

    fn write_ram_rom_or_gated(
        &mut self,
        addr: u64,
        width: AccessWidth,
        value: u32,
    ) -> Result<Option<([u8; 4], bool)>, String> {
        let len = width.byte_len();
        let Some(end) = addr.checked_add(len as u64) else {
            return Ok(None);
        };
        let Some(seg) = self
            .segments
            .iter_mut()
            .find(|s| addr >= s.base() && end <= s.end())
        else {
            return Ok(None);
        };
        let gated = !seg.writable
            && seg
                .program_gate
                .as_ref()
                .is_some_and(|g| g.load(Ordering::Relaxed));
        if !seg.writable && !gated {
            return Err(format!(
                "write to read-only segment '{}' at 0x{addr:08x}",
                seg.name
            ));
        }
        let off = (addr - seg.base()) as usize;
        let mut out = [0u8; 4];
        for (i, slot) in out.iter_mut().enumerate().take(len) {
            let b = ((value >> (i * 8)) & 0xFF) as u8;
            if gated {
                seg.data[off + i] &= b;
            } else {
                seg.data[off + i] = b;
            }
            *slot = seg.data[off + i];
        }
        Ok(Some((out, gated)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::intc::NullInterruptController;
    use crate::mmio::MmioPeripheral;

    struct EchoReg(u32);
    impl MmioPeripheral for EchoReg {
        fn name(&self) -> &str {
            "ECHO"
        }
        fn read(&mut self, _offset: u64, _width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
            self.0
        }
        fn write(
            &mut self,
            _offset: u64,
            _width: AccessWidth,
            value: u32,
            ctx: &mut SimContext<'_>,
        ) {
            self.0 = value;
            if value == 0xDEAD {
                let mut buf = [0u8; 4];
                if ctx.dma_read(0x2000, &mut buf).is_ok() {
                    let _ = ctx.dma_write(0x2004, &buf);
                }
            }
        }
    }

    #[test]
    fn routes_alias_bitband_and_dma() {
        let mut space = AddressSpace::new();
        space.add_segment(MemorySegment::new("ram", 0x2000, 0x1000, true, false));
        space.add_alias(AliasRegion {
            alias_start: 0x0000,
            size: 0x1000,
            target_start: 0x2000,
        });
        space.add_bitband(BitBandRegion {
            alias_start: 0x5200_0000,
            alias_end: 0x5400_0000,
            target_base: 0x5000_0000,
        });
        space.register_peripheral(0x5000_0000, 0x100, Box::new(EchoReg(0)));
        space.load_bytes(0x2000, &[0x11, 0x22, 0x33, 0x44]).unwrap();

        let mut clocks = ClockTree::new();
        let mut sched = EventScheduler::new();
        let mut intc = NullInterruptController;
        let mut stop = false;
        let mut env = DispatchEnv {
            now_ps: 0,
            clocks: &mut clocks,
            scheduler: &mut sched,
            intc: &mut intc,
            stop_requested: &mut stop,
            dma_override: None,
        };

        assert_eq!(
            space.read(0x0000, AccessWidth::Word, &mut env).unwrap(),
            0x4433_2211
        );
        // Set bit 3 of 0x5000_0000 via bit-band alias
        space
            .write(0x5200_0000 + 3 * 4, AccessWidth::Word, 1, &mut env)
            .unwrap();
        assert_eq!(
            space
                .read(0x5000_0000, AccessWidth::Word, &mut env)
                .unwrap(),
            0x8
        );
        // Read bit 3 (set) and bit 2 (clear) via bit-band alias
        assert_eq!(
            space
                .read(0x5200_0000 + 3 * 4, AccessWidth::Word, &mut env)
                .unwrap(),
            1
        );
        assert_eq!(
            space
                .read(0x5200_0000 + 2 * 4, AccessWidth::Word, &mut env)
                .unwrap(),
            0
        );

        // Trigger DMA copy from 0x2000 to 0x2004
        space
            .write(0x5000_0000, AccessWidth::Word, 0xDEAD, &mut env)
            .unwrap();
        assert_eq!(
            space.read(0x2004, AccessWidth::Word, &mut env).unwrap(),
            0x4433_2211
        );
    }

    struct MockDmaMem {
        base: u64,
        data: Vec<u8>,
    }

    impl DmaMemory for MockDmaMem {
        fn read_bytes(&self, addr: u64, buf: &mut [u8]) -> Result<(), String> {
            let end = addr
                .checked_add(buf.len() as u64)
                .ok_or_else(|| "overflow".to_string())?;
            if addr < self.base || end > self.base + self.data.len() as u64 {
                return Err("out of bounds".to_string());
            }
            let off = (addr - self.base) as usize;
            buf.copy_from_slice(&self.data[off..off + buf.len()]);
            Ok(())
        }

        fn write_bytes(&mut self, addr: u64, data: &[u8]) -> Result<(), String> {
            let end = addr
                .checked_add(data.len() as u64)
                .ok_or_else(|| "overflow".to_string())?;
            if addr < self.base || end > self.base + self.data.len() as u64 {
                return Err("out of bounds".to_string());
            }
            let off = (addr - self.base) as usize;
            self.data[off..off + data.len()].copy_from_slice(data);
            Ok(())
        }
    }

    #[test]
    fn bitband_sram_uses_dma_override_and_falls_back_for_mmio() {
        let mut space = AddressSpace::new();
        space.add_segment(MemorySegment::new("sram", 0x2000_0000, 0x100, true, false));
        space.add_bitband(BitBandRegion {
            alias_start: 0x2200_0000,
            alias_end: 0x2400_0000,
            target_base: 0x2000_0000,
        });
        space.add_bitband(BitBandRegion {
            alias_start: 0x4200_0000,
            alias_end: 0x4400_0000,
            target_base: 0x4000_0000,
        });
        space.register_peripheral(0x4000_0000, 0x100, Box::new(EchoReg(0)));
        // Stale value in backing segments: 0x0000_0000
        space.load_bytes(0x2000_0000, &0u32.to_le_bytes()).unwrap();

        // Live value in mock DMA override (simulating FastMem): bit 5 set (0x20)
        let mut live = MockDmaMem {
            base: 0x2000_0000,
            data: vec![0u8; 0x100],
        };
        live.data[..4].copy_from_slice(&0x20u32.to_le_bytes());

        let mut clocks = ClockTree::new();
        let mut sched = EventScheduler::new();
        let mut intc = NullInterruptController;
        let mut stop = false;
        let mut env = DispatchEnv {
            now_ps: 0,
            clocks: &mut clocks,
            scheduler: &mut sched,
            intc: &mut intc,
            stop_requested: &mut stop,
            dma_override: Some(&mut live),
        };

        // Read bit 5 via SRAM bit-band: must observe live override (1), not stale backing (0).
        assert_eq!(
            space
                .read(0x2200_0000 + 5 * 4, AccessWidth::Word, &mut env)
                .unwrap(),
            1
        );
        // Set bit 2 and clear bit 5 via SRAM bit-band.
        space
            .write(0x2200_0000 + 2 * 4, AccessWidth::Word, 1, &mut env)
            .unwrap();
        space
            .write(0x2200_0000 + 5 * 4, AccessWidth::Word, 0, &mut env)
            .unwrap();

        // Verify peripheral bit-band falls back cleanly to MMIO when override fails.
        space
            .write(0x4200_0000 + 3 * 4, AccessWidth::Word, 1, &mut env)
            .unwrap();
        assert_eq!(
            space
                .read(0x4200_0000 + 3 * 4, AccessWidth::Word, &mut env)
                .unwrap(),
            1
        );

        let mut live_word = [0u8; 4];
        live_word.copy_from_slice(&live.data[..4]);
        assert_eq!(u32::from_le_bytes(live_word), 0x04);
        // Backing segment stays stale because bit-band routed through dma_override.
        let mut stale_word = [0u8; 4];
        space.read_mem_bytes(0x2000_0000, &mut stale_word).unwrap();
        assert_eq!(u32::from_le_bytes(stale_word), 0x00);
    }
}
