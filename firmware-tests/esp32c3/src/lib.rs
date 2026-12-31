#![no_std]

use core::arch::{asm, global_asm};
use core::panic::PanicInfo;

// ESP32-C3 peripheral base addresses (ESP32-C3 TRM Chapter 3).
pub const UART0_BASE: usize = 0x6000_0000;
pub const GPIO_BASE: usize = 0x6000_4000;
pub const RTC_CNTL_BASE: usize = 0x6000_8000;
pub const EFUSE_BASE: usize = 0x6000_8800;
pub const I2C0_BASE: usize = 0x6001_3000;
pub const TIMG0_BASE: usize = 0x6001_F000;
pub const SYSTIMER_BASE: usize = 0x6002_3000;
pub const SPI2_BASE: usize = 0x6002_4000;
pub const SYSTEM_BASE: usize = 0x600C_0000;
pub const INT_MATRIX_BASE: usize = 0x600C_2000;

// Interrupt source numbers (ESP32-C3 TRM Table 8-1).
pub const INT_SRC_GPIO: usize = 16;
pub const INT_SRC_SPI2: usize = 19;
pub const INT_SRC_UART0: usize = 21;
pub const INT_SRC_I2C0: usize = 29;
pub const INT_SRC_TIMG0_T0: usize = 32;
pub const INT_SRC_SYSTIMER_TARGET0: usize = 37;

// Common watchdog write-protect key (ESP32-C3 TRM Chapters 11 & 12).
pub const WDT_WKEY: u32 = 0x50D8_3AA1;

// Mailbox address in DRAM for easy --dump-mem verification.
pub const MAILBOX_BASE: usize = 0x3FC8_F000;

// Startup: set stack pointer, zero .bss, jump to `main`.
// Note: .data is loaded directly into DRAM (VMA == LMA) by FirmwareLoader.
global_asm!(
    r#"
    .section .text.entry, "ax"
    .global _start
_start:
    la sp, __stack_top
    la t0, __bss_start
    la t1, __bss_end
1:
    bgeu t0, t1, 2f
    sw zero, 0(t0)
    addi t0, t0, 4
    j 1b
2:
    call main
3:
    wfi
    j 3b
    "#
);

// Direct-mode trap entry that saves caller-saved registers and calls `trap_handler`.
global_asm!(
    r#"
    .section .text.trap, "ax"
    .align 4
    .global _trap_entry
_trap_entry:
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
    call trap_handler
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
extern "C" fn __default_trap_handler(_mcause: u32) {}

// Weak alias in C-style? Provide a simple hook function pointer so binaries can override cleanly.
unsafe extern "C" {
    fn rsemu_on_trap(mcause: u32);
}

#[unsafe(no_mangle)]
pub extern "C" fn trap_handler(mcause: u32) {
    unsafe {
        rsemu_on_trap(mcause);
    }
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    uart_puts("PANIC!\n");
    loop {
        unsafe { asm!("wfi") };
    }
}

#[inline(always)]
pub fn reg_read32(addr: usize) -> u32 {
    unsafe { core::ptr::read_volatile(addr as *const u32) }
}

#[inline(always)]
pub fn reg_write32(addr: usize, val: u32) {
    unsafe { core::ptr::write_volatile(addr as *mut u32, val) }
}

#[inline(always)]
pub fn reg_read16(addr: usize) -> u16 {
    unsafe { core::ptr::read_volatile(addr as *const u16) }
}

#[inline(always)]
pub fn reg_write16(addr: usize, val: u16) {
    unsafe { core::ptr::write_volatile(addr as *mut u16, val) }
}

#[inline(always)]
pub fn reg_read8(addr: usize) -> u8 {
    unsafe { core::ptr::read_volatile(addr as *const u8) }
}

#[inline(always)]
pub fn reg_write8(addr: usize, val: u8) {
    unsafe { core::ptr::write_volatile(addr as *mut u8, val) }
}

#[inline(always)]
pub fn mailbox_write(index: usize, val: u32) {
    reg_write32(MAILBOX_BASE + index * 4, val);
}

#[inline(always)]
pub fn csr_write_mtvec(val: u32) {
    unsafe { asm!("csrw mtvec, {0}", in(reg) val) };
}

#[inline(always)]
pub fn csr_read_mtvec() -> u32 {
    let v: u32;
    unsafe { asm!("csrr {0}, mtvec", out(reg) v) };
    v
}

#[inline(always)]
pub fn csr_read_mstatus() -> u32 {
    let v: u32;
    unsafe { asm!("csrr {0}, mstatus", out(reg) v) };
    v
}

#[inline(always)]
pub fn csr_enable_mie() {
    unsafe { asm!("csrsi mstatus, 8") };
}

#[inline(always)]
pub fn csr_disable_mie() {
    unsafe { asm!("csrci mstatus, 8") };
}

#[inline(always)]
pub fn wfi() {
    unsafe { asm!("wfi") };
}

#[inline(always)]
pub fn halt_wfi() -> ! {
    loop {
        wfi();
    }
}

/// Writes one byte to UART0 FIFO and waits until TX_DONE is observed (polling).
pub fn uart_putc(b: u8) {
    // Clear previous TX_DONE first (INT_CLR bit 14).
    reg_write32(UART0_BASE + 0x10, 1 << 14);
    reg_write32(UART0_BASE + 0x00, b as u32);
    // Poll INT_RAW bit 14 (TX_DONE).
    let mut spins = 0u32;
    while (reg_read32(UART0_BASE + 0x04) & (1 << 14)) == 0 {
        spins += 1;
        if spins > 200_000 {
            break;
        }
    }
}

pub fn uart_puts(s: &str) {
    for b in s.bytes() {
        uart_putc(b);
    }
}

pub fn uart_put_hex32(val: u32) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    uart_puts("0x");
    for i in (0..8).rev() {
        let nib = ((val >> (i * 4)) & 0xF) as usize;
        uart_putc(HEX[nib]);
    }
}

