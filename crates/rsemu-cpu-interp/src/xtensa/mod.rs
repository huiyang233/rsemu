//! Pure-Rust Xtensa LX6 / LX7 (`ESP32`, `ESP32-S2`, `ESP32-S3`) interpreter backend.

mod decode;
mod exec;
mod exec_ops;
mod fpu;
mod regs;
mod window;

use std::sync::{Arc, Mutex};

use rsemu_core::{AddressSpace, CpuBackend, RunContext, StepOutcome};

use crate::fast_mem::FastMem;

use self::exec::ExecEngine;

/// Memory backing for `InterpXtensa`: private for single-core, shared coherent `FastMem` for SMP.
pub(crate) enum MemBacking {
    Owned(FastMem),
    Shared(Arc<Mutex<FastMem>>),
}

/// Supported Xtensa processor core profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XtensaProfile {
    /// ESP32 (Xtensa LX6).
    Lx6,
    /// ESP32-S2 / ESP32-S3 (Xtensa LX7).
    Lx7,
}

impl XtensaProfile {
    /// Returns the human-readable profile name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Lx6 => "Xtensa-LX6",
            Self::Lx7 => "Xtensa-LX7",
        }
    }

    /// Default `PRID` special register value for this profile.
    pub const fn prid(self) -> u32 {
        match self {
            Self::Lx6 => 0x0000_CDCD,
            Self::Lx7 => 0x0000_CDCE,
        }
    }
}

/// Pure-Rust Xtensa LX6/LX7 CPU backend implementing `CpuBackend`.
pub struct InterpXtensa {
    engine: ExecEngine,
    mem: MemBacking,
}

impl InterpXtensa {
    /// Creates a new pure-Rust Xtensa CPU backend for the given profile (core 0, owned memory).
    pub fn new(profile: XtensaProfile) -> Result<Self, String> {
        Ok(Self {
            engine: ExecEngine::new(profile, 0),
            mem: MemBacking::Owned(FastMem::new()),
        })
    }

    /// Creates a new Xtensa CPU backend bound to a shared `FastMem` and explicit `core_id`.
    pub fn new_with_shared_mem(
        profile: XtensaProfile,
        core_id: u32,
        shared: Arc<Mutex<FastMem>>,
    ) -> Result<Self, String> {
        Ok(Self {
            engine: ExecEngine::new(profile, core_id),
            mem: MemBacking::Shared(shared),
        })
    }

    /// Creates a coherent dual-core SMP pair `(PRO_CPU=0, APP_CPU=1)` sharing one `FastMem`.
    pub fn new_smp_pair(profile: XtensaProfile) -> Result<(Self, Self), String> {
        let shared = Arc::new(Mutex::new(FastMem::new()));
        let core0 = Self::new_with_shared_mem(profile, 0, shared.clone())?;
        let core1 = Self::new_with_shared_mem(profile, 1, shared)?;
        Ok((core0, core1))
    }

    /// Returns the configured Xtensa profile.
    pub fn profile(&self) -> XtensaProfile {
        self.engine.state.profile
    }

    /// Returns this core's hardware processor ID (`PRID`).
    pub fn core_id(&self) -> u32 {
        self.engine.state.core_id
    }

    /// Reads an Xtensa special register (`RSR`) by register number (for tests/debugging).
    pub fn read_sr(&self, sr: u8) -> u32 {
        self.engine.state.read_sr(sr)
    }

    /// Writes an Xtensa special register (`WSR`) by register number (for tests/debugging).
    pub fn write_sr(&mut self, sr: u8, val: u32) {
        self.engine.state.write_sr(sr, val);
    }

    /// Reads a single-precision FPU register `f0..f15`.
    pub fn read_fr(&self, idx: usize) -> Option<f32> {
        self.engine.state.fpu.fr.get(idx).copied()
    }

    /// Reads a boolean register `b0..b15`.
    pub fn read_br(&self, idx: u8) -> bool {
        self.engine.state.read_br(idx)
    }
}

