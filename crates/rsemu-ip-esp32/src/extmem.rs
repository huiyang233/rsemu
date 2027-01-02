//! ESP32 External Memory / Cache Controller (`EXTMEM`) peripheral model.
//!
//! References:
//! - ESP32-C3 TRM Chapter 25 (`EXTMEM`, base `0x600C_4000`, `ICACHE_CTRL` @ `0x000`,
//!   `CACHE_STATE` @ `0x0B0`)
//! - ESP32-S3 TRM Chapter 22 (`EXTMEM`, base `0x600C_4000`, `DCACHE_CTRL` @ `0x000`,
//!   `ICACHE_CTRL` @ `0x098`, `CACHE_STATE` @ `0x130`)
//! - ESP32-C6 / ESP32-H2 SVD (`EXTMEM`, base `0x600C_8000`, `L1_ICACHE_CTRL` @ `0x000`,
//!   `L1_CACHE_CTRL` @ `0x004`, `CACHE_LOCK_CTRL` @ `0x088`, `CACHE_SYNC_CTRL` @ `0x098`)
//!
//! Modeled semantics:
//! - RW cache control, bus shutdown, VADDR window, power, and misc registers retain written bits
//!   with TRM reset values.
//! - Cache maintenance trigger operations (`LOCK`, `SYNC`, `PRELOAD`, `AUTOLOAD`) complete
//!   synchronously (trigger bits auto-clear, `*_DONE` RO bits read as `1`).
//! - `CACHE_STATE` (C3 `0x0B0`, S3 `0x130`) reports idle (`1` on C3; `0x0000_1001` on S3 so both
//!   `ICACHE_STATE[11:0]` and `DCACHE_STATE[23:12]` equal `1`).
//! - Full tag/data cache line storage and MSPI flash latency are not modeled; guest memory is
//!   accessed directly through `AddressSpace`.

use std::collections::HashMap;

use rsemu_core::{AccessWidth, MmioPeripheral, SimContext};

use crate::mspi::default_flash_image;
use crate::{extract_read, merge_write};

const MMU_TABLE_OFFSET: u64 = 0x1000;
const MMU_TABLE_SIZE: u64 = 0x0800;
const DROM_BASE: u64 = 0x3C00_0000;
const MMU_PAGE_SIZE: usize = 0x1_0000; // 64 KB
const MAX_DROM_PAGES: usize = 64; // 4 MB DROM window (0x3C00_0000..0x3C40_0000)

/// Hardware register layout variant for ESP32 `EXTMEM` / Cache controllers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtmemVariant {
    /// ESP32-C3 single-core ICache (`0x600C_4000`, `CACHE_STATE` @ `0x0B0`).
    C3,
    /// ESP32-S3 dual-core DCache + ICache (`0x600C_4000`, `CACHE_STATE` @ `0x130`).
    S3,
    /// ESP32-C6 / ESP32-H2 unified L1/L2 Cache (`0x600C_8000`).
    L1Cache,
}

impl ExtmemVariant {
    /// Parses a SoC JSON `variant` parameter string into an [`ExtmemVariant`].
    pub fn from_param(raw: &str) -> Result<Self, String> {
        match raw.to_ascii_lowercase().as_str() {
            "c3" | "esp32c3" => Ok(Self::C3),
            "s3" | "esp32s3" => Ok(Self::S3),
            "c6" | "h2" | "l1" | "l1cache" | "esp32c6" | "esp32h2" => Ok(Self::L1Cache),
            other => Err(format!("unknown ESP32 EXTMEM variant '{other}'")),
        }
    }
}

/// ESP32 `EXTMEM` / Cache controller MMIO peripheral (including Flash MMU table at `+0x1000`).
pub struct Esp32Extmem {
    name: String,
    variant: ExtmemVariant,
    regs: HashMap<u64, u32>,
    flash: Vec<u8>,
    unknown_reads: u32,
}

impl Esp32Extmem {
    /// Creates a new `EXTMEM` peripheral for the given hardware variant in its reset state.
    pub fn new(name: impl Into<String>, variant: ExtmemVariant) -> Self {
        let mut dev = Self {
            name: name.into(),
            variant,
            regs: HashMap::new(),
            flash: default_flash_image(),
            unknown_reads: 0,
        };
        match variant {
            ExtmemVariant::C3 => {
                for i in 0..128u64 {
                    dev.regs.insert(MMU_TABLE_OFFSET + i * 4, 0x0100);
                }
            }
            ExtmemVariant::S3 => {
                for i in 0..512u64 {
                    dev.regs.insert(MMU_TABLE_OFFSET + i * 4, 0x4000);
                }
            }
            ExtmemVariant::L1Cache => {}
        }
        dev.reset();
        dev
    }

