#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering};
use esp32c3_fw::*;

static IRQ_CNT: AtomicU32 = AtomicU32::new(0);

#[unsafe(no_mangle)]
extern "C" fn rsemu_on_trap(mcause: u32) {
    let st = reg_read32(SYSTIMER_BASE + 0x70);
    if (st & 1) != 0 {
        let n = IRQ_CNT.fetch_add(1, Ordering::Relaxed) + 1;
        reg_write32(SYSTIMER_BASE + 0x6C, 1);
        let now = systimer_read_unit0() as u32;
        mailbox_write(1, n);
        mailbox_write(2, mcause);
        mailbox_write(3, now);
        reg_write32(UART0_BASE + 0x00, (b'0' + (n % 10) as u8) as u32);
    } else {
        reg_write32(SYSTIMER_BASE + 0x6C, st);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn main() -> ! {
    // Pre-read MMIO pages to bypass MEM_WRITE_UNMAPPED bug during probe.
    for p in [UART0_BASE, SYSTIMER_BASE, INT_MATRIX_BASE] {
        let _ = reg_read32(p);
    }
    mailbox_write(0, 0x5157_9901);

    install_direct_trap();
    // Route SYSTIMER TARGET0 (src 37) -> CPU line 5, pri 3, thresh 1.
    int_matrix_route(INT_SRC_SYSTIMER_TARGET0, 5, 3);
    reg_write32(SYSTIMER_BASE + 0x6C, 1);
    reg_write32(SYSTIMER_BASE + 0x34, (1 << 30) | 16_000); // 1ms periodic @ 16MHz
    reg_write32(SYSTIMER_BASE + 0x58, 1); // COMP0_LOAD
    reg_write32(SYSTIMER_BASE + 0x64, 1); // INT_ENA
    csr_enable_mie();

    loop {
        wfi();
    }
}