impl CpuBackend for InterpXtensa {
    fn reset(&mut self, address_space: &AddressSpace, entry_addr: u64) -> Result<(), String> {
        match &mut self.mem {
            MemBacking::Owned(mem) => mem.reset_from(address_space),
            MemBacking::Shared(shared) => {
                if self.engine.state.core_id == 0 {
                    let mut guard = shared
                        .lock()
                        .map_err(|_| "Xtensa shared FastMem mutex poisoned".to_string())?;
                    guard.reset_from(address_space);
                }
            }
        }
        self.engine.reset(entry_addr as u32);
        Ok(())
    }

    fn run_budget(
        &mut self,
        max_insns: u64,
        ctx: &mut RunContext<'_>,
    ) -> Result<StepOutcome, String> {
        match &mut self.mem {
            MemBacking::Owned(mem) => self.engine.run_budget(mem, max_insns, ctx),
            MemBacking::Shared(shared) => {
                let mut guard = shared
                    .lock()
                    .map_err(|_| "Xtensa shared FastMem mutex poisoned".to_string())?;
                self.engine.run_budget(&mut guard, max_insns, ctx)
            }
        }
    }

    fn can_accept_exception(&self, priority: u8) -> bool {
        self.engine.state.can_accept_priority(priority)
    }

    fn deliver_exception(
        &mut self,
        exc_num: u32,
        ctx: &mut RunContext<'_>,
    ) -> Result<bool, String> {
        Ok(self.engine.deliver_interrupt(exc_num, ctx))
    }

    fn in_exception(&self) -> bool {
        self.engine.state.ps_excm() || !self.engine.active_irqs.is_empty()
    }

    fn pc(&self) -> u64 {
        u64::from(self.engine.state.pc)
    }

    fn sp(&self) -> u64 {
        u64::from(self.engine.state.win.read_a(1))
    }

    /// Reads an architectural register:
    /// - `0..=15`: logical `a0..a15`
    /// - `16`: `pc`
    /// - `17`: `PS`
    /// - `18`: `SAR`
    /// - `19`: `WINDOWBASE`
    /// - `20`: `WINDOWSTART`
    fn read_reg(&self, index: u32) -> Result<u64, String> {
        match index {
            0..=15 => Ok(u64::from(self.engine.state.win.read_a(index as u8))),
            16 => Ok(u64::from(self.engine.state.pc)),
            17 => Ok(u64::from(self.engine.state.ps)),
            18 => Ok(u64::from(self.engine.state.sar)),
            19 => Ok(u64::from(self.engine.state.win.windowbase)),
            20 => Ok(u64::from(self.engine.state.win.windowstart)),
            _ => Err(format!("invalid Xtensa register index: {index}")),
        }
    }

    /// Writes an architectural register using the same index mapping as `read_reg`.
    fn write_reg(&mut self, index: u32, value: u64) -> Result<(), String> {
        let v = value as u32;
        match index {
            0..=15 => {
                self.engine.state.win.write_a(index as u8, v);
                Ok(())
            }
            16 => {
                self.engine.state.pc = v;
                Ok(())
            }
            17 => {
                self.engine.state.ps = v;
                Ok(())
            }
            18 => {
                self.engine.state.sar = v & 0x3F;
                Ok(())
            }
            19 => {
                self.engine.state.win.windowbase = v & 0x0F;
                Ok(())
            }
            20 => {
                self.engine.state.win.windowstart = v & 0xFFFF;
                Ok(())
            }
            _ => Err(format!("invalid Xtensa register index: {index}")),
        }
    }

    fn read_mem(&self, addr: u64, buf: &mut [u8]) -> Result<(), String> {
        match &self.mem {
            MemBacking::Owned(mem) => mem.read_mem(addr as u32, buf),
            MemBacking::Shared(shared) => {
                let guard = shared
                    .lock()
                    .map_err(|_| "Xtensa shared FastMem mutex poisoned".to_string())?;
                guard.read_mem(addr as u32, buf)
            }
        }
    }

    fn write_mem(&mut self, addr: u64, data: &[u8]) -> Result<(), String> {
        match &mut self.mem {
            MemBacking::Owned(mem) => mem.write_mem(addr as u32, data),
            MemBacking::Shared(shared) => {
                let mut guard = shared
                    .lock()
                    .map_err(|_| "Xtensa shared FastMem mutex poisoned".to_string())?;
                guard.write_mem(addr as u32, data)
            }
        }
    }
}