    /// Maps a 64 KB Flash page into DROM when firmware writes a valid entry to `DR_REG_MMU_TABLE`
    /// (`0x600C_5000 + idx * 4`, offset `0x1000..0x1800` from `EXTMEM` base `0x600C_4000`).
    fn handle_mmu_table_write(&self, reg: u64, val: u32, ctx: &mut SimContext<'_>) {
        let (invalid_bit, page_mask) = match self.variant {
            ExtmemVariant::C3 => (0x0100u32, 0x00FFu32),
            ExtmemVariant::S3 => (0x4000u32, 0x3FFFu32),
            ExtmemVariant::L1Cache => return,
        };
        if (val & invalid_bit) != 0 {
            return;
        }
        let vpage = ((reg - MMU_TABLE_OFFSET) / 4) as usize;
        if vpage >= MAX_DROM_PAGES {
            return;
        }
        let ppage = (val & page_mask) as usize;
        let flash_off = ppage.saturating_mul(MMU_PAGE_SIZE);
        if flash_off >= self.flash.len() {
            return;
        }
        let end = (flash_off + MMU_PAGE_SIZE).min(self.flash.len());
        let vaddr = DROM_BASE + (vpage as u64) * (MMU_PAGE_SIZE as u64);
        let _ = ctx.dma_write_flash(vaddr, &self.flash[flash_off..end]);
    }

    /// Returns the configured [`ExtmemVariant`].
    pub fn variant(&self) -> ExtmemVariant {
        self.variant
    }

    fn read_only_value(&self, reg: u64) -> Option<u32> {
        match (self.variant, reg) {
            // ESP32-C3 TRM / esp32c3.svd: CACHE_STATE.ICACHE_STATE = 1 (idle)
            (ExtmemVariant::C3, 0x0B0) => Some(0x0000_0001),
            (ExtmemVariant::C3, 0x3FC) => Some(0x0200_7160),
            // ESP32-S3 TRM: ICACHE_STATE[11:0] = 1 (idle), DCACHE_STATE[23:12] = 1 (idle)
            (ExtmemVariant::S3, 0x130) => Some(0x0000_1001),
            (ExtmemVariant::S3, 0x3FC) => Some(0x0210_1040),
            _ => None,
        }
    }

