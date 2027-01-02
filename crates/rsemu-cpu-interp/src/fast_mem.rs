//! Shared zero-`unsafe` 2-level 4 KB fast page table for pure-Rust CPU interpreters.
//!
//! Mirrors `AddressSpace` RAM/ROM segments and aliases with live shared backing storage,
//! tracks an epoch for self-modifying/RAM-copied code cache invalidation, and dispatches
//! MMIO / bit-band / fallback accesses with live `now_ps` and dynamic scheduler budget shrink.

use rsemu_core::{
    AccessWidth, AddressSpace, DispatchEnv, DmaMemory, RunContext, cycles_to_ps, ps_to_cycles,
};

const PAGE_SHIFT: u32 = 12;
const PAGE_SIZE: u32 = 1 << PAGE_SHIFT;
const PAGE_MASK: u32 = PAGE_SIZE - 1;
const L1_SHIFT: u32 = 22;
const L1_SIZE: usize = 1024;
const L2_SIZE: usize = 1024;
const L2_NONE: u16 = u16::MAX;

const FLAG_RAM: u16 = 1 << 0;
const FLAG_WRITABLE: u16 = 1 << 1;
const FLAG_EXECUTABLE: u16 = 1 << 2;

/// Single 4 KB page descriptor in the level-2 table.
#[derive(Debug, Clone, Copy, Default)]
struct PageEntry {
    seg_idx: u16,
    flags: u16,
    seg_off: u32,
}

impl PageEntry {
    #[inline(always)]
    fn is_ram(self) -> bool {
        (self.flags & FLAG_RAM) != 0
    }

    #[inline(always)]
    fn is_writable(self) -> bool {
        (self.flags & FLAG_WRITABLE) != 0
    }

    #[inline(always)]
    fn is_executable(self) -> bool {
        (self.flags & FLAG_EXECUTABLE) != 0
    }
}

/// Owned backing storage for a single contiguous RAM/ROM segment.
#[derive(Debug, Clone)]
pub struct RamSegment {
    pub base: u32,
    pub end: u32,
    pub writable: bool,
    pub executable: bool,
    pub data: Vec<u8>,
}

/// Outcome of a fast-path store into `FastMem`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FastStore {
    /// Wrote directly to a writable non-executable RAM page.
    Hit,
    /// Wrote directly to a writable executable RAM page (`code_write_epoch` bumped).
    HitCode,
    /// Cross-page, read-only, or MMIO address; caller must invoke `store_slow`.
    Slow,
}

/// 2-level 4 KB page-table memory backing for `InterpArmM` and `InterpRiscv32`.
pub struct FastMem {
    segments: Vec<RamSegment>,
    l1: Box<[u16; L1_SIZE]>,
    l2: Vec<[PageEntry; L2_SIZE]>,
    code_write_epoch: u64,
}

impl Default for FastMem {
    fn default() -> Self {
        Self::new()
    }
}

impl FastMem {
    /// Creates an empty `FastMem` with no mapped pages.
    pub fn new() -> Self {
        Self {
            segments: Vec::new(),
            l1: Box::new([L2_NONE; L1_SIZE]),
            l2: Vec::new(),
            code_write_epoch: 1,
        }
    }

    /// Monotonic counter incremented whenever a write hits an executable page or memory is reset.
    #[inline(always)]
    pub fn code_write_epoch(&self) -> u64 {
        self.code_write_epoch
    }

