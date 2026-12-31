#![no_std]
#![no_main]

use esp32c3_fw::*;

const GPIO_OUT_W1TS: usize = GPIO_BASE + 0x08;
const GPIO_OUT_W1TC: usize = GPIO_BASE + 0x0C;
const GPIO_ENABLE_W1TS: usize = GPIO_BASE + 0x24;

const SPI_CMD: usize = SPI2_BASE + 0x00;
const SPI_CLOCK: usize = SPI2_BASE + 0x0C;
const SPI_MS_DLEN: usize = SPI2_BASE + 0x1C;
const SPI_W0: usize = SPI2_BASE + 0x98;

const PIN_DC: u32 = 1 << 3; // GPIO:3
const PIN_CS: u32 = 1 << 4; // GPIO:4
const CMD_USR: u32 = 1 << 24;

#[unsafe(no_mangle)]
extern "C" fn rsemu_on_trap(_mcause: u32) {}

fn spi_send_bytes(bytes: &[u8]) {
    let mut off = 0usize;
    while off < bytes.len() {
        let chunk = (bytes.len() - off).min(64);
        let mut w = 0usize;
        while w * 4 < chunk {
            let base = off + w * 4;
            let b0 = bytes.get(base).copied().unwrap_or(0) as u32;
            let b1 = bytes.get(base + 1).copied().unwrap_or(0) as u32;
            let b2 = bytes.get(base + 2).copied().unwrap_or(0) as u32;
            let b3 = bytes.get(base + 3).copied().unwrap_or(0) as u32;
            reg_write32(SPI_W0 + w * 4, b0 | (b1 << 8) | (b2 << 16) | (b3 << 24));
            w += 1;
        }
        reg_write32(SPI_MS_DLEN, (chunk * 8 - 1) as u32);
        reg_write32(SPI_CMD, CMD_USR);
        while (reg_read32(SPI_CMD) & CMD_USR) != 0 {}
        off += chunk;
    }
}

fn st7789_cmd(cmd: u8) {
    reg_write32(GPIO_OUT_W1TC, PIN_DC); // DC=0 command
    reg_write32(GPIO_OUT_W1TC, PIN_CS); // CS=0 active
    spi_send_bytes(&[cmd]);
    reg_write32(GPIO_OUT_W1TS, PIN_CS);
}

fn st7789_data(data: &[u8]) {
    reg_write32(GPIO_OUT_W1TS, PIN_DC); // DC=1 data
    reg_write32(GPIO_OUT_W1TC, PIN_CS); // CS=0 active
    spi_send_bytes(data);
    reg_write32(GPIO_OUT_W1TS, PIN_CS);
}

#[unsafe(no_mangle)]
pub extern "C" fn main() -> ! {
    uart_puts("TEST:07b_spi2_st7789\n");

    // Enable CS (GPIO4) and DC (GPIO3) as outputs, default high.
    reg_write32(GPIO_ENABLE_W1TS, PIN_DC | PIN_CS);
    reg_write32(GPIO_OUT_W1TS, PIN_DC | PIN_CS);

    // Fast SPI clock: CLK_EQU_SYSCLK = 1 (80MHz).
    reg_write32(SPI_CLOCK, 1 << 31);

    // Standard ST7789 init sequence.
    st7789_cmd(0x11); // SLPOUT
    st7789_cmd(0x3A); // COLMOD
    st7789_data(&[0x55]); // 16-bit RGB565
    st7789_cmd(0x29); // DISPON

    // Set window 0..31 x 0..31 (32x32 = 1024 pixels = 2048 bytes).
    st7789_cmd(0x2A);
    st7789_data(&[0x00, 0x00, 0x00, 0x1F]);
    st7789_cmd(0x2B);
    st7789_data(&[0x00, 0x00, 0x00, 0x1F]);

    // RAMWR + 1024 non-zero RGB565 pixels (0xF800 red).
    st7789_cmd(0x2C);
    let mut row = [0u8; 64]; // 32 pixels * 2 bytes
    let mut i = 0;
    while i < 64 {
        row[i] = 0xF8;
        row[i + 1] = 0x00;
        i += 2;
    }
    reg_write32(GPIO_OUT_W1TS, PIN_DC);
    reg_write32(GPIO_OUT_W1TC, PIN_CS);
    for _ in 0..32 {
        spi_send_bytes(&row);
    }
    reg_write32(GPIO_OUT_W1TS, PIN_CS);

    uart_puts("ST7789_DONE\n");
    report_summary(1, 0);
    halt_wfi();
}
