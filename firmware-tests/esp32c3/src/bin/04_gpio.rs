#![no_std]
#![no_main]

use esp32c3_fw::*;

const GPIO_OUT: usize = GPIO_BASE + 0x04;
const GPIO_OUT_W1TS: usize = GPIO_BASE + 0x08;
const GPIO_OUT_W1TC: usize = GPIO_BASE + 0x0C;
const GPIO_ENABLE: usize = GPIO_BASE + 0x20;
const GPIO_ENABLE_W1TS: usize = GPIO_BASE + 0x24;
const GPIO_ENABLE_W1TC: usize = GPIO_BASE + 0x28;
const GPIO_IN: usize = GPIO_BASE + 0x3C;

#[unsafe(no_mangle)]
extern "C" fn rsemu_on_trap(_mcause: u32) {}

#[unsafe(no_mangle)]
pub extern "C" fn main() -> ! {
    let mut pass = 0u32;
    let mut fail = 0u32;

    uart_puts("TEST:04_gpio\n");

    // 1. ENABLE_W1TS / ENABLE_W1TC
    reg_write32(GPIO_ENABLE_W1TS, (1 << 2) | (1 << 4));
    let en1 = reg_read32(GPIO_ENABLE);
    if check("gpio_enable_w1ts", en1 == ((1 << 2) | (1 << 4)), en1, (1 << 2) | (1 << 4)) {
        pass += 1;
    } else {
        fail += 1;
    }
    reg_write32(GPIO_ENABLE_W1TC, 1 << 4);
    let en2 = reg_read32(GPIO_ENABLE);
    if check("gpio_enable_w1tc", en2 == (1 << 2), en2, 1 << 2) {
        pass += 1;
    } else {
        fail += 1;
    }

    // 2. OUT_W1TS / OUT_W1TC (watched via --gpio-watch GPIO)
    reg_write32(GPIO_OUT_W1TS, 1 << 2);
    let o1 = reg_read32(GPIO_OUT);
    if check("gpio_out_w1ts", o1 == (1 << 2), o1, 1 << 2) {
        pass += 1;
    } else {
        fail += 1;
    }
    // Pin 2 is enabled as output and driven high -> IN bit 2 should read 1.
    let in_high = reg_read32(GPIO_IN);
    if check("gpio_in_reads_own_out_high", (in_high & (1 << 2)) != 0, in_high, 1 << 2) {
        pass += 1;
    } else {
        fail += 1;
    }

    reg_write32(GPIO_OUT_W1TC, 1 << 2);
    let o2 = reg_read32(GPIO_OUT);
    if check("gpio_out_w1tc", o2 == 0, o2, 0) {
        pass += 1;
    } else {
        fail += 1;
    }

    // Toggle pin 4 high then low too (even with output disabled, OUT register updates).
    reg_write32(GPIO_ENABLE_W1TS, 1 << 4);
    reg_write32(GPIO_OUT_W1TS, 1 << 4);
    reg_write32(GPIO_OUT_W1TC, 1 << 4);

    // 3. Read external input pins (expects --gpio-in GPIO:5:1 --gpio-in GPIO:6:0)
    let ext_in = reg_read32(GPIO_IN);
    if check("gpio_ext_in_pin5_high", (ext_in & (1 << 5)) != 0, ext_in, 1 << 5) {
        pass += 1;
    } else {
        fail += 1;
    }
    if check("gpio_ext_in_pin6_low", (ext_in & (1 << 6)) == 0, ext_in, 0) {
        pass += 1;
    } else {
        fail += 1;
    }

    // 4. Verify pin mask clamps at 22 GPIOs (0..=21)
    reg_write32(GPIO_ENABLE_W1TS, 1 << 25);
    let en_masked = reg_read32(GPIO_ENABLE);
    if check("gpio_22pin_mask", (en_masked & (1 << 25)) == 0, en_masked & (1 << 25), 0) {
        pass += 1;
    } else {
        fail += 1;
    }

    mailbox_write(3, ext_in);
    report_summary(pass, fail);
    halt_wfi();
}
