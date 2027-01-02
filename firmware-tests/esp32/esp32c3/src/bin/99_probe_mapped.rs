#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering};
use esp32c3_fw::*;

static mut INIT_DATA_WORD: u32 = 0x1234_5678;
static mut BSS_WORD: u32 = 0;

static UART_TX_IRQ_CNT: AtomicU32 = AtomicU32::new(0);
static UART_TX_MCAUSE: AtomicU32 = AtomicU32::new(0);

#[inline(always)]
fn touch_mmio_pages() {
    // DIAGNOSTIC WORKAROUND ONLY: pre-read each 4KB MMIO page so hook_bridge maps it on MEM_READ,
    // allowing us to verify IP peripheral behavior despite the MEM_WRITE_UNMAPPED bug.
    let pages = [
        UART0_BASE,
        GPIO_BASE,
        RTC_CNTL_BASE,
        EFUSE_BASE,
        I2C0_BASE,
        TIMG0_BASE,
        SYSTIMER_BASE,
        SPI2_BASE,
        SYSTEM_BASE,
        INT_MATRIX_BASE,
    ];
    for p in pages {
        let _ = reg_read32(p);
    }
}

#[unsafe(no_mangle)]
extern "C" fn rsemu_on_trap(mcause: u32) {
    UART_TX_MCAUSE.store(mcause, Ordering::Relaxed);
    let st = reg_read32(UART0_BASE + 0x08);
    if (st & (1 << 14)) != 0 {
        UART_TX_IRQ_CNT.fetch_add(1, Ordering::Relaxed);
        reg_write32(UART0_BASE + 0x10, (1 << 14) | (1 << 1));
        reg_write32(UART0_BASE + 0x0C, 0);
    } else {
        reg_write32(UART0_BASE + 0x10, st);
        reg_write32(UART0_BASE + 0x0C, 0);
    }
}

#[inline(never)]
fn fib(n: u32) -> u32 {
    if n <= 1 { n } else { fib(n - 1).wrapping_add(fib(n - 2)) }
}

