//! STM32 PWR (Power Control) and FLASH interface IP blocks.
//!
//! References: RM0008 / RM0090 / RM0440 PWR & FLASH chapters.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rsemu_core::{AccessWidth, MmioPeripheral, SimContext};

use crate::{extract_read, merge_write};

const FLASH_REG_KEYR: u64 = 0x04;
const FLASH_REG_SR: u64 = 0x0C;
const FLASH_REG_CR: u64 = 0x10;
const FLASH_KEY1: u32 = 0x4567_0123;
const FLASH_KEY2: u32 = 0xCDEF_89AB;
const FLASH_CR_PG: u32 = 1 << 0;
const FLASH_CR_SER: u32 = 1 << 1;
const FLASH_CR_MER: u32 = 1 << 2;
const FLASH_CR_STRT: u32 = 1 << 16;
const FLASH_CR_LOCK: u32 = 1 << 31;
const FLASH_SR_EOP: u32 = 1 << 0;
/// Write-1-to-clear flags on STM32F4 `FLASH->SR` (RM0090 §3.9.5).
const FLASH_SR_RC_W1_MASK: u32 = 0x0000_01F3;

/// STM32 PWR peripheral keeping voltage-scaling and backup-regulator ready flags asserted.
#[derive(Debug)]
pub struct Stm32Pwr {
    name: String,
    csr_offset: u64,
    regs: HashMap<u64, u32>,
}

impl Stm32Pwr {
    /// Creates a new PWR block with `csr_offset` (typically `0x04` on F1/F4).
    pub fn new(name: impl Into<String>, csr_offset: u64) -> Self {
        let mut pwr = Self {
            name: name.into(),
            csr_offset,
            regs: HashMap::new(),
        };
        pwr.reset();
        pwr
    }
}

impl MmioPeripheral for Stm32Pwr {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let mut word = self.regs.get(&reg).copied().unwrap_or(0);
        if reg == self.csr_offset && self.csr_offset == 0x04 {
            word |= 1 << 14; // VOSRDY (F4 CSR)
            if (word & (1 << 9)) != 0 {
                word |= 1 << 3; // BRR asserted once BRE (bit 9) is enabled (RM0090 §5.4.2)
            }
        }
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, _ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        let cur = self.regs.get(&reg).copied().unwrap_or(0);
        let next = merge_write(cur, offset, width, value);
        self.regs.insert(reg, next);
    }

    fn reset(&mut self) {
        self.regs.clear();
        if self.csr_offset == 0x14 {
            // STM32G4 RM0440: CR1 resets to 0x200 (VOS=0b01 Range 1), CR5 resets to 0x100 (R1MODE=1).
            self.regs.insert(0x00, 0x0000_0200);
            self.regs.insert(0x80, 0x0000_0100);
        } else {
            self.regs.insert(self.csr_offset, 1 << 14);
        }
    }
}

/// STM32 FLASH interface controller supporting `KEYR` unlock, `SR` `rc_w1`, `CR.LOCK`,
/// and sector/mass erase + `CR.PG` hardware-gated NOR programming.
#[derive(Debug)]
pub struct Stm32Flash {
    name: String,
    regs: HashMap<u64, u32>,
    flash_base: u64,
    flash_size: usize,
    key_stage: u8,
    program_gate: Arc<AtomicBool>,
}

impl Stm32Flash {
    /// Creates a new FLASH controller block with an internal unattached program gate.
    pub fn new(name: impl Into<String>) -> Self {
        let mut f = Self {
            name: name.into(),
            regs: HashMap::new(),
            flash_base: 0x0800_0000,
            flash_size: 0x10_0000,
            key_stage: 0,
            program_gate: Arc::new(AtomicBool::new(false)),
        };
        f.reset();
        f
    }

    /// Attaches a shared Flash segment range and hardware `program_gate` for IAP writes.
    pub fn with_flash_gate(
        mut self,
        flash_base: u64,
        flash_size: usize,
        program_gate: Arc<AtomicBool>,
    ) -> Self {
        self.flash_base = flash_base;
        self.flash_size = flash_size;
        self.program_gate = program_gate;
        self.sync_gate();
        self
    }

