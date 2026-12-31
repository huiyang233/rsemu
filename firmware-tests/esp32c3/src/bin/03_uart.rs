#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering};
use esp32c3_fw::*;

const UART_FIFO: usize = UART0_BASE + 0x00;
const UART_INT_RAW: usize = UART0_BASE + 0x04;
const UART_INT_ST: usize = UART0_BASE + 0x08;
const UART_INT_ENA: usize = UART0_BASE + 0x0C;
const UART_INT_CLR: usize = UART0_BASE + 0x10;
const UART_CLKDIV: usize = UART0_BASE + 0x14;
const UART_STATUS: usize = UART0_BASE + 0x1C;

const INT_RXFIFO_FULL: u32 = 1 << 0;
const INT_TXFIFO_EMPTY: u32 = 1 << 1;
const INT_TX_DONE: u32 = 1 << 14;

static TX_IRQ_COUNT: AtomicU32 = AtomicU32::new(0);
static LAST_MCAUSE: AtomicU32 = AtomicU32::new(0);

#[unsafe(no_mangle)]
extern "C" fn rsemu_on_trap(mcause: u32) {
    LAST_MCAUSE.store(mcause, Ordering::Relaxed);
    let st = reg_read32(UART_INT_ST);
    if (st & INT_TX_DONE) != 0 {
        TX_IRQ_COUNT.fetch_add(1, Ordering::Relaxed);
        reg_write32(UART_INT_CLR, INT_TX_DONE | INT_TXFIFO_EMPTY);
        // Disable TX interrupts so level-triggered line deasserts cleanly.
        reg_write32(UART_INT_ENA, 0);
    } else {
        reg_write32(UART_INT_CLR, st);
        reg_write32(UART_INT_ENA, 0);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn main() -> ! {
    let mut pass = 0u32;
    let mut fail = 0u32;

    // Explicit 115200 baud @ 80MHz APB: 80_000_000 / 115200 = 694 = 0x2B6.
    reg_write32(UART_CLKDIV, 694);
    let clkdiv_rb = reg_read32(UART_CLKDIV);

    // 1. Polling TX timing check: immediately after writing FIFO, TX_DONE must be 0 and TXFIFO_CNT > 0.
    reg_write32(UART_INT_CLR, INT_TX_DONE | INT_TXFIFO_EMPTY);
    let t0 = systimer_read_unit0();
    reg_write32(UART_FIFO, b'A' as u32);
    let raw_imm = reg_read32(UART_INT_RAW);
    let status_imm = reg_read32(UART_STATUS);
    let tx_done_imm = (raw_imm & INT_TX_DONE) != 0;
    let txfifo_cnt_imm = (status_imm >> 16) & 0x3FF;

    // Wait for TX_DONE.
    let mut polls = 0u32;
    while (reg_read32(UART_INT_RAW) & INT_TX_DONE) == 0 {
        polls += 1;
        if polls > 100_000 {
            break;
        }
    }
    let t1 = systimer_read_unit0();
    let elapsed_ticks = (t1.wrapping_sub(t0)) as u32; // @ 16MHz; 115200 10-bit frame ~ 86.8us = ~1389 ticks
    let status_done = reg_read32(UART_STATUS);
    let txfifo_cnt_done = (status_done >> 16) & 0x3FF;

    uart_puts("\nTEST:03_uart\n");

    if check("uart_clkdiv_rb", clkdiv_rb == 694, clkdiv_rb, 694) {
        pass += 1;
    } else {
        fail += 1;
    }
    if check("uart_tx_not_done_imm", !tx_done_imm, raw_imm, 0) {
        pass += 1;
    } else {
        fail += 1;
    }
    if check("uart_txfifo_cnt_imm_nz", txfifo_cnt_imm > 0, txfifo_cnt_imm, 1) {
        pass += 1;
    } else {
        fail += 1;
    }
    if check("uart_tx_done_after_wait", polls > 0 && txfifo_cnt_done == 0, txfifo_cnt_done, 0) {
        pass += 1;
    } else {
        fail += 1;
    }
    // Check elapsed ticks is roughly 10-bit frame @ 115200 (~87us = ~1389 ticks @16MHz; allow wide [700, 5000])
    uart_puts("uart_frame_ticks_16mhz=");
    uart_put_dec(elapsed_ticks);
    uart_putc(b'\n');
    if check(
        "uart_tx_baud_timing",
        elapsed_ticks >= 700 && elapsed_ticks <= 5000,
        elapsed_ticks,
        1389,
    ) {
        pass += 1;
    } else {
        fail += 1;
    }

    // 2. RX echo check (expects --uart-rx "Hi!")
    let mut rx_buf = [0u8; 8];
    let mut rx_len = 0usize;
    while rx_len < rx_buf.len() {
        let st = reg_read32(UART_STATUS);
        let cnt = st & 0x3FF;
        if cnt == 0 {
            break;
        }
        rx_buf[rx_len] = (reg_read32(UART_FIFO) & 0xFF) as u8;
        rx_len += 1;
    }
    uart_puts("RX_ECHO:");
    for &b in &rx_buf[..rx_len] {
        uart_putc(b);
    }
    uart_putc(b'\n');
    let rx_raw_after = reg_read32(UART_INT_RAW);
    if check(
        "uart_rx_received",
        rx_len >= 3 && &rx_buf[..3] == b"Hi!",
        rx_len as u32,
        3,
    ) {
        pass += 1;
    } else {
        fail += 1;
    }
    if check(
        "uart_rx_raw_cleared",
        (rx_raw_after & INT_RXFIFO_FULL) == 0,
        rx_raw_after & INT_RXFIFO_FULL,
        0,
    ) {
        pass += 1;
    } else {
        fail += 1;
    }

    // 3. Interrupt-driven TX send using Interrupt Matrix src 21 -> CPU line 4 + WFI.
    install_direct_trap();
    int_matrix_route(INT_SRC_UART0, 4, 3);
    reg_write32(UART_INT_CLR, INT_TX_DONE | INT_TXFIFO_EMPTY);
    TX_IRQ_COUNT.store(0, Ordering::Relaxed);
    reg_write32(UART_INT_ENA, INT_TX_DONE);
    csr_enable_mie();

    reg_write32(UART_FIFO, b'Z' as u32);
    wfi();

    csr_disable_mie();
    let irq_cnt = TX_IRQ_COUNT.load(Ordering::Relaxed);
    let mcause = LAST_MCAUSE.load(Ordering::Relaxed);
    uart_puts("\n");
    if check("uart_tx_irq_fired", irq_cnt == 1, irq_cnt, 1) {
        pass += 1;
    } else {
        fail += 1;
    }
    if check("uart_tx_irq_mcause", mcause == (0x8000_0000 | 4), mcause, 0x8000_0004) {
        pass += 1;
    } else {
        fail += 1;
    }

    mailbox_write(3, elapsed_ticks);
    mailbox_write(4, irq_cnt);
    mailbox_write(5, mcause);
    report_summary(pass, fail);
    halt_wfi();
}
