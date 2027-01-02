#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering};
use esp32c3_fw::*;

static IRQ_CNT: AtomicU32 = AtomicU32::new(0);

#[unsafe(no_mangle)]
extern "C" fn rsemu_on_trap(mcause: u32) {
    let st = reg_read32(TIMG0_BASE + 0x78);
    if (st & 1) != 0 {
        let n = IRQ_CNT.fetch_add(1, Ordering::Relaxed) + 1;
        reg_write32(TIMG0_BASE + 0x7C, 1);
        reg_write32(TIMG0_BASE + 0x0C, 1);
        mailbox_write(1, n);
        mailbox_write(2, mcause);
        mailbox_write(3, reg_read32(TIMG0_BASE + 0x04));
        reg_write32(UART0_BASE + 0x00, (b'0' + (n % 10) as u8) as u32);
    } else {
        reg_write32(TIMG0_BASE + 0x7C, st);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn main() -> ! {
    for p in [UART0_BASE, TIMG0_BASE, INT_MATRIX_BASE] {
        let _ = reg_read32(p);
    }
    mailbox_write(0, 0x7100_9901);

    reg_write32(TIMG0_BASE + 0x18, 0); // LOADLO
    reg_write32(TIMG0_BASE + 0x1C, 0); // LOADHI
    reg_write32(TIMG0_BASE + 0x20, 1); // LOAD
    reg_write32(TIMG0_BASE + 0x10, 1000); // ALARMLO (1ms @ 1MHz)
    reg_write32(TIMG0_BASE + 0x14, 0); // ALARMHI
    reg_write32(TIMG0_BASE + 0x7C, 1); // INT_CLR

    install_direct_trap();
    int_matrix_route(INT_SRC_TIMG0_T0, 6, 4);
    reg_write32(TIMG0_BASE + 0x70, 1); // INT_ENA

    let cfg = (1u32 << 31) | (1u32 << 30) | (1u32 << 29) | (80u32 << 13) | (1u32 << 10);
    reg_write32(TIMG0_BASE + 0x00, cfg);
    csr_enable_mie();

    loop {
        wfi();
    }
}
