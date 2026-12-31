//! Shared Unicorn callback bridge and live DMA memory adapter.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;

use rsemu_core::{
    AccessWidth, AddressSpace, DispatchEnv, DmaMemory, RunContext, cycles_to_ps, ps_to_cycles,
};
use unicorn_engine::Unicorn;
use unicorn_engine::unicorn_const::{HookType, MemType, Prot, uc_error};

pub const UC_PAGE_SIZE: u64 = 0x1000;

/// Cached instruction count and optional `WFI` address for a translated basic block.
#[derive(Debug, Clone, Copy)]
pub struct BlockInfo {
    pub insns: u64,
    pub wfi_addr: Option<u64>,
}

/// User data stored inside a `Unicorn<'static, UcBridge>` instance during `run_budget`.
#[derive(Default)]
pub struct UcBridge {
    /// Raw pointer to active `RunContext`, valid only during `emu_start`.
    run_ctx: usize,
    pub mapped_pages: HashSet<u64>,
    pub block_cache: HashMap<u64, BlockInfo>,
    pub wfi_hooks: HashSet<u64>,
    pub hooks_installed_ranges: Vec<(u64, u64)>,
    pub suppress_rw_hooks: bool,
    pub insns_executed: u64,
    pub base_insns: u64,
    pub budget: u64,
    pub hit_wfi: bool,
    pub reenter_for_wfi: bool,
    pub stop_requested: bool,
    pub last_error: Option<String>,
}

/// Thin `DmaMemory` adapter reading/writing Unicorn's live mapped RAM pages via FFI.
///
/// Only valid on the calling thread for the duration of a single MMIO hook invocation.
struct UcDmaView {
    handle: *mut c_void,
}

// SAFETY: `UcDmaView` is strictly stack-local inside a synchronous Unicorn hook callback
// and never sent across threads or retained after `emu_start` returns.
unsafe impl Send for UcDmaView {}

impl DmaMemory for UcDmaView {
    fn read_bytes(&self, addr: u64, buf: &mut [u8]) -> Result<(), String> {
        if buf.is_empty() {
            return Ok(());
        }
        // SAFETY: `handle` is the live Unicorn engine pointer passed into the active hook,
        // and `buf` is a valid writable slice of length `buf.len()`.
        let err = unsafe {
            unicorn_engine_sys::uc_mem_read(
                self.handle as *mut _,
                addr,
                buf.as_mut_ptr() as *mut c_void,
                buf.len() as u64,
            )
        };
        if err == uc_error::OK {
            Ok(())
        } else {
            Err(format!(
                "unicorn DMA read failed @0x{addr:08x} ({}B): {err:?}",
                buf.len()
            ))
        }
    }

    fn write_bytes(&mut self, addr: u64, data: &[u8]) -> Result<(), String> {
        if data.is_empty() {
            return Ok(());
        }
        // SAFETY: `handle` is the live Unicorn engine pointer passed into the active hook,
        // and `data` is a valid readable slice of length `data.len()`.
        let err = unsafe {
            unicorn_engine_sys::uc_mem_write(
                self.handle as *mut _,
                addr,
                data.as_ptr() as *const c_void,
                data.len() as u64,
            )
        };
        if err == uc_error::OK {
            Ok(())
        } else {
            Err(format!(
                "unicorn DMA write failed @0x{addr:08x} ({}B): {err:?}",
                data.len()
            ))
        }
    }
}

/// RAII guard installing a `RunContext` pointer into `UcBridge` and clearing it on drop.
pub struct RunCtxGuard<'u> {
    uc: &'u mut Unicorn<'static, UcBridge>,
}

impl<'u> RunCtxGuard<'u> {
    /// Installs `ctx` for the duration of this guard.
    pub fn enter(uc: &'u mut Unicorn<'static, UcBridge>, ctx: &mut RunContext<'_>) -> Self {
        let ptr = ctx as *mut RunContext<'_> as *mut () as usize;
        uc.get_data_mut().run_ctx = ptr;
        Self { uc }
    }

    /// Borrows the underlying Unicorn engine mutably.
    pub fn uc(&mut self) -> &mut Unicorn<'static, UcBridge> {
        self.uc
    }
}

impl Drop for RunCtxGuard<'_> {
    fn drop(&mut self) {
        self.uc.get_data_mut().run_ctx = 0;
    }
}