#[unsafe(no_mangle)]
pub extern "C" fn main() -> ! {
    touch_mmio_pages();

    let mut pass = 0u32;
    let mut fail = 0u32;
    uart_puts("PROBE:01_to_04_07_08\n");

    // 01: boot/mem
    let d0 = unsafe { core::ptr::read_volatile(&raw const INIT_DATA_WORD) };
    let b0 = unsafe { core::ptr::read_volatile(&raw const BSS_WORD) };
    reg_write32(0x3FC8_F100, 0xDEAD_BEEF);
    reg_write16(0x3FC8_F102, 0xCAFE);
    reg_write8(0x3FC8_F101, 0x55);
    let rw8 = reg_read32(0x3FC8_F100);
    reg_write32(0x403A_0000, 0xA5A5_5A5A);
    let ir = reg_read32(0x403A_0000);
    let f10 = fib(10);
    let mul = core::hint::black_box(1234u32).wrapping_mul(core::hint::black_box(567u32));
    let div = core::hint::black_box(699_678u32) / core::hint::black_box(567u32);
    for (lbl, ok, g, e) in [
        ("01_data", d0 == 0x1234_5678, d0, 0x1234_5678),
        ("01_bss", b0 == 0, b0, 0),
        ("01_dram_rw8_16_32", rw8 == 0xCAFE_55EF, rw8, 0xCAFE_55EF),
        ("01_iram_rw32", ir == 0xA5A5_5A5A, ir, 0xA5A5_5A5A),
        ("01_fib10", f10 == 55, f10, 55),
        ("01_rv32m_mul", mul == 699_678, mul, 699_678),
        ("01_rv32m_div", div == 1234, div, 1234),
    ] {
        if check(lbl, ok, g, e) { pass += 1; } else { fail += 1; }
    }

    // 02: SYSTEM clock + RTC_CNTL WDT protect
    let sel0 = (reg_read32(SYSTEM_BASE + 0x58) >> 10) & 3;
    reg_write32(SYSTEM_BASE + 0x08, 0);
    reg_write32(SYSTEM_BASE + 0x58, 1 << 10);
    let sel_pll80 = (reg_read32(SYSTEM_BASE + 0x58) >> 10) & 3;
    reg_write32(SYSTEM_BASE + 0x08, 1);
    let per_160 = reg_read32(SYSTEM_BASE + 0x08) & 3;
    let rst = reg_read32(RTC_CNTL_BASE + 0x34) & 0x3F;
    reg_write32(RTC_CNTL_BASE + 0xA8, 0);
    reg_write32(RTC_CNTL_BASE + 0x90, 0x8000_1234);
    let wdt_locked = reg_read32(RTC_CNTL_BASE + 0x90);
    reg_write32(RTC_CNTL_BASE + 0xA8, 0xDEAD_BEEF);
    reg_write32(RTC_CNTL_BASE + 0x94, 0x0012_3456);
    let wdt_wrong = reg_read32(RTC_CNTL_BASE + 0x94);
    reg_write32(RTC_CNTL_BASE + 0xA8, WDT_WKEY);
    reg_write32(RTC_CNTL_BASE + 0x90, 0x8000_5678);
    let wdt_un = reg_read32(RTC_CNTL_BASE + 0x90);
    reg_write32(RTC_CNTL_BASE + 0xA8, 0);
    reg_write32(RTC_CNTL_BASE + 0x90, 0x1111_2222);
    let wdt_relock = reg_read32(RTC_CNTL_BASE + 0x90);
    for (lbl, ok, g, e) in [
        ("02_sysclk_rst_xtal", sel0 == 0, sel0, 0),
        ("02_sysclk_pll80", sel_pll80 == 1, sel_pll80, 1),
        ("02_sysclk_pll160", per_160 == 1, per_160, 1),
        ("02_rtc_rst_por", rst == 1, rst, 1),
        ("02_rtc_wdt_locked", wdt_locked == 0, wdt_locked, 0),
        ("02_rtc_wdt_wrong_key", wdt_wrong == 0, wdt_wrong, 0),
        ("02_rtc_wdt_unlocked", wdt_un == 0x8000_5678, wdt_un, 0x8000_5678),
        ("02_rtc_wdt_relocked", wdt_relock == 0x8000_5678, wdt_relock, 0x8000_5678),
    ] {
        if check(lbl, ok, g, e) { pass += 1; } else { fail += 1; }
    }

    // 03: UART polling TX timing + RX echo + TX IRQ
    reg_write32(UART0_BASE + 0x14, 694);
    reg_write32(UART0_BASE + 0x10, (1 << 14) | (1 << 1));
    let ut0 = systimer_read_unit0();
    reg_write32(UART0_BASE + 0x00, b'A' as u32);
    let uraw_imm = reg_read32(UART0_BASE + 0x04);
    let ust_imm = (reg_read32(UART0_BASE + 0x1C) >> 16) & 0x3FF;
    let mut upolls = 0u32;
    while (reg_read32(UART0_BASE + 0x04) & (1 << 14)) == 0 && upolls < 100_000 {
        upolls += 1;
    }
    let ut1 = systimer_read_unit0();
    let ust_done = (reg_read32(UART0_BASE + 0x1C) >> 16) & 0x3FF;
    let uticks = ut1.wrapping_sub(ut0) as u32;
    uart_puts("\n");
    uart_puts("uart_ticks_16mhz=");
    uart_put_dec(uticks);
    uart_puts(" polls=");
    uart_put_dec(upolls);
    uart_putc(b'\n');

    let mut rx = [0u8; 8];
    let mut rx_n = 0usize;
    while rx_n < rx.len() && (reg_read32(UART0_BASE + 0x1C) & 0x3FF) > 0 {
        rx[rx_n] = (reg_read32(UART0_BASE + 0x00) & 0xFF) as u8;
        rx_n += 1;
    }
    uart_puts("RX_ECHO:");
    for &b in &rx[..rx_n] { uart_putc(b); }
    uart_putc(b'\n');

    install_direct_trap();
    int_matrix_route(INT_SRC_UART0, 4, 3);
    reg_write32(UART0_BASE + 0x10, (1 << 14) | (1 << 1));
    UART_TX_IRQ_CNT.store(0, Ordering::Relaxed);
    reg_write32(UART0_BASE + 0x0C, 1 << 14);
    csr_enable_mie();
    reg_write32(UART0_BASE + 0x00, b'Z' as u32);
    wfi();
    csr_disable_mie();
    let uirq = UART_TX_IRQ_CNT.load(Ordering::Relaxed);
    let umc = UART_TX_MCAUSE.load(Ordering::Relaxed);
    uart_puts("\n");

    for (lbl, ok, g, e) in [
        ("03_uart_not_done_imm", (uraw_imm & (1 << 14)) == 0, uraw_imm, 0),
        ("03_uart_txcnt_imm", ust_imm > 0, ust_imm, 1),
        ("03_uart_tx_done_after", upolls > 0 && ust_done == 0, ust_done, 0),
        ("03_uart_baud_timing", (700..=5000).contains(&uticks), uticks, 1389),
        ("03_uart_rx_hi", rx_n >= 3 && &rx[..3] == b"Hi!", rx_n as u32, 3),
        ("03_uart_tx_irq", uirq == 1, uirq, 1),
        ("03_uart_tx_mcause", umc == 0x8000_0004, umc, 0x8000_0004),
    ] {
        if check(lbl, ok, g, e) { pass += 1; } else { fail += 1; }
    }

    // 04: GPIO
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
    for (lbl, ok, g, e) in [
        ("04_gpio_en_w1ts", en1 == ((1 << 2) | (1 << 4)), en1, (1 << 2) | (1 << 4)),
        ("04_gpio_en_w1tc", en2 == (1 << 2), en2, 1 << 2),
        ("04_gpio_in_self_out", (gin1 & (1 << 2)) != 0, gin1, 1 << 2),
        ("04_gpio_out_w1tc", gout2 == 0, gout2, 0),
        ("04_gpio_ext_pin5_hi", (gin1 & (1 << 5)) != 0, gin1, 1 << 5),
        ("04_gpio_ext_pin6_lo", (gin1 & (1 << 6)) == 0, gin1, 0),
    ] {
        if check(lbl, ok, g, e) { pass += 1; } else { fail += 1; }
    }

    // 07: SPI2 loopback
    reg_write32(SPI2_BASE + 0x0C, (7 << 18) | (9 << 12)); // 1 MHz
    reg_write32(SPI2_BASE + 0x38, 1 << 12);
    reg_write32(SPI2_BASE + 0x98, 0x4433_2211);
    reg_write32(SPI2_BASE + 0x9C, 0x0000_6655);
    reg_write32(SPI2_BASE + 0x1C, 47);
    let st0 = systimer_read_unit0();
    reg_write32(SPI2_BASE + 0x00, 1 << 24);
    let scmd_imm = reg_read32(SPI2_BASE + 0x00);
    let sraw_imm = reg_read32(SPI2_BASE + 0x3C);
    let mut spolls = 0u32;
    while (reg_read32(SPI2_BASE + 0x00) & (1 << 24)) != 0 && spolls < 100_000 {
        spolls += 1;
    }
    let st1 = systimer_read_unit0();
    let sraw_done = reg_read32(SPI2_BASE + 0x3C);
    let sw0 = reg_read32(SPI2_BASE + 0x98);
    let sw1 = reg_read32(SPI2_BASE + 0x9C) & 0xFFFF;
    let sticks = st1.wrapping_sub(st0) as u32;
    uart_puts("spi_ticks_16mhz=");
    uart_put_dec(sticks);
    uart_puts(" polls=");
    uart_put_dec(spolls);
    uart_putc(b'\n');
    for (lbl, ok, g, e) in [
        ("07_spi_busy_imm", (scmd_imm & (1 << 24)) != 0, scmd_imm, 1 << 24),
        ("07_spi_not_done_imm", (sraw_imm & (1 << 12)) == 0, sraw_imm, 0),
        ("07_spi_done_after", (sraw_done & (1 << 12)) != 0, sraw_done, 1 << 12),
        ("07_spi_xor_w0", sw0 == 0xBBCC_DDEE, sw0, 0xBBCC_DDEE),
        ("07_spi_xor_w1", sw1 == 0x99AA, sw1, 0x99AA),
        ("07_spi_timing", (350..=3000).contains(&sticks), sticks, 768),
    ] {
        if check(lbl, ok, g, e) { pass += 1; } else { fail += 1; }
    }

    // Check INT_MATRIX CPU_INT_PRI_1..31 offsets (TRM: PRI_1=0x118, PRI_31=0x190)
    reg_write32(INT_MATRIX_BASE + 0x118, 7);
    reg_write32(INT_MATRIX_BASE + 0x190, 11);
    let pri1_rb = reg_read32(INT_MATRIX_BASE + 0x118);
    let pri31_rb = reg_read32(INT_MATRIX_BASE + 0x190);
    for (lbl, ok, g, e) in [
        ("intm_pri1_0x118", pri1_rb == 7, pri1_rb, 7),
        ("intm_pri31_0x190", pri31_rb == 11, pri31_rb, 11),
    ] {
        if check(lbl, ok, g, e) { pass += 1; } else { fail += 1; }
    }

    // Check TIMG0 WDT protect
    reg_write32(TIMG0_BASE + 0x64, 0);
    reg_write32(TIMG0_BASE + 0x48, 0x8000_AAAA);
    let tw_lock = reg_read32(TIMG0_BASE + 0x48);
    reg_write32(TIMG0_BASE + 0x64, WDT_WKEY);
    reg_write32(TIMG0_BASE + 0x48, 0x8000_5555);
    let tw_un = reg_read32(TIMG0_BASE + 0x48);
    reg_write32(TIMG0_BASE + 0x64, 0);
    reg_write32(TIMG0_BASE + 0x48, 0x1234_5678);
    let tw_rel = reg_read32(TIMG0_BASE + 0x48);
    for (lbl, ok, g, e) in [
        ("06_timg_wdt_lock", tw_lock == 0, tw_lock, 0),
        ("06_timg_wdt_unlock", tw_un == 0x8000_5555, tw_un, 0x8000_5555),
        ("06_timg_wdt_relock", tw_rel == 0x8000_5555, tw_rel, 0x8000_5555),
    ] {
        if check(lbl, ok, g, e) { pass += 1; } else { fail += 1; }
    }

    // Check SYSTIMER UNIT0 monotonicity
    let su0 = systimer_read_unit0() as u32;
    for i in 0..200u32 { core::hint::black_box(i); }
    let su1 = systimer_read_unit0() as u32;
    if check("05_systimer_unit0_advances", su1 > su0, su1.wrapping_sub(su0), 1) {
        pass += 1;
    } else {
        fail += 1;
    }

    report_summary(pass, fail);
    halt_wfi();
}