pub fn uart_put_dec(mut val: u32) {
    if val == 0 {
        uart_putc(b'0');
        return;
    }
    let mut buf = [0u8; 10];
    let mut n = 0usize;
    while val > 0 {
        buf[n] = b'0' + (val % 10) as u8;
        val /= 10;
        n += 1;
    }
    while n > 0 {
        n -= 1;
        uart_putc(buf[n]);
    }
}

/// Reads the 52-bit SYSTIMER UNIT0 counter via UNIT0_OP latch.
pub fn systimer_read_unit0() -> u64 {
    reg_write32(SYSTIMER_BASE + 0x004, 1 << 30);
    let hi = reg_read32(SYSTIMER_BASE + 0x040) as u64;
    let lo = reg_read32(SYSTIMER_BASE + 0x044) as u64;
    (hi << 32) | lo
}

/// Configures Interrupt Matrix to map peripheral `src` to CPU line `cpu_line` (1..=31),
/// sets level-triggered, priority `pri` (1..=15), and enables the CPU line.
pub fn int_matrix_route(src: usize, cpu_line: u32, pri: u32) {
    reg_write32(INT_MATRIX_BASE + src * 4, cpu_line & 0x1F);
    // CPU_INT_PRI_1_REG is at 0x118 per ESP32-C3 TRM Table 8-2.
    reg_write32(INT_MATRIX_BASE + 0x114 + (cpu_line as usize) * 4, pri & 0xF);
    // Ensure threshold <= pri (THRESH_REG at 0x194).
    reg_write32(INT_MATRIX_BASE + 0x194, 1);
    let cur = reg_read32(INT_MATRIX_BASE + 0x104);
    reg_write32(INT_MATRIX_BASE + 0x104, cur | (1 << cpu_line));
}

/// Sets `mtvec` to `_trap_entry` (direct mode).
pub fn install_direct_trap() {
    unsafe extern "C" {
        fn _trap_entry();
    }
    csr_write_mtvec(_trap_entry as *const () as usize as u32);
}

pub fn check(label: &str, ok: bool, got: u32, expected: u32) -> bool {
    if ok {
        uart_puts("[PASS] ");
        uart_puts(label);
        uart_putc(b'\n');
    } else {
        uart_puts("[FAIL] ");
        uart_puts(label);
        uart_puts(" got=");
        uart_put_hex32(got);
        uart_puts(" exp=");
        uart_put_hex32(expected);
        uart_putc(b'\n');
    }
    ok
}

pub fn report_summary(passed: u32, failed: u32) {
    mailbox_write(0, 0xCAFE_BABE);
    mailbox_write(1, passed);
    mailbox_write(2, failed);
    uart_puts("SUMMARY passed=");
    uart_put_dec(passed);
    uart_puts(" failed=");
    uart_put_dec(failed);
    uart_putc(b'\n');
}
