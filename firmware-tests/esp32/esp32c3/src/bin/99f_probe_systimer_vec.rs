#![no_std]
#![no_main]

use core::arch::global_asm;
use core::sync::atomic::{AtomicU32, Ordering};
use esp32c3_fw::*;

static VEC_CNT: AtomicU32 = AtomicU32::new(0);

global_asm!(
    r#"
    .section .text.trap, "ax"
    .align 8
    .global _pvec_table
_pvec_table:
    .rept 5
    j _trap_entry
    .endr
    j _pvec_line5
    .rept 26
    j _trap_entry
    .endr

_pvec_line5:
    addi sp, sp, -64
    sw ra, 0(sp)
    sw t0, 4(sp)
    sw t1, 8(sp)
    sw a0, 16(sp)
    sw a1, 20(sp)
    csrr a0, mcause
    call pvec_handler
    lw ra, 0(sp)
    lw t0, 4(sp)
    lw t1, 8(sp)
    lw a0, 16(sp)
    lw a1, 20(sp)
    addi sp, sp, 64
    mret
    "#
);

#[unsafe(no_mangle)]
extern "C" fn rsemu_on_trap(_mcause: u32) {}

#[unsafe(no_mangle)]
extern "C" fn pvec_handler(mcause: u32) {
    let n = VEC_CNT.fetch_add(1, Ordering::Relaxed) + 1;
    reg_write32(SYSTIMER_BASE + 0x6C, 1);
    mailbox_write(1, n);
    mailbox_write(2, mcause);
    reg_write32(UART0_BASE + 0x00, b'V' as u32);
}

#[unsafe(no_mangle)]
pub extern "C" fn main() -> ! {
    unsafe extern "C" {
        fn _pvec_table();
    }
    for p in [UART0_BASE, SYSTIMER_BASE, INT_MATRIX_BASE] {
        let _ = reg_read32(p);
    }
    mailbox_write(0, 0x5157_9902);
    csr_write_mtvec(((_pvec_table as *const () as usize as u32) & !3) | 1);
    int_matrix_route(INT_SRC_SYSTIMER_TARGET0, 5, 3);
    reg_write32(SYSTIMER_BASE + 0x6C, 1);
    reg_write32(SYSTIMER_BASE + 0x34, (1 << 30) | 16_000);
    reg_write32(SYSTIMER_BASE + 0x58, 1);
    reg_write32(SYSTIMER_BASE + 0x64, 1);
    csr_enable_mie();
    loop {
        wfi();
    }
}
