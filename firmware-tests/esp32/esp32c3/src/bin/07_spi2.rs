#![no_std]
#![no_main]

use esp32c3_fw::*;

const SPI_CMD: usize = SPI2_BASE + 0x00;
const SPI_CLOCK: usize = SPI2_BASE + 0x0C;
const SPI_MS_DLEN: usize = SPI2_BASE + 0x1C;
const SPI_INT_ENA: usize = SPI2_BASE + 0x34;
const SPI_INT_CLR: usize = SPI2_BASE + 0x38;
const SPI_INT_RAW: usize = SPI2_BASE + 0x3C;
const SPI_W0: usize = SPI2_BASE + 0x98;
const SPI_W1: usize = SPI2_BASE + 0x9C;

const CMD_USR: u32 = 1 << 24;
const INT_TRANS_DONE: u32 = 1 << 12;

#[unsafe(no_mangle)]
extern "C" fn rsemu_on_trap(_mcause: u32) {}

#[unsafe(no_mangle)]
pub extern "C" fn main() -> ! {
    let mut pass = 0u32;
    let mut fail = 0u32;

    uart_puts("TEST:07_spi2\n");

    // Configure SPI2 clock divider (CLK_EQU_SYSCLK=0, PRE=7 -> /8, CNT_N=9 -> /10 => 80MHz/80 = 1MHz).
    let clk_cfg = (7u32 << 18) | (9u32 << 12);
    reg_write32(SPI_CLOCK, clk_cfg);
    reg_write32(SPI_INT_ENA, 0);
    reg_write32(SPI_INT_CLR, INT_TRANS_DONE);

    // Prepare 6 bytes (48 bits -> MS_DLEN = 47) in W0/W1.
    let tx_w0: u32 = 0x4433_2211;
    let tx_w1: u32 = 0x0000_6655;
    reg_write32(SPI_W0, tx_w0);
    reg_write32(SPI_W1, tx_w1);
    reg_write32(SPI_MS_DLEN, 47);

    let t0 = systimer_read_unit0();
    reg_write32(SPI_CMD, CMD_USR);
    let cmd_imm = reg_read32(SPI_CMD);
    let raw_imm = reg_read32(SPI_INT_RAW);

    let mut polls = 0u32;
    while (reg_read32(SPI_CMD) & CMD_USR) != 0 {
        polls += 1;
        if polls > 100_000 {
            break;
        }
    }
    let t1 = systimer_read_unit0();
    let elapsed_ticks = t1.wrapping_sub(t0) as u32; // 48 bits @ 1MHz = 48us = 768 ticks @16MHz

    let raw_done = reg_read32(SPI_INT_RAW);
    let rx_w0 = reg_read32(SPI_W0);
    let rx_w1 = reg_read32(SPI_W1);

    if check("spi_cmd_usr_busy_imm", (cmd_imm & CMD_USR) != 0, cmd_imm, CMD_USR) {
        pass += 1;
    } else {
        fail += 1;
    }
    if check(
        "spi_int_not_done_imm",
        (raw_imm & INT_TRANS_DONE) == 0,
        raw_imm & INT_TRANS_DONE,
        0,
    ) {
        pass += 1;
    } else {
        fail += 1;
    }
    if check(
        "spi_int_done_after_wait",
        (raw_done & INT_TRANS_DONE) != 0,
        raw_done,
        INT_TRANS_DONE,
    ) {
        pass += 1;
    } else {
        fail += 1;
    }
    // Expect --spi-xor 0xFF loopback.
    let exp_w0 = tx_w0 ^ 0xFFFF_FFFF;
    let exp_w1 = tx_w1 ^ 0x0000_FFFF;
    if check("spi_loopback_w0", rx_w0 == exp_w0, rx_w0, exp_w0) {
        pass += 1;
    } else {
        fail += 1;
    }
    if check("spi_loopback_w1", (rx_w1 & 0xFFFF) == exp_w1, rx_w1 & 0xFFFF, exp_w1) {
        pass += 1;
    } else {
        fail += 1;
    }
    uart_puts("spi_48bit_ticks_16mhz=");
    uart_put_dec(elapsed_ticks);
    uart_putc(b'\n');
    // 48 us = 768 ticks @16MHz; allow [350, 3000].
    if check(
        "spi_transfer_timing",
        elapsed_ticks >= 350 && elapsed_ticks <= 3000,
        elapsed_ticks,
        768,
    ) {
        pass += 1;
    } else {
        fail += 1;
    }

    mailbox_write(3, rx_w0);
    mailbox_write(4, rx_w1);
    mailbox_write(5, elapsed_ticks);
    report_summary(pass, fail);
    halt_wfi();
}