    /// Rebuilds segments and page tables from `address_space` and bumps `code_write_epoch`.
    pub fn reset_from(&mut self, address_space: &AddressSpace) {
        self.segments.clear();
        self.l1.fill(L2_NONE);
        self.l2.clear();
        self.code_write_epoch = self.code_write_epoch.wrapping_add(1);

        for seg in address_space.segments() {
            if seg.is_empty() || seg.base() > u64::from(u32::MAX) {
                continue;
            }
            let seg_idx = self.segments.len();
            if seg_idx >= usize::from(u16::MAX) {
                break;
            }
            let base = seg.base() as u32;
            let len = seg
                .data
                .len()
                .min((u64::from(u32::MAX) - seg.base() + 1) as usize);
            let end = base.saturating_add(len as u32);
            let mut flags = FLAG_RAM;
            if seg.writable {
                flags |= FLAG_WRITABLE;
            }
            if seg.executable {
                flags |= FLAG_EXECUTABLE;
            }
            self.segments.push(RamSegment {
                base,
                end,
                writable: seg.writable,
                executable: seg.executable,
                data: seg.data[..len].to_vec(),
            });

            let first_page = base >> PAGE_SHIFT;
            let last_page = end.saturating_sub(1) >> PAGE_SHIFT;
            let mut page = first_page;
            loop {
                let page_addr = page << PAGE_SHIFT;
                if page_addr >= base {
                    self.map_page(
                        page_addr,
                        PageEntry {
                            seg_idx: seg_idx as u16,
                            flags,
                            seg_off: page_addr - base,
                        },
                    );
                }
                if page == last_page {
                    break;
                }
                page = page.wrapping_add(1);
            }
        }

        // Map aliases directly onto the backing segment so reads/writes stay coherent.
        for alias in address_space.aliases() {
            if alias.size == 0
                || alias.alias_start > u64::from(u32::MAX)
                || alias.target_start > u64::from(u32::MAX)
            {
                continue;
            }
            let alias_start = alias.alias_start as u32;
            let target_start = alias.target_start as u32;
            let target_end =
                target_start.saturating_add(alias.size.min(u64::from(u32::MAX)) as u32);

            for seg_idx in 0..self.segments.len() {
                let seg = &self.segments[seg_idx];
                let overlap_start = target_start.max(seg.base);
                let overlap_end = target_end.min(seg.end);
                if overlap_start >= overlap_end {
                    continue;
                }
                let mut flags = FLAG_RAM;
                if seg.writable {
                    flags |= FLAG_WRITABLE;
                }
                if seg.executable {
                    flags |= FLAG_EXECUTABLE;
                }
                let seg_base = seg.base;
                let alias_overlap_start = alias_start.wrapping_add(overlap_start - target_start);
                let alias_overlap_end = alias_start.wrapping_add(overlap_end - target_start);

                let first_page = alias_overlap_start >> PAGE_SHIFT;
                let last_page = alias_overlap_end.saturating_sub(1) >> PAGE_SHIFT;
                let mut page = first_page;
                loop {
                    let page_addr = page << PAGE_SHIFT;
                    let off_in_alias = page_addr.saturating_sub(alias_start);
                    let target_page = target_start.wrapping_add(off_in_alias);
                    if target_page >= seg_base && page_addr >= alias_overlap_start {
                        self.map_page(
                            page_addr,
                            PageEntry {
                                seg_idx: seg_idx as u16,
                                flags,
                                seg_off: target_page - seg_base,
                            },
                        );
                    }
                    if page == last_page {
                        break;
                    }
                    page = page.wrapping_add(1);
                }
            }
        }
    }

    fn map_page(&mut self, addr: u32, entry: PageEntry) {
        let l1_idx = (addr >> L1_SHIFT) as usize;
        let l2_idx = if self.l1[l1_idx] == L2_NONE {
            let idx = self.l2.len();
            if idx >= usize::from(L2_NONE) {
                return;
            }
            self.l2.push([PageEntry::default(); L2_SIZE]);
            self.l1[l1_idx] = idx as u16;
            idx
        } else {
            usize::from(self.l1[l1_idx])
        };
        let p_idx = ((addr >> PAGE_SHIFT) as usize) & (L2_SIZE - 1);
        self.l2[l2_idx][p_idx] = entry;
    }

    #[inline(always)]
    fn lookup(&self, addr: u32) -> Option<PageEntry> {
        let l2_id = self.l1[(addr >> L1_SHIFT) as usize];
        if l2_id == L2_NONE {
            return None;
        }
        let entry = self.l2[usize::from(l2_id)][((addr >> PAGE_SHIFT) as usize) & (L2_SIZE - 1)];
        if entry.is_ram() { Some(entry) } else { None }
    }

    /// Reads an unsigned byte directly from RAM/ROM if mapped within a page.
    #[inline(always)]
    pub fn fast_load_u8(&self, addr: u32) -> Option<u32> {
        let entry = self.lookup(addr)?;
        let off = entry.seg_off.wrapping_add(addr & PAGE_MASK) as usize;
        let seg = self.segments.get(usize::from(entry.seg_idx))?;
        seg.data.get(off).map(|&b| u32::from(b))
    }

    /// Reads a little-endian unsigned 16-bit value if contained within a single RAM/ROM page.
    #[inline(always)]
    pub fn fast_load_u16(&self, addr: u32) -> Option<u32> {
        let in_page = addr & PAGE_MASK;
        if in_page > PAGE_SIZE - 2 {
            return None;
        }
        let entry = self.lookup(addr)?;
        let off = entry.seg_off.wrapping_add(in_page) as usize;
        let seg = self.segments.get(usize::from(entry.seg_idx))?;
        let slice = seg.data.get(off..off + 2)?;
        Some(u32::from(u16::from_le_bytes([slice[0], slice[1]])))
    }