/// Runs `f` with a live `&mut RunContext` inside a Unicorn hook callback.
///
/// # Safety
/// Caller must ensure this is only invoked while `RunCtxGuard` holds a live pointer
/// with matching lifetime on the call stack (i.e. inside `emu_start`).
pub unsafe fn with_run_ctx<R>(
    data: &UcBridge,
    f: impl FnOnce(&mut RunContext<'_>) -> R,
) -> Option<R> {
    if data.run_ctx == 0 {
        return None;
    }
    let ptr = data.run_ctx as *mut RunContext<'_>;
    // SAFETY: Guaranteed by `RunCtxGuard` which clears `run_ctx` before the referenced
    // `RunContext` is dropped.
    Some(f(unsafe { &mut *ptr }))
}

/// Aligns `addr` down to a Unicorn page boundary.
#[inline]
pub fn page_base(addr: u64) -> u64 {
    addr & !(UC_PAGE_SIZE - 1)
}

/// Aligns `size` up to a multiple of `UC_PAGE_SIZE`.
#[inline]
pub fn align_up_page(size: u64) -> u64 {
    (size.saturating_add(UC_PAGE_SIZE - 1)) & !(UC_PAGE_SIZE - 1)
}

/// Maps all RAM/ROM segments and RAM/ROM aliases from `address_space` into Unicorn.
pub fn map_address_space_memory(
    uc: &mut Unicorn<'static, UcBridge>,
    address_space: &AddressSpace,
) -> Result<(), String> {
    // Unmap previously mapped pages on reset so aliases and segments start clean.
    let old_pages: Vec<u64> = uc.get_data().mapped_pages.iter().copied().collect();
    for page in old_pages {
        let _ = uc.mem_unmap(page, UC_PAGE_SIZE);
    }
    let data = uc.get_data_mut();
    data.mapped_pages.clear();
    data.block_cache.clear();
    data.wfi_hooks.clear();

    for seg in address_space.segments() {
        if seg.is_empty() {
            continue;
        }
        let base = page_base(seg.base());
        let end = align_up_page(seg.end());
        let size = end.saturating_sub(base);
        let mut perms = Prot::READ;
        if seg.writable {
            perms |= Prot::WRITE;
        }
        if seg.executable {
            perms |= Prot::EXEC;
        }
        map_range_pages(uc, base, size, perms)?;
        uc.mem_write(seg.base(), &seg.data).map_err(|e| {
            format!(
                "uc mem_write segment '{}' @0x{:08x}: {e:?}",
                seg.name,
                seg.base()
            )
        })?;
    }

    for alias in address_space.aliases() {
        if alias.size == 0 {
            continue;
        }
        let base = page_base(alias.alias_start);
        let end = align_up_page(alias.alias_start.saturating_add(alias.size));
        let size = end.saturating_sub(base);
        // Copy only bytes backed by an actual segment at `target_start`.
        for seg in address_space.segments() {
            let target_end = alias.target_start.saturating_add(alias.size);
            let overlap_start = alias.target_start.max(seg.base());
            let overlap_end = target_end.min(seg.end());
            if overlap_start < overlap_end {
                let mut perms = Prot::READ;
                if seg.writable {
                    perms |= Prot::WRITE;
                }
                if seg.executable {
                    perms |= Prot::EXEC;
                }
                map_range_pages(uc, base, size, perms)?;
                let seg_off = (overlap_start - seg.base()) as usize;
                let len = (overlap_end - overlap_start) as usize;
                let alias_dst = alias.alias_start + (overlap_start - alias.target_start);
                uc.mem_write(alias_dst, &seg.data[seg_off..seg_off + len])
                    .map_err(|e| format!("uc mem_write alias @0x{alias_dst:08x}: {e:?}"))?;
            }
        }
    }

    Ok(())
}

/// Maps a contiguous page-aligned range, tracking each page in `UcBridge::mapped_pages`.
pub fn map_range_pages(
    uc: &mut Unicorn<'_, UcBridge>,
    base: u64,
    size: u64,
    perms: Prot,
) -> Result<(), String> {
    let mut addr = base;
    let end = base.saturating_add(size);
    while addr < end {
        if uc.get_data_mut().mapped_pages.insert(addr)
            && let Err(err) = uc.mem_map(addr, UC_PAGE_SIZE, perms)
            && err != uc_error::MAP
        {
            return Err(format!("uc mem_map failed @0x{addr:08x}: {err:?}"));
        }
        addr = addr.saturating_add(UC_PAGE_SIZE);
    }
    Ok(())
}

/// Ensures MMIO read/write hooks are installed for every range reported by `address_space`.
pub fn ensure_mmio_hooks(
    uc: &mut Unicorn<'static, UcBridge>,
    address_space: &AddressSpace,
) -> Result<(), String> {
    let ranges = address_space.mmio_hook_ranges();
    if uc.get_data().hooks_installed_ranges == ranges {
        return Ok(());
    }
    for &(start, end) in &ranges {
        let already = uc
            .get_data()
            .hooks_installed_ranges
            .iter()
            .any(|&(s, e)| start >= s && end <= e);
        if already {
            continue;
        }
        install_mmio_range_hooks(uc, start, end)?;
        uc.get_data_mut().hooks_installed_ranges.push((start, end));
    }
    Ok(())
}

fn install_mmio_range_hooks(
    uc: &mut Unicorn<'static, UcBridge>,
    start: u64,
    end: u64,
) -> Result<(), String> {
    uc.add_mem_hook(
        HookType::MEM_WRITE | HookType::MEM_WRITE_UNMAPPED,
        start,
        end,
        |uc, mem_type, addr, size, value| {
            if uc.get_data().suppress_rw_hooks {
                return true;
            }
            // On an unmapped MMIO page, map it and let Unicorn retry as `MemType::WRITE`
            // so the peripheral write side effect executes exactly once.
            if mem_type == MemType::WRITE_UNMAPPED {
                let page = page_base(addr);
                if let Err(err) = map_range_pages(uc, page, UC_PAGE_SIZE, Prot::READ | Prot::WRITE)
                {
                    uc.get_data_mut().last_error = Some(err);
                    let _ = uc.emu_stop();
                    return false;
                }
                return true;
            }
            let handle = uc.get_handle() as *mut c_void;
            let width = AccessWidth::from_bytes(size);
            let live_insns = uc
                .get_data()
                .base_insns
                .saturating_add(uc.get_data().insns_executed);
            let mut stop_now = false;
            let mut next_event_ps = None;
            let mut cpu_hz = 1u64;
            // SAFETY: Hook only executes inside `emu_start` guarded by `RunCtxGuard`.
            let res = unsafe {
                with_run_ctx(uc.get_data(), |ctx| {
                    cpu_hz = ctx.cpu_hz.max(1);
                    let live_now_ps = ctx.now_ps.saturating_add(cycles_to_ps(live_insns, cpu_hz));
                    let mut dma_view = UcDmaView { handle };
                    let mut env = DispatchEnv {
                        now_ps: live_now_ps,
                        clocks: ctx.clocks,
                        scheduler: ctx.scheduler,
                        intc: ctx.intc,
                        stop_requested: &mut stop_now,
                        dma_override: Some(&mut dma_view),
                    };
                    let wres = ctx.address_space.write(addr, width, value as u32, &mut env);
                    next_event_ps = ctx.scheduler.next_fire_time().map(|t| (t, ctx.now_ps));
                    wres
                })
            };
            match res {
                Some(Ok(())) => {
                    let data = uc.get_data_mut();
                    if let Some((ev_ps, start_ps)) = next_event_ps {
                        let target_total = ps_to_cycles(ev_ps.saturating_sub(start_ps), cpu_hz)
                            .max(live_insns.saturating_add(1));
                        let target_budget = target_total.saturating_sub(data.base_insns).max(1);
                        data.budget = data.budget.min(target_budget);
                    }
                    if stop_now {
                        // Do NOT call `emu_stop()` inside the memory hook: let the current
                        // store instruction retire so PC advances cleanly, then stop at the
                        // next basic-block entry.
                        data.stop_requested = true;
                        data.budget = data.insns_executed;
                    }
                    true
                }
                Some(Err(err)) => {
                    uc.get_data_mut().last_error = Some(err);
                    let _ = uc.emu_stop();
                    false
                }
                None => false,
            }
        },
    )
    .map_err(|e| format!("add MMIO write hook 0x{start:08x}..=0x{end:08x}: {e:?}"))?;

    uc.add_mem_hook(
        HookType::MEM_READ | HookType::MEM_READ_UNMAPPED,
        start,
        end,
        |uc, mem_type, addr, size, _value| {
            if uc.get_data().suppress_rw_hooks {
                return true;
            }
            // On an unmapped MMIO page, map it and let Unicorn retry as `MemType::READ`
            // so the peripheral read side effect executes exactly once.
            if mem_type == MemType::READ_UNMAPPED {
                let page = page_base(addr);
                if let Err(err) = map_range_pages(uc, page, UC_PAGE_SIZE, Prot::READ | Prot::WRITE)
                {
                    uc.get_data_mut().last_error = Some(err);
                    let _ = uc.emu_stop();
                    return false;
                }
                return true;
            }
            let handle = uc.get_handle() as *mut c_void;
            let width = AccessWidth::from_bytes(size);
            let live_insns = uc
                .get_data()
                .base_insns
                .saturating_add(uc.get_data().insns_executed);
            let mut stop_now = false;
            let mut next_event_ps = None;
            let mut cpu_hz = 1u64;
            // SAFETY: Hook only executes inside `emu_start` guarded by `RunCtxGuard`.
            let res = unsafe {
                with_run_ctx(uc.get_data(), |ctx| {
                    cpu_hz = ctx.cpu_hz.max(1);
                    let live_now_ps = ctx.now_ps.saturating_add(cycles_to_ps(live_insns, cpu_hz));
                    let mut dma_view = UcDmaView { handle };
                    let mut env = DispatchEnv {
                        now_ps: live_now_ps,
                        clocks: ctx.clocks,
                        scheduler: ctx.scheduler,
                        intc: ctx.intc,
                        stop_requested: &mut stop_now,
                        dma_override: Some(&mut dma_view),
                    };
                    let rres = ctx.address_space.read(addr, width, &mut env);
                    next_event_ps = ctx.scheduler.next_fire_time().map(|t| (t, ctx.now_ps));
                    rres
                })
            };
            match res {
                Some(Ok(val)) => {
                    let bytes = val.to_le_bytes();
                    let n = size.min(4);
                    uc.get_data_mut().suppress_rw_hooks = true;
                    let wres = uc.mem_write(addr, &bytes[..n]);
                    uc.get_data_mut().suppress_rw_hooks = false;
                    if let Err(err) = wres {
                        uc.get_data_mut().last_error =
                            Some(format!("uc mem_write in MMIO read @0x{addr:08x}: {err:?}"));
                        let _ = uc.emu_stop();
                        return false;
                    }
                    let data = uc.get_data_mut();
                    if let Some((ev_ps, start_ps)) = next_event_ps {
                        let target_total = ps_to_cycles(ev_ps.saturating_sub(start_ps), cpu_hz)
                            .max(live_insns.saturating_add(1));
                        let target_budget = target_total.saturating_sub(data.base_insns).max(1);
                        data.budget = data.budget.min(target_budget);
                    }
                    if stop_now {
                        data.stop_requested = true;
                        data.budget = data.insns_executed;
                    }
                    true
                }
                Some(Err(err)) => {
                    uc.get_data_mut().last_error = Some(err);
                    let _ = uc.emu_stop();
                    false
                }
                None => false,
            }
        },
    )
    .map_err(|e| format!("add MMIO read hook 0x{start:08x}..=0x{end:08x}: {e:?}"))?;

    Ok(())
}

/// Reads bytes directly from Unicorn's mapped memory.
pub fn uc_read_mem(uc: &Unicorn<'_, UcBridge>, addr: u64, buf: &mut [u8]) -> Result<(), String> {
    uc.mem_read(addr, buf)
        .map_err(|e| format!("uc mem_read @0x{addr:08x} ({}B): {e:?}", buf.len()))
}

/// Writes bytes directly into Unicorn's mapped memory (suppressing MMIO hooks).
pub fn uc_write_mem(uc: &mut Unicorn<'_, UcBridge>, addr: u64, data: &[u8]) -> Result<(), String> {
    uc.get_data_mut().suppress_rw_hooks = true;
    let res = uc.mem_write(addr, data);
    uc.get_data_mut().suppress_rw_hooks = false;
    res.map_err(|e| format!("uc mem_write @0x{addr:08x} ({}B): {e:?}", data.len()))
}