    /// Applies synchronous completion semantics to `LOCK`/`SYNC`/`PRELOAD`/`AUTOLOAD` control
    /// registers: clears trigger bits and asserts the corresponding `*_DONE` RO bit.
    fn apply_control_semantics(&self, reg: u64, next: u32) -> u32 {
        match (self.variant, reg) {
            // C3 ICACHE_LOCK_CTRL: [1:0] lock/unlock ena (auto-clear), [2] lock_done (RO=1)
            (ExtmemVariant::C3, 0x01C) => (next & !0x3) | (1 << 2),
            // C3 ICACHE_SYNC_CTRL: [0] invalidate_ena (auto-clear), [1] sync_done (RO=1)
            (ExtmemVariant::C3, 0x028) => (next & !0x1) | (1 << 1),
            // C3 ICACHE_PRELOAD_CTRL: [0] preload_ena (auto-clear), [1] preload_done (RO=1)
            (ExtmemVariant::C3, 0x034) => (next & !0x1) | (1 << 1),
            // C3 ICACHE_AUTOLOAD_CTRL: [2] autoload_ena (RW), [3] autoload_done (RO=1)
            (ExtmemVariant::C3, 0x040) => next | (1 << 3),

            // S3 DCACHE_LOCK_CTRL: [1:0] ena (auto-clear), [2] lock_done (RO=1)
            (ExtmemVariant::S3, 0x038) => (next & !0x3) | (1 << 2),
            // S3 DCACHE_SYNC_CTRL: [2:0] ena (auto-clear), [3] sync_done (RO=1)
            (ExtmemVariant::S3, 0x044) => (next & !0x7) | (1 << 3),
            // S3 DCACHE_PRELOAD_CTRL: [0] ena (auto-clear), [1] preload_done (RO=1)
            (ExtmemVariant::S3, 0x050) => (next & !0x1) | (1 << 1),
            // S3 DCACHE_AUTOLOAD_CTRL: [2] ena (RW), [3] autoload_done (RO=1)
            (ExtmemVariant::S3, 0x05C) => next | (1 << 3),
            // S3 ICACHE_LOCK_CTRL: [1:0] ena (auto-clear), [2] lock_done (RO=1)
            (ExtmemVariant::S3, 0x0D0) => (next & !0x3) | (1 << 2),
            // S3 ICACHE_SYNC_CTRL: [0] ena (auto-clear), [1] sync_done (RO=1)
            (ExtmemVariant::S3, 0x0DC) => (next & !0x1) | (1 << 1),
            // S3 ICACHE_PRELOAD_CTRL: [0] ena (auto-clear), [1] preload_done (RO=1)
            (ExtmemVariant::S3, 0x0E8) => (next & !0x1) | (1 << 1),
            // S3 ICACHE_AUTOLOAD_CTRL: [2] ena (RW), [3] autoload_done (RO=1)
            (ExtmemVariant::S3, 0x0F4) => next | (1 << 3),

            // C6/H2 CACHE_LOCK_CTRL: [1:0] lock/unlock ena (auto-clear), [2] lock_done (RO=1)
            (ExtmemVariant::L1Cache, 0x088) => (next & !0x3) | (1 << 2),
            // C6/H2 CACHE_SYNC_CTRL: [3:0] sync ena (auto-clear), [4] sync_done (RO=1)
            (ExtmemVariant::L1Cache, 0x098) => (next & !0xF) | (1 << 4),
            // C6/H2 L1_ICACHE0..3 / L1_CACHE / L2_CACHE PRELOAD_CTRL: [0] ena, [1] done (RO=1)
            (ExtmemVariant::L1Cache, 0x0A8 | 0x0B4 | 0x0C0 | 0x0CC | 0x0D8 | 0x294) => {
                (next & !0x1) | (1 << 1)
            }
            // C6/H2 L1_ICACHE0..3 / L1_CACHE / L2_CACHE AUTOLOAD_CTRL: [0] ena, [1] done (RO=1)
            (ExtmemVariant::L1Cache, 0x0E4 | 0x0F8 | 0x10C | 0x120 | 0x134 | 0x2A0) => {
                next | (1 << 1)
            }

            // Write-only clear registers read back as 0.
            (ExtmemVariant::C3, 0x064 | 0x07C | 0x088) => 0,
            (ExtmemVariant::S3, 0x074 | 0x108 | 0x10C | 0x114) => 0,
            (ExtmemVariant::L1Cache, 0x228 | 0x374) => 0,
            _ => next,
        }
    }
}

impl MmioPeripheral for Esp32Extmem {
    fn name(&self) -> &str {
        &self.name
    }

    fn read(&mut self, offset: u64, width: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
        let reg = offset & !3;
        if let Some(ro) = self.read_only_value(reg) {
            return extract_read(ro, offset, width);
        }
        let word = match self.regs.get(&reg).copied() {
            Some(v) => v,
            None => {
                if self.unknown_reads < 8 {
                    self.unknown_reads += 1;
                    tracing::debug!(
                        periph = %self.name,
                        offset = format_args!("{reg:#x}"),
                        "read from uninitialized EXTMEM register; returning 0"
                    );
                }
                0
            }
        };
        extract_read(word, offset, width)
    }

    fn write(&mut self, offset: u64, width: AccessWidth, value: u32, ctx: &mut SimContext<'_>) {
        let reg = offset & !3;
        if self.read_only_value(reg).is_some() {
            return;
        }
        let cur = self.regs.get(&reg).copied().unwrap_or(0);
        let merged = merge_write(cur, offset, width, value);
        if (MMU_TABLE_OFFSET..MMU_TABLE_OFFSET + MMU_TABLE_SIZE).contains(&reg) {
            self.regs.insert(reg, merged);
            self.handle_mmu_table_write(reg, merged, ctx);
            return;
        }
        let next = self.apply_control_semantics(reg, merged);
        self.regs.insert(reg, next);
    }

