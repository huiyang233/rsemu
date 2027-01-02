#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering};
use esp32c3_fw::*;

static UART_TX_IRQ_CNT: AtomicU32 = AtomicU32::new(0);
static UART_TX_MCAUSE: AtomicU32 = AtomicU32::new(0);

#[unsafe(no_mangle)]
extern "C" fn rsemu_on_trap(mcause: u32) {
    UART_TX_MCAUSE.store(mcause, Ordering::Relaxed);
    let st = reg_read32(UART0_BASE + 0x08);
    UART_TX_IRQ_CNT.fetch_add(1, Ordering::Relaxed);
    reg_write32(UART0_BASE + 0x10, st | (1 << 14) | (1 << 1));
    reg_write32(UART0_BASE + 0x0C, 0);
}

#[unsafe(no_mangle)]
pub extern "C" fn main() -> ! {
    // Pre-read safe non-FIFO register offsets (+0x14 / +0x20 / +0x04) to bypass MEM_WRITE_UNMAPPED.
    for addr in [
        UART0_BASE + 0x14,
        GPIO_BASE + 0x20,
        RTC_CNTL_BASE + 0x34,
        TIMG0_BASE + 0x00,
        SYSTIMER_BASE + 0x00,
        SPI2_BASE + 0x0C,
        SYSTEM_BASE + 0x58,
        INT_MATRIX_BASE + 0x104,
    ] {
        let _ = reg_read32(addr);
    }

    // 03: UART RX "Hi!" (without popping FIFO before check)
    let rx_cnt0 = reg_read32(UART0_BASE + 0x1C) & 0x3FF;
    let mut rx = [0u8; 4];
    let mut rx_n = 0usize;
    while rx_n < 4 && (reg_read32(UART0_BASE + 0x1C) & 0x3FF) > 0 {
        rx[rx_n] = (reg_read32(UART0_BASE + 0x00) & 0xFF) as u8;
        rx_n += 1;
    }
    mailbox_write(0, rx_cnt0);
    mailbox_write(1, u32::from_le_bytes(rx));

    // 03: UART TX IRQ via WFI
    reg_write32(UART0_BASE + 0x14, 694);
    install_direct_trap();
    int_matrix_route(INT_SRC_UART0, 4, 3);
    reg_write32(UART0_BASE + 0x10, (1 << 14) | (1 << 1));
    reg_write32(UART0_BASE + 0x0C, 1 << 14);
    csr_enable_mie();
    reg_write32(UART0_BASE + 0x00, b'Z' as u32);
    wfi();
    csr_disable_mie();
    mailbox_write(2, UART_TX_IRQ_CNT.load(Ordering::Relaxed));
    mailbox_write(3, UART_TX_MCAUSE.load(Ordering::Relaxed));

    // 04: GPIO ENABLE_W1TS/W1TC, OUT_W1TS/W1TC, external IN readback
    reg_write32(GPIO_BASE + 0x24, (1 << 2) | (1 << 4));
    let en1 = reg_read32(GPIO_BASE + 0x20);
    reg_write32(GPIO_BASE + 0x28, 1 << 4);
    let en2 = reg_read32(GPIO_BASE + 0x20);
    reg_write32(GPIO_BASE + 0x08, 1 << 2);
    let gin1 = reg_read32(GPIO_BASE + 0x3C);
    reg_write32(GPIO_BASE + 0x0C, 1 << 2);
    let gout2 = reg_read32(GPIO_BASE + 0x04);
    reg_write32(GPIO_BASE + 0x24, 1 << 4);
    reg_write32(GPIO_BASE + 0x08, 1 << 4);
    reg_write32(GPIO_BASE + 0x0C, 1 << 4);
    mailbox_write(4, en1);
    mailbox_write(5, en2);
    mailbox_write(6, gin1);
    mailbox_write(7, gout2);

    // 05: INT_MATRIX PRI_1 (0x118) & PRI_31 (0x190) readback
    reg_write32(INT_MATRIX_BASE + 0x118, 7);
    reg_write32(INT_MATRIX_BASE + 0x190, 11);
    mailbox_write(8, reg_read32(INT_MATRIX_BASE + 0x118));
    mailbox_write(9, reg_read32(INT_MATRIX_BASE + 0x190));

    // 06: TIMG0 WDT write protect
    reg_write32(TIMG0_BASE + 0x64, 0);
    reg_write32(TIMG0_BASE + 0x48, 0x8000_AAAA);
    let tw_lock = reg_read32(TIMG0_BASE + 0x48);
    reg_write32(TIMG0_BASE + 0x64, WDT_WKEY);
    reg_write32(TIMG0_BASE + 0x48, 0x8000_5555);
    let tw_un = reg_read32(TIMG0_BASE + 0x48);
    reg_write32(TIMG0_BASE + 0x64, 0);
    reg_write32(TIMG0_BASE + 0x48, 0x1234_5678);
    let tw_rel = reg_read32(TIMG0_BASE + 0x48);
    mailbox_write(10, tw_lock);
    mailbox_write(11, tw_un);
    mailbox_write(12, tw_rel);

    // 07: SPI2 loopback XOR 0xFF + timing
    reg_write32(SPI2_BASE + 0x0C, (7 << 18) | (9 << 12)); // 1MHz
    reg_write32(SPI2_BASE + 0x38, 1 << 12);
    reg_write32(SPI2_BASE + 0x98, 0x4433_2211);
    reg_write32(SPI2_BASE + 0x9C, 0x0000_6655);
    reg_write32(SPI2_BASE + 0x1C, 47); // 6 bytes
    let st0 = systimer_read_unit0();
    reg_write32(SPI2_BASE + 0x00, 1 << 24);
    let scmd_imm = reg_read32(SPI2_BASE + 0x00);
    let sraw_imm = reg_read32(SPI2_BASE + 0x3C);
    while (reg_read32(SPI2_BASE + 0x00) & (1 << 24)) != 0 {}
    let st1 = systimer_read_unit0();
    mailbox_write(13, scmd_imm);
    mailbox_write(14, sraw_imm);
    mailbox_write(15, reg_read32(SPI2_BASE + 0x3C)); // raw done
    mailbox_write(16, reg_read32(SPI2_BASE + 0x98)); // rx w0
    mailbox_write(17, reg_read32(SPI2_BASE + 0x9C) & 0xFFFF); // rx w1
    mailbox_write(18, st1.wrapping_sub(st0) as u32); // ticks @16MHz

    // Non-blocking DONE marker
    for &b in b"FAST_OK\n" {
        reg_write32(UART0_BASE + 0x00, b as u32);
    }
    halt_wfi();
}
