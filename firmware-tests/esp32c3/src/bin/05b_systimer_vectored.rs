#![no_std]
#![no_main]

use core::arch::global_asm;
use core::sync::atomic::{AtomicU32, Ordering};
use esp32c3_fw::*;

const SYSTIMER_TARGET0_CONF: usize = SYSTIMER_BASE + 0x034;
const SYSTIMER_COMP0_LOAD: usize = SYSTIMER_BASE + 0x058;
const SYSTIMER_INT_ENA: usize = SYSTIMER_BASE + 0x064;
const SYSTIMER_INT_CLR: usize = SYSTIMER_BASE + 0x06C;

static VEC_COUNT: AtomicU32 = AtomicU32::new(0);

// Vectored mtvec table: 4-byte jump slots for lines 0..=31.
global_asm!(
    r#"
    .section .text.trap, "ax"
    .align 8
    .global _vec_table
_vec_table:
    .rept 5
    j _trap_entry
    .endr
    j _vec_line5
    .rept 26
    j _trap_entry
    .endr

_vec_line5:
    addi sp, sp, -64
    sw ra,  0(sp)
    sw t0,  4(sp)
    sw t1,  8(sp)
    sw t2, 12(sp)
    sw a0, 16(sp)
    sw a1, 20(sp)
    sw a2, 24(sp)
    sw a3, 28(sp)
    sw a4, 32(sp)
    sw a5, 36(sp)
    sw a6, 40(sp)
    sw a7, 44(sp)
    sw t3, 48(sp)
    sw t4, 52(sp)
    sw t5, 56(sp)
    sw t6, 60(sp)
    csrr a0, mcause
    call vec_line5_handler
    lw ra,  0(sp)
    lw t0,  4(sp)
    lw t1,  8(sp)
    lw t2, 12(sp)
    lw a0, 16(sp)
    lw a1, 20(sp)
    lw a2, 24(sp)
    lw a3, 28(sp)
    lw a4, 32(sp)
    lw a5, 36(sp)
    lw a6, 40(sp)
    lw a7, 44(sp)
    lw t3, 48(sp)
    lw t4, 52(sp)
    lw t5, 56(sp)
    lw t6, 60(sp)
    addi sp, sp, 64
    mret
    "#
);

#[unsafe(no_mangle)]
extern "C" fn rsemu_on_trap(_mcause: u32) {}

#[unsafe(no_mangle)]
extern "C" fn vec_line5_handler(mcause: u32) {
    let n = VEC_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    reg_write32(SYSTIMER_INT_CLR, 1);
    mailbox_write(1, n);
    mailbox_write(2, mcause);
    reg_write32(UART0_BASE + 0x00, (b'V' ) as u32);
}

#[unsafe(no_mangle)]
pub extern "C" fn main() -> ! {
    unsafe extern "C" {
        fn _vec_table();
    }
    mailbox_write(0, 0x5157_0002);
    // Vectored mode: mtvec = base | 1.
    let base = _vec_table as *const () as usize as u32;
    csr_write_mtvec((base & !3) | 1);
    mailbox_write(3, csr_read_mtvec());

    int_matrix_route(INT_SRC_SYSTIMER_TARGET0, 5, 3);
    reg_write32(SYSTIMER_INT_CLR, 1);
    reg_write32(SYSTIMER_TARGET0_CONF, (1 << 30) | 16_000);
    reg_write32(SYSTIMER_COMP0_LOAD, 1);
    reg_write32(SYSTIMER_INT_ENA, 1);
    csr_enable_mie();

    loop {
        wfi();
    }
}
