#![no_std]
#![no_main]

use esp32c3_fw::*;

#[unsafe(no_mangle)]
extern "C" fn rsemu_on_trap(_mcause: u32) {}

#[unsafe(no_mangle)]
pub extern "C" fn main() -> ! {
    // Switch to 80MHz PLL (SOC_CLK_SEL=1, CPUPERIOD_SEL=0).
    reg_write32(SYSTEM_BASE + 0x0008, 0);
    reg_write32(SYSTEM_BASE + 0x0058, 1 << 10);
    uart_puts("CLK=PLL80\n");
    report_summary(1, 0);
    halt_wfi();
}