    fn reset(&mut self) {
        // Preserve Flash MMU table entries (`>= MMU_TABLE_OFFSET`) seeded by the bootloader/loader.
        self.regs.retain(|&k, _| k >= MMU_TABLE_OFFSET);
        self.unknown_reads = 0;
        match self.variant {
            ExtmemVariant::C3 => {
                // esp32c3.svd reset defaults
                self.regs.insert(0x004, 0x0000_0003); // ICACHE_CTRL1 (shut ibus/dbus)
                self.regs.insert(0x008, 0x0000_0005); // ICACHE_TAG_POWER_CTRL
                self.regs.insert(0x01C, 0x0000_0004); // ICACHE_LOCK_CTRL (DONE=1)
                self.regs.insert(0x028, 0x0000_0002); // ICACHE_SYNC_CTRL (DONE=1)
                self.regs.insert(0x034, 0x0000_0002); // ICACHE_PRELOAD_CTRL (DONE=1)
                self.regs.insert(0x040, 0x0000_0008); // ICACHE_AUTOLOAD_CTRL (DONE=1)
                self.regs.insert(0x054, 0x4200_0000); // IBUS_TO_FLASH_START_VADDR
                self.regs.insert(0x058, 0x427F_FFFF); // IBUS_TO_FLASH_END_VADDR
                self.regs.insert(0x05C, 0x3C00_0000); // DBUS_TO_FLASH_START_VADDR
                self.regs.insert(0x060, 0x3C7F_FFFF); // DBUS_TO_FLASH_END_VADDR
                self.regs.insert(0x094, 0xFFFF_FFFF); // CORE0_DBUS_REJECT_VADDR
                self.regs.insert(0x09C, 0xFFFF_FFFF); // CORE0_IBUS_REJECT_VADDR
                self.regs.insert(0x0AC, 0x0000_0005); // CACHE_MMU_POWER_CTRL
                self.regs.insert(0x0B8, 0x0000_0007); // CACHE_ENCRYPT_DECRYPT_CLK_FORCE_ON
                self.regs.insert(0x0C8, 0x0000_0007); // CACHE_CONF_MISC
                self.regs.insert(0x0D0, 0x0000_0001); // ICACHE_ATOMIC_OPERATE_ENA
                self.regs.insert(0x0E0, 0x0000_0800); // IBUS_PMS_TBL_BOUNDARY1
                self.regs.insert(0x0E4, 0x0000_0800); // IBUS_PMS_TBL_BOUNDARY2
                self.regs.insert(0x0E8, 0x0000_00FF); // IBUS_PMS_TBL_ATTR
                self.regs.insert(0x0F4, 0x0000_0800); // DBUS_PMS_TBL_BOUNDARY1
                self.regs.insert(0x0F8, 0x0000_0800); // DBUS_PMS_TBL_BOUNDARY2
                self.regs.insert(0x0FC, 0x0000_000F); // DBUS_PMS_TBL_ATTR
                self.regs.insert(0x100, 0x0000_0001); // CLOCK_GATE
            }
            ExtmemVariant::S3 => {
                // ESP32-S3 TRM Chapter 22 reset defaults
                self.regs.insert(0x004, 0x0000_0003); // DCACHE_CTRL1
                self.regs.insert(0x008, 0x0000_0005); // DCACHE_TAG_POWER_CTRL
                self.regs.insert(0x038, 0x0000_0004); // DCACHE_LOCK_CTRL (DONE=1)
                self.regs.insert(0x044, 0x0000_0008); // DCACHE_SYNC_CTRL (DONE=1)
                self.regs.insert(0x050, 0x0000_0002); // DCACHE_PRELOAD_CTRL (DONE=1)
                self.regs.insert(0x05C, 0x0000_0008); // DCACHE_AUTOLOAD_CTRL (DONE=1)
                self.regs.insert(0x09C, 0x0000_0003); // ICACHE_CTRL1
                self.regs.insert(0x0A0, 0x0000_0005); // ICACHE_TAG_POWER_CTRL
                self.regs.insert(0x0D0, 0x0000_0004); // ICACHE_LOCK_CTRL (DONE=1)
                self.regs.insert(0x0DC, 0x0000_0002); // ICACHE_SYNC_CTRL (DONE=1)
                self.regs.insert(0x0E8, 0x0000_0002); // ICACHE_PRELOAD_CTRL (DONE=1)
                self.regs.insert(0x0F4, 0x0000_0008); // ICACHE_AUTOLOAD_CTRL (DONE=1)
                self.regs.insert(0x120, 0x0000_0005); // CACHE_MMU_POWER_CTRL
                self.regs.insert(0x138, 0x0000_0007); // CACHE_ENCRYPT_DECRYPT_CLK_FORCE_ON
                self.regs.insert(0x148, 0x0000_0007); // CACHE_CONF_MISC
                self.regs.insert(0x154, 0x0000_0001); // CLOCK_GATE
            }
            ExtmemVariant::L1Cache => {
                // esp32c6.svd EXTMEM reset defaults
                self.regs.insert(0x018, 0x0000_0020); // L1_CACHE_CACHESIZE_CONF
                self.regs.insert(0x01C, 0x0000_0004); // L1_CACHE_BLOCKSIZE_CONF
                self.regs.insert(0x024, 0x0005_5555); // L1_CACHE_TAG_MEM_POWER_CTRL
                self.regs.insert(0x028, 0x0005_5555); // L1_CACHE_DATA_MEM_POWER_CTRL
                self.regs.insert(0x030, 0x0003_3333); // L1_CACHE_DATA_MEM_ACS_CONF
                self.regs.insert(0x034, 0x0003_3333); // L1_CACHE_TAG_MEM_ACS_CONF
                self.regs.insert(0x044, 0x3FFF_3FFF); // L1_ICACHE0_PRELOCK_SCT_SIZE
                self.regs.insert(0x054, 0x3FFF_3FFF); // L1_ICACHE1_PRELOCK_SCT_SIZE
                self.regs.insert(0x064, 0x3FFF_3FFF); // L1_ICACHE2_PRELOCK_SCT_SIZE
                self.regs.insert(0x074, 0x3FFF_3FFF); // L1_ICACHE3_PRELOCK_SCT_SIZE
                self.regs.insert(0x084, 0x3FFF_3FFF); // L1_DCACHE_PRELOCK_SCT_SIZE
                self.regs.insert(0x088, 0x0000_0004); // CACHE_LOCK_CTRL (DONE=1)
                self.regs.insert(0x098, 0x0000_0010); // CACHE_SYNC_CTRL (DONE=1)
                self.regs.insert(0x09C, 0x0000_003F); // CACHE_SYNC_MAP
                for off in [0x0A8, 0x0B4, 0x0C0, 0x0CC, 0x0D8, 0x294] {
                    self.regs.insert(off, 0x0000_0002); // *_PRELOAD_CTRL (DONE=1)
                }
                for off in [0x0E4, 0x0F8, 0x10C, 0x120, 0x134, 0x2A0] {
                    self.regs.insert(off, 0x0000_0002); // *_AUTOLOAD_CTRL (DONE=1)
                }
                self.regs.insert(0x394, 0x0000_000F); // L2_CACHE_ACCESS_ATTR_CTRL
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsemu_core::{ClockTree, DmaMemory, EventScheduler, NullInterruptController, PeriphId};

    struct MockDrom {
        base: u64,
        buf: Vec<u8>,
    }

    impl DmaMemory for MockDrom {
        fn read_bytes(&self, addr: u64, out: &mut [u8]) -> Result<(), String> {
            let off = addr.checked_sub(self.base).ok_or("oob")? as usize;
            out.copy_from_slice(&self.buf[off..off + out.len()]);
            Ok(())
        }

        fn write_bytes(&mut self, _addr: u64, _data: &[u8]) -> Result<(), String> {
            Err("read-only".into())
        }

        fn write_flash_bytes(&mut self, addr: u64, data: &[u8]) -> Result<(), String> {
            let off = addr.checked_sub(self.base).ok_or("oob")? as usize;
            self.buf[off..off + data.len()].copy_from_slice(data);
            Ok(())
        }
    }

    #[test]
    fn extmem_mmu_table_write_maps_partition_table_page_into_drom() {
        let mut extmem = Esp32Extmem::new("EXTMEM", ExtmemVariant::S3);
        let mut clocks = ClockTree::new();
        let mut sched = EventScheduler::new();
        let mut intc = NullInterruptController;
        let mut stop = false;
        let mut drom = MockDrom {
            base: DROM_BASE,
            buf: vec![0u8; MMU_PAGE_SIZE * 2],
        };
        {
            let mut ctx = SimContext::new(
                0,
                &mut clocks,
                &mut sched,
                &mut intc,
                PeriphId(0),
                &mut stop,
                Some(&mut drom),
            );
            // Reset default for S3 MMU slot 1 is INVALID (0x4000).
            assert_eq!(
                extmem.read(MMU_TABLE_OFFSET + 4, AccessWidth::Word, &mut ctx),
                0x4000
            );
            // Map flash page 0 (containing partition table at +0x8000) to virtual DROM page 1.
            extmem.write(MMU_TABLE_OFFSET + 4, AccessWidth::Word, 0, &mut ctx);
            assert_eq!(
                extmem.read(MMU_TABLE_OFFSET + 4, AccessWidth::Word, &mut ctx),
                0
            );
        }
        // Partition table magic 0xAA 0x50 should now be present at DROM page 1 + 0x8000.
        let part_off = MMU_PAGE_SIZE + 0x8000;
        assert_eq!(&drom.buf[part_off..part_off + 2], &[0xAA, 0x50]);
    }
}
