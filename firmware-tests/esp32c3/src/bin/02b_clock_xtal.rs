#![no_std]
#![no_main]

use esp32c3_fw::*;

#[unsafe(no_mangle)]
extern "C" fn rsemu_on_trap(_mcause: u32) {}

#[unsafe(no_mangle)]
pub extern "C" fn main() -> ! {
    // Switch to 40MHz XTAL (SOC_CLK_SEL=0, PRE_DIV_CNT=0).
    reg_write32(SYSTEM_BASE + 0x0058, 0);
    uart_puts("CLK=XTAL40\n");
    report_summary(1, 0);
    halt_wfi();
}