    /// Reads a little-endian 32-bit value if contained within a single RAM/ROM page.
    #[inline(always)]
    pub fn fast_load_u32(&self, addr: u32) -> Option<u32> {
        let in_page = addr & PAGE_MASK;
        if in_page > PAGE_SIZE - 4 {
            return None;
        }
        let entry = self.lookup(addr)?;
        let off = entry.seg_off.wrapping_add(in_page) as usize;
        let seg = self.segments.get(usize::from(entry.seg_idx))?;
        let slice = seg.data.get(off..off + 4)?;
        Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    /// Fetches a 16-bit instruction halfword from RAM/ROM (handles sub-page boundaries via fallback).
    #[inline(always)]
    pub fn fetch_u16(&self, addr: u32) -> Option<u16> {
        if let Some(v) = self.fast_load_u16(addr) {
            return Some(v as u16);
        }
        let b0 = self.fast_load_u8(addr)? as u8;
        let b1 = self.fast_load_u8(addr.wrapping_add(1))? as u8;
        Some(u16::from_le_bytes([b0, b1]))
    }

    /// Fetches a 32-bit instruction word from RAM/ROM (safely crosses 4 KB page boundaries).
    #[inline(always)]
    pub fn fetch_u32(&self, addr: u32) -> Option<u32> {
        if let Some(v) = self.fast_load_u32(addr) {
            return Some(v);
        }
        let lo = self.fetch_u16(addr)?;
        let hi = self.fetch_u16(addr.wrapping_add(2))?;
        Some(u32::from(lo) | (u32::from(hi) << 16))
    }

    /// Stores a byte directly to writable RAM if mapped within a page.
    #[inline(always)]
    pub fn fast_store_u8(&mut self, addr: u32, val: u32) -> FastStore {
        let Some(entry) = self.lookup(addr) else {
            return FastStore::Slow;
        };
        if !entry.is_writable() {
            return FastStore::Slow;
        }
        let off = entry.seg_off.wrapping_add(addr & PAGE_MASK) as usize;
        let Some(seg) = self.segments.get_mut(usize::from(entry.seg_idx)) else {
            return FastStore::Slow;
        };
        let Some(slot) = seg.data.get_mut(off) else {
            return FastStore::Slow;
        };
        *slot = val as u8;
        if entry.is_executable() {
            self.code_write_epoch = self.code_write_epoch.wrapping_add(1);
            FastStore::HitCode
        } else {
            FastStore::Hit
        }
    }

    /// Stores a little-endian 16-bit value directly to writable RAM if contained in one page.
    #[inline(always)]
    pub fn fast_store_u16(&mut self, addr: u32, val: u32) -> FastStore {
        let in_page = addr & PAGE_MASK;
        if in_page > PAGE_SIZE - 2 {
            return FastStore::Slow;
        }
        let Some(entry) = self.lookup(addr) else {
            return FastStore::Slow;
        };
        if !entry.is_writable() {
            return FastStore::Slow;
        }
        let off = entry.seg_off.wrapping_add(in_page) as usize;
        let Some(seg) = self.segments.get_mut(usize::from(entry.seg_idx)) else {
            return FastStore::Slow;
        };
        let Some(slice) = seg.data.get_mut(off..off + 2) else {
            return FastStore::Slow;
        };
        slice.copy_from_slice(&(val as u16).to_le_bytes());
        if entry.is_executable() {
            self.code_write_epoch = self.code_write_epoch.wrapping_add(1);
            FastStore::HitCode
        } else {
            FastStore::Hit
        }
    }

    /// Stores a little-endian 32-bit value directly to writable RAM if contained in one page.
    #[inline(always)]
    pub fn fast_store_u32(&mut self, addr: u32, val: u32) -> FastStore {
        let in_page = addr & PAGE_MASK;
        if in_page > PAGE_SIZE - 4 {
            return FastStore::Slow;
        }
        let Some(entry) = self.lookup(addr) else {
            return FastStore::Slow;
        };
        if !entry.is_writable() {
            return FastStore::Slow;
        }
        let off = entry.seg_off.wrapping_add(in_page) as usize;
        let Some(seg) = self.segments.get_mut(usize::from(entry.seg_idx)) else {
            return FastStore::Slow;
        };
        let Some(slice) = seg.data.get_mut(off..off + 4) else {
            return FastStore::Slow;
        };
        slice.copy_from_slice(&val.to_le_bytes());
        if entry.is_executable() {
            self.code_write_epoch = self.code_write_epoch.wrapping_add(1);
            FastStore::HitCode
        } else {
            FastStore::Hit
        }
    }

    /// Reads arbitrary bytes from RAM/ROM pages (used by `CpuBackend::read_mem` and DMA).
    pub fn read_mem(&self, addr: u32, buf: &mut [u8]) -> Result<(), String> {
        let mut cur = addr;
        let mut pos = 0usize;
        while pos < buf.len() {
            let entry = self
                .lookup(cur)
                .ok_or_else(|| format!("interp read_mem unmapped @0x{cur:08x}"))?;
            let in_page = (cur & PAGE_MASK) as usize;
            let chunk = (buf.len() - pos).min(PAGE_SIZE as usize - in_page);
            let off = entry.seg_off as usize + in_page;
            let seg = self
                .segments
                .get(usize::from(entry.seg_idx))
                .ok_or_else(|| format!("interp read_mem bad segment @0x{cur:08x}"))?;
            let slice = seg
                .data
                .get(off..off + chunk)
                .ok_or_else(|| format!("interp read_mem out of bounds @0x{cur:08x}"))?;
            buf[pos..pos + chunk].copy_from_slice(slice);
            cur = cur.wrapping_add(chunk as u32);
            pos += chunk;
        }
        Ok(())
    }

    /// Writes arbitrary bytes into RAM pages (bumping `code_write_epoch` if executable).
    pub fn write_mem(&mut self, addr: u32, data: &[u8]) -> Result<(), String> {
        let mut cur = addr;
        let mut pos = 0usize;
        let mut touched_code = false;
        while pos < data.len() {
            let entry = self
                .lookup(cur)
                .ok_or_else(|| format!("interp write_mem unmapped @0x{cur:08x}"))?;
            if !entry.is_writable() {
                return Err(format!("interp write_mem read-only @0x{cur:08x}"));
            }
            let in_page = (cur & PAGE_MASK) as usize;
            let chunk = (data.len() - pos).min(PAGE_SIZE as usize - in_page);
            let off = entry.seg_off as usize + in_page;
            let seg = self
                .segments
                .get_mut(usize::from(entry.seg_idx))
                .ok_or_else(|| format!("interp write_mem bad segment @0x{cur:08x}"))?;
            let slice = seg
                .data
                .get_mut(off..off + chunk)
                .ok_or_else(|| format!("interp write_mem out of bounds @0x{cur:08x}"))?;
            slice.copy_from_slice(&data[pos..pos + chunk]);
            if entry.is_executable() {
                touched_code = true;
            }
            cur = cur.wrapping_add(chunk as u32);
            pos += chunk;
        }
        if touched_code {
            self.code_write_epoch = self.code_write_epoch.wrapping_add(1);
        }
        Ok(())
    }

    /// Reads a 32-bit word from RAM/ROM, safely handling page crossings.
    pub fn read_u32_ram(&self, addr: u32) -> Option<u32> {
        if let Some(v) = self.fast_load_u32(addr) {
            return Some(v);
        }
        let mut buf = [0u8; 4];
        self.read_mem(addr, &mut buf).ok()?;
        Some(u32::from_le_bytes(buf))
    }

    /// Writes a 32-bit word to writable RAM, safely handling page crossings.
    pub fn write_u32_ram(&mut self, addr: u32, val: u32) -> bool {
        match self.fast_store_u32(addr, val) {
            FastStore::Hit | FastStore::HitCode => true,
            FastStore::Slow => self.write_mem(addr, &val.to_le_bytes()).is_ok(),
        }
    }

    /// Slow-path load handling cross-page RAM/ROM reads and MMIO dispatch with live timing.
    pub fn load_slow(
        &mut self,
        addr: u32,
        width: AccessWidth,
        ctx: &mut RunContext<'_>,
        live_insns: u64,
        stop_requested: &mut bool,
        budget: &mut u64,
    ) -> Result<u32, String> {
        let len = width.byte_len();
        let mut tmp = [0u8; 4];
        if self.read_mem(addr, &mut tmp[..len]).is_ok() {
            return Ok(u32::from_le_bytes(tmp) & width.mask());
        }

        let cpu_hz = ctx.cpu_hz.max(1);
        let live_now_ps = ctx.now_ps.saturating_add(cycles_to_ps(live_insns, cpu_hz));
        let mut stop_now = false;
        let val = {
            let mut env = DispatchEnv {
                now_ps: live_now_ps,
                clocks: ctx.clocks,
                scheduler: ctx.scheduler,
                intc: ctx.intc,
                stop_requested: &mut stop_now,
                dma_override: Some(self),
            };
            ctx.address_space.read(u64::from(addr), width, &mut env)?
        };
        if let Some(ev_ps) = ctx.scheduler.next_fire_time() {
            let target_total = ps_to_cycles(ev_ps.saturating_sub(ctx.now_ps), cpu_hz)
                .max(live_insns.saturating_add(1));
            *budget = (*budget).min(target_total);
        }
        if stop_now {
            *stop_requested = true;
        }
        Ok(val & width.mask())
    }

    /// Slow-path store handling cross-page RAM writes and MMIO dispatch with live timing.
    #[allow(clippy::too_many_arguments)]
    pub fn store_slow(
        &mut self,
        addr: u32,
        width: AccessWidth,
        value: u32,
        ctx: &mut RunContext<'_>,
        live_insns: u64,
        stop_requested: &mut bool,
        budget: &mut u64,
    ) -> Result<(), String> {
        let len = width.byte_len();
        let bytes = value.to_le_bytes();
        if self.write_mem(addr, &bytes[..len]).is_ok() {
            return Ok(());
        }

        let cpu_hz = ctx.cpu_hz.max(1);
        let live_now_ps = ctx.now_ps.saturating_add(cycles_to_ps(live_insns, cpu_hz));
        let mut stop_now = false;
        {
            let mut env = DispatchEnv {
                now_ps: live_now_ps,
                clocks: ctx.clocks,
                scheduler: ctx.scheduler,
                intc: ctx.intc,
                stop_requested: &mut stop_now,
                dma_override: Some(self),
            };
            ctx.address_space
                .write(u64::from(addr), width, value & width.mask(), &mut env)?;
        }
        if let Some(ev_ps) = ctx.scheduler.next_fire_time() {
            let target_total = ps_to_cycles(ev_ps.saturating_sub(ctx.now_ps), cpu_hz)
                .max(live_insns.saturating_add(1));
            *budget = (*budget).min(target_total);
        }
        if stop_now {
            *stop_requested = true;
        }
        Ok(())
    }
}

impl DmaMemory for FastMem {
    fn read_bytes(&self, addr: u64, buf: &mut [u8]) -> Result<(), String> {
        let addr32 = u32::try_from(addr)
            .map_err(|_| format!("interp DMA read address out of 32-bit range: 0x{addr:x}"))?;
        self.read_mem(addr32, buf)
    }