    fn sync_gate(&self) {
        let cr = self
            .regs
            .get(&FLASH_REG_CR)
            .copied()
            .unwrap_or(FLASH_CR_LOCK);
        let enable = (cr & FLASH_CR_LOCK) == 0 && (cr & FLASH_CR_PG) != 0;
        self.program_gate.store(enable, Ordering::Relaxed);
    }

    /// Returns `(sector_addr, sector_len)` for STM32F4 sector index `snb` (RM0090 Table 5).
    fn f4_sector_bounds(&self, snb: u32) -> Option<(u64, usize)> {
        let (off, len): (u64, usize) = match snb {
            0..=3 => (u64::from(snb) * 0x4000, 0x4000),
            4 => (0x1_0000, 0x1_0000),
            5..=11 => (0x2_0000 + u64::from(snb - 5) * 0x2_0000, 0x2_0000),
            12..=15 => (0x10_0000 + u64::from(snb - 12) * 0x4000, 0x4000),
            16 => (0x11_0000, 0x1_0000),
            17..=23 => (0x12_0000 + u64::from(snb - 17) * 0x2_0000, 0x2_0000),
            _ => return None,
        };
        if off >= self.flash_size as u64 {
            return None;
        }
        let clamped = len.min(self.flash_size - off as usize);
        Some((self.flash_base.saturating_add(off), clamped))
    }
}

impl MmioPeripheral for Stm32Flash {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        let word = self.regs.get(&reg).copied().unwrap_or(0);
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        let cur = self.regs.get(&reg).copied().unwrap_or(0);
        let next = merge_write(cur, offset, width, value);
        match reg {
            FLASH_REG_KEYR => {
                if next == FLASH_KEY1 {
                    self.key_stage = 1;
                } else if next == FLASH_KEY2 && self.key_stage == 1 {
                    let cr = self
                        .regs
                        .get(&FLASH_REG_CR)
                        .copied()
                        .unwrap_or(FLASH_CR_LOCK);
                    self.regs.insert(FLASH_REG_CR, cr & !FLASH_CR_LOCK);
                    self.key_stage = 0;
                    self.sync_gate();
                } else {
                    self.key_stage = 0;
                }
            }
            FLASH_REG_SR => {
                // RM0090 §3.9.5: status and error flags are rc_w1 (write 1 to clear).
                let clr = merge_write(0, offset, width, value) & FLASH_SR_RC_W1_MASK;
                self.regs.insert(FLASH_REG_SR, cur & !clr);
            }
            FLASH_REG_CR => {
                // Once LOCK is set, only KEYR unlock sequence can clear it; writing LOCK=1 locks.
                let mut cr = if (cur & FLASH_CR_LOCK) != 0 {
                    cur | FLASH_CR_LOCK
                } else {
                    next
                };
                if (cr & FLASH_CR_LOCK) == 0 && (cr & FLASH_CR_STRT) != 0 {
                    if (cr & FLASH_CR_SER) != 0 {
                        let snb = (cr >> 3) & 0x1F;
                        if let Some((addr, len)) = self.f4_sector_bounds(snb) {
                            ctx.request_mem_fill(addr, len, 0xFF);
                        }
                    } else if (cr & FLASH_CR_MER) != 0 {
                        ctx.request_mem_fill(self.flash_base, self.flash_size, 0xFF);
                    }
                    cr &= !FLASH_CR_STRT;
                    let sr = self.regs.get(&FLASH_REG_SR).copied().unwrap_or(0);
                    self.regs.insert(FLASH_REG_SR, sr | FLASH_SR_EOP);
                }
                self.regs.insert(FLASH_REG_CR, cr);
                self.sync_gate();
            }
            _ => {
                self.regs.insert(reg, next);
            }
        }
    }

    fn reset(&mut self) {
        self.regs.clear();
        self.key_stage = 0;
        // RM0090 §3.9.7: FLASH_CR resets with LOCK (bit 31) set.
        self.regs.insert(FLASH_REG_CR, FLASH_CR_LOCK);
        self.program_gate.store(false, Ordering::Relaxed);
    }
}
