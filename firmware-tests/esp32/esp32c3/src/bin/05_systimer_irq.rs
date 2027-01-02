#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering};
use esp32c3_fw::*;

const SYSTIMER_TARGET0_CONF: usize = SYSTIMER_BASE + 0x034;
const SYSTIMER_COMP0_LOAD: usize = SYSTIMER_BASE + 0x058;
const SYSTIMER_INT_ENA: usize = SYSTIMER_BASE + 0x064;
const SYSTIMER_INT_RAW: usize = SYSTIMER_BASE + 0x068;
const SYSTIMER_INT_CLR: usize = SYSTIMER_BASE + 0x06C;
const SYSTIMER_INT_ST: usize = SYSTIMER_BASE + 0x070;

const PERIOD_1MS_TICKS: u32 = 16_000; // 16 MHz * 1 ms = 16000 ticks

static IRQ_COUNT: AtomicU32 = AtomicU32::new(0);
static LAST_MCAUSE: AtomicU32 = AtomicU32::new(0);
static LAST_TICK_LO: AtomicU32 = AtomicU32::new(0);

#[unsafe(no_mangle)]
extern "C" fn rsemu_on_trap(mcause: u32) {
    LAST_MCAUSE.store(mcause, Ordering::Relaxed);
    let st = reg_read32(SYSTIMER_INT_ST);
    if (st & 1) != 0 {
        let n = IRQ_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
        // Clear TARGET0 interrupt raw bit (W1C).
        reg_write32(SYSTIMER_INT_CLR, 1);
        let now = systimer_read_unit0() as u32;
        LAST_TICK_LO.store(now, Ordering::Relaxed);
        mailbox_write(1, n);
        mailbox_write(2, mcause);
        mailbox_write(3, now);
        // Non-blocking heartbeat byte on UART0 FIFO.
        reg_write32(UART0_BASE + 0x00, (b'0' + (n % 10) as u8) as u32);
    } else {
        reg_write32(SYSTIMER_INT_CLR, st);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn main() -> ! {
    mailbox_write(0, 0x5157_0001);

    // 1. Check ESP32-C3 Interrupt Matrix CPU_INT_PRI_1..31 register offsets (TRM Table 8-2):
    //    CPU_INT_PRI_1_REG = 0x0118, CPU_INT_PRI_31_REG = 0x0190, CPU_INT_THRESH_REG = 0x0194.
    let pri1_addr = INT_MATRIX_BASE + 0x0118;
    let pri2_addr = INT_MATRIX_BASE + 0x011C;
    let pri31_addr = INT_MATRIX_BASE + 0x0190;
    reg_write32(pri1_addr, 7);
    reg_write32(pri2_addr, 9);
    reg_write32(pri31_addr, 11);
    let pri1_rb = reg_read32(pri1_addr);
    let pri31_rb = reg_read32(pri31_addr);
    // Also check priority filtering with line 5 = pri 1, thresh = 2 (per TRM 0x114 + 5*4 = 0x128).
    mailbox_write(4, pri1_rb);
    mailbox_write(5, pri31_rb);

    // 2. Verify SYSTIMER UNIT0 counter advances (non-zero monotonic check).
    let u0_a = systimer_read_unit0() as u32;
    let mut dummy = 0u32;
    for i in 0..200u32 {
        dummy = dummy.wrapping_add(i);
    }
    core::hint::black_box(dummy);
    let u0_b = systimer_read_unit0() as u32;
    mailbox_write(6, u0_a);
    mailbox_write(7, u0_b);

    // 3. Configure Interrupt Matrix: SYSTIMER TARGET0 (source 37) -> CPU line 5, pri 3.
    install_direct_trap();
    int_matrix_route(INT_SRC_SYSTIMER_TARGET0, 5, 3);
    // Verify mapping readback and CPU_INT_ENABLE_REG readback.
    mailbox_write(8, reg_read32(INT_MATRIX_BASE + INT_SRC_SYSTIMER_TARGET0 * 4));
    mailbox_write(9, reg_read32(INT_MATRIX_BASE + 0x104));

    // 4. Configure SYSTIMER TARGET0 in periodic mode (bit 30) with 1 ms period (16000 @ 16MHz).
    reg_write32(SYSTIMER_INT_CLR, 1);
    reg_write32(SYSTIMER_TARGET0_CONF, (1 << 30) | PERIOD_1MS_TICKS);
    reg_write32(SYSTIMER_COMP0_LOAD, 1);
    reg_write32(SYSTIMER_INT_ENA, 1);

    // Enable Machine-mode global interrupts (mstatus.MIE = 1).
    csr_enable_mie();
    mailbox_write(10, csr_read_mstatus());

    // Enter WFI loop; runner should fast-forward virtual time across alarms for --run-ms 5.
    loop {
        wfi();
        let raw = reg_read32(SYSTIMER_INT_RAW);
        mailbox_write(11, raw);
    }
}
