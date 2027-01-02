#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering};
use esp32c3_fw::*;

static CNT: AtomicU32 = AtomicU32::new(0);

#[unsafe(no_mangle)]
extern "C" fn rsemu_on_trap(_mcause: u32) {
    let n = CNT.fetch_add(1, Ordering::Relaxed) + 1;
    reg_write32(SYSTIMER_BASE + 0x6C, 1);
    mailbox_write(1, n);
}

#[unsafe(no_mangle)]
pub extern "C" fn main() -> ! {
    for p in [UART0_BASE, SYSTIMER_BASE, INT_MATRIX_BASE] {
        let _ = reg_read32(p);
    }
    mailbox_write(0, 0x1A70_9901);

    install_direct_trap();
    // Map SYSTIMER TARGET0 (src 37) -> CPU line 5.
    // Set CPU_INT_PRI_5_REG (TRM offset 0x114 + 5*4 = 0x128) = 5, THRESH (0x194) = 4.
    // On real ESP32-C3: 5 > 4 -> interrupt fires!
    // With int_matrix off-by-one bug: 0x128 sets line 6, line 5 stays default 1 < 4 -> NEVER fires!
    reg_write32(INT_MATRIX_BASE + INT_SRC_SYSTIMER_TARGET0 * 4, 5);
    reg_write32(INT_MATRIX_BASE + 0x128, 5); // CPU_INT_PRI_5_REG
    reg_write32(INT_MATRIX_BASE + 0x194, 4); // CPU_INT_THRESH_REG
    reg_write32(INT_MATRIX_BASE + 0x104, 1 << 5);

    reg_write32(SYSTIMER_BASE + 0x6C, 1);
    reg_write32(SYSTIMER_BASE + 0x34, (1 << 30) | 16_000);
    reg_write32(SYSTIMER_BASE + 0x58, 1);
    reg_write32(SYSTIMER_BASE + 0x64, 1);
    csr_enable_mie();

    loop {
        wfi();
    }
}
