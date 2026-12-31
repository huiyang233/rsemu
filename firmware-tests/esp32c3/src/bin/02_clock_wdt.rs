#![no_std]
#![no_main]

use esp32c3_fw::*;

const SYS_CPU_PER_CONF: usize = SYSTEM_BASE + 0x0008;
const SYS_SYSCLK_CONF: usize = SYSTEM_BASE + 0x0058;

const RTC_RESET_STATE: usize = RTC_CNTL_BASE + 0x0034;
const RTC_WDTCONFIG0: usize = RTC_CNTL_BASE + 0x0090;
const RTC_WDTCONFIG1: usize = RTC_CNTL_BASE + 0x0094;
const RTC_WDTWPROTECT: usize = RTC_CNTL_BASE + 0x00A8;

#[unsafe(no_mangle)]
extern "C" fn rsemu_on_trap(_mcause: u32) {}

#[unsafe(no_mangle)]
pub extern "C" fn main() -> ! {
    let mut pass = 0u32;
    let mut fail = 0u32;

    uart_puts("TEST:02_clock_wdt\n");

    // 1. Check reset value of SYSTEM_SYSCLK_CONF_REG (default XTAL = sel 0)
    let sysclk0 = reg_read32(SYS_SYSCLK_CONF);
    let sel0 = (sysclk0 >> 10) & 0x3;
    if check("sysclk_reset_xtal", sel0 == 0, sel0, 0) {
        pass += 1;
    } else {
        fail += 1;
    }

    // 2. Switch to PLL 80MHz (SOC_CLK_SEL=1, CPUPERIOD_SEL=0)
    reg_write32(SYS_CPU_PER_CONF, 0);
    reg_write32(SYS_SYSCLK_CONF, 1 << 10);
    let sysclk_pll = reg_read32(SYS_SYSCLK_CONF);
    let per_80 = reg_read32(SYS_CPU_PER_CONF);
    if check(
        "sysclk_pll_80mhz_regs",
        ((sysclk_pll >> 10) & 3) == 1 && (per_80 & 3) == 0,
        sysclk_pll,
        1 << 10,
    ) {
        pass += 1;
    } else {
        fail += 1;
    }

    // 3. Switch to XTAL 40MHz
    reg_write32(SYS_SYSCLK_CONF, 0);
    let sysclk_xtal = reg_read32(SYS_SYSCLK_CONF);
    if check("sysclk_back_xtal", ((sysclk_xtal >> 10) & 3) == 0, sysclk_xtal, 0) {
        pass += 1;
    } else {
        fail += 1;
    }

    // 4. Switch to PLL 160MHz (SOC_CLK_SEL=1, CPUPERIOD_SEL=1)
    reg_write32(SYS_CPU_PER_CONF, 1);
    reg_write32(SYS_SYSCLK_CONF, 1 << 10);
    let per_160 = reg_read32(SYS_CPU_PER_CONF);
    let sysclk_160 = reg_read32(SYS_SYSCLK_CONF);
    if check(
        "sysclk_pll_160mhz_regs",
        ((sysclk_160 >> 10) & 3) == 1 && (per_160 & 3) == 1,
        per_160,
        1,
    ) {
        pass += 1;
    } else {
        fail += 1;
    }

    // 5. RTC_CNTL power-on reset cause (1)
    let rst_state = reg_read32(RTC_RESET_STATE);
    if check("rtc_reset_cause_por", (rst_state & 0x3F) == 1, rst_state, 1) {
        pass += 1;
    } else {
        fail += 1;
    }

    // 6. RTC_CNTL WDT write-protect: write WITHOUT key must be ignored
    reg_write32(RTC_WDTWPROTECT, 0);
    let orig_cfg0 = reg_read32(RTC_WDTCONFIG0);
    reg_write32(RTC_WDTCONFIG0, 0x8000_1234);
    let after_locked = reg_read32(RTC_WDTCONFIG0);
    if check("rtc_wdt_locked_write_ignored", after_locked == orig_cfg0, after_locked, orig_cfg0) {
        pass += 1;
    } else {
        fail += 1;
    }

    // 7. Wrong key must remain locked
    reg_write32(RTC_WDTWPROTECT, 0xDEAD_BEEF);
    reg_write32(RTC_WDTCONFIG1, 0x0012_3456);
    let after_wrong = reg_read32(RTC_WDTCONFIG1);
    if check("rtc_wdt_wrong_key_ignored", after_wrong == 0, after_wrong, 0) {
        pass += 1;
    } else {
        fail += 1;
    }

    // 8. Unlock with WDT_WKEY (0x50D8_3AA1) and verify writes succeed
    reg_write32(RTC_WDTWPROTECT, WDT_WKEY);
    let key_rb = reg_read32(RTC_WDTWPROTECT);
    if check("rtc_wdt_key_readback", key_rb == WDT_WKEY, key_rb, WDT_WKEY) {
        pass += 1;
    } else {
        fail += 1;
    }
    reg_write32(RTC_WDTCONFIG0, 0x8000_5678);
    let after_unlock = reg_read32(RTC_WDTCONFIG0);
    if check("rtc_wdt_unlocked_write_ok", after_unlock == 0x8000_5678, after_unlock, 0x8000_5678) {
        pass += 1;
    } else {
        fail += 1;
    }

    // 9. Re-lock and verify writes ignored again
    reg_write32(RTC_WDTWPROTECT, 0);
    reg_write32(RTC_WDTCONFIG0, 0x1111_2222);
    let after_relock = reg_read32(RTC_WDTCONFIG0);
    if check("rtc_wdt_relock_write_ignored", after_relock == 0x8000_5678, after_relock, 0x8000_5678) {
        pass += 1;
    } else {
        fail += 1;
    }

    report_summary(pass, fail);
    halt_wfi();
}