    fn write_bytes(&mut self, addr: u64, data: &[u8]) -> Result<(), String> {
        let addr32 = u32::try_from(addr)
            .map_err(|_| format!("interp DMA write address out of 32-bit range: 0x{addr:x}"))?;
        self.write_mem(addr32, data)
    }

    fn write_flash_bytes(&mut self, addr: u64, data: &[u8]) -> Result<(), String> {
        let mut cur = u32::try_from(addr)
            .map_err(|_| format!("interp Flash write address out of 32-bit range: 0x{addr:x}"))?;
        let mut pos = 0usize;
        let mut touched_code = false;
        while pos < data.len() {
            let entry = self
                .lookup(cur)
                .ok_or_else(|| format!("interp Flash write unmapped @0x{cur:08x}"))?;
            let in_page = (cur & PAGE_MASK) as usize;
            let chunk = (data.len() - pos).min(PAGE_SIZE as usize - in_page);
            let off = entry.seg_off as usize + in_page;
            let seg = self
                .segments
                .get_mut(usize::from(entry.seg_idx))
                .ok_or_else(|| format!("interp Flash write bad segment @0x{cur:08x}"))?;
            let slice = seg
                .data
                .get_mut(off..off + chunk)
                .ok_or_else(|| format!("interp Flash write out of bounds @0x{cur:08x}"))?;
            slice.copy_from_slice(&data[pos..pos + chunk]);
            if entry.is_executable() {
                touched_code = true;
            }
            cur = cur.wrapping_add(chunk as u32);
            pos += chunk;
        }
        if touched_code {
            self.code_write_epoch = self.code_write_epoch.wrapping_add(1);
        }
        Ok(())
    }
}
