#![no_std]
#![no_main]

use core::fmt::Write;
use core::sync::atomic::{AtomicU32, Ordering};
use esp_hal::delay::Delay;
use esp_hal::efuse;
use esp_hal::gpio::{Event, Input, InputConfig, Io, Level, Output, OutputConfig};
use esp_hal::i2c::master::{Config as I2cConfig, I2c};
use esp_hal::main;
use esp_hal::peripherals::{GPIO, SYSTIMER, UART0};
use esp_hal::rng::Rng;
use esp_hal::spi::Mode;
use esp_hal::spi::master::{Config as SpiConfig, Spi};
use esp_hal::time::{Duration, Rate};
use esp_hal::timer::Timer;
use esp_hal::timer::systimer::SystemTimer;
use esp_hal::timer::timg::{MwdtStage, TimerGroup};
use esp_hal::uart::{Config as UartConfig, RxConfig, Uart, UartInterrupt};

const RESULT_ADDR: *mut u32 = 0x4086_0000 as *mut u32;
const PASS_MAGIC: u32 = 0xCAFE_C603;

static SYSTIMER_IRQS: AtomicU32 = AtomicU32::new(0);
static UART_IRQS: AtomicU32 = AtomicU32::new(0);
static GPIO_IRQS: AtomicU32 = AtomicU32::new(0);

#[esp_hal::handler]
fn systimer_handler() {
    SYSTIMER_IRQS.fetch_add(1, Ordering::AcqRel);
    // ESP32-C6 TRM (SYSTIMER): clear TARGET0 interrupt flag.
    SYSTIMER::regs()
        .int_clr()
        .write(|w| w.target(0).clear_bit_by_one());
}

#[esp_hal::handler]
fn uart_handler() {
    UART_IRQS.fetch_add(1, Ordering::AcqRel);
    // ESP32-C6 TRM (UART): mask and clear RXFIFO_FULL so main can drain RX FIFO cleanly.
    let regs = UART0::regs();
    regs.int_ena().modify(|_, w| w.rxfifo_full().clear_bit());
    regs.int_clr().write(|w| w.rxfifo_full().clear_bit_by_one());
}

#[esp_hal::handler]
fn gpio_handler() {
    GPIO_IRQS.fetch_add(1, Ordering::AcqRel);
    // ESP32-C6 TRM (IO MUX / GPIO): clear interrupt status bit for GPIO3.
    GPIO::regs().status_w1tc().write(|w| unsafe { w.bits(1 << 3) });
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    unsafe {
        core::ptr::write_volatile(RESULT_ADDR, 0xDEAD_BAD0);
    }
    loop {
        // RISC-V Privileged Spec §3.3.3: Wait For Interrupt.
        unsafe { core::arch::asm!("wfi") };
    }
}

fn finish(fail_mask: u32) -> ! {
    let code = if fail_mask == 0 {
        PASS_MAGIC
    } else {
        0xDEAD_0000 | (fail_mask & 0xFFFF)
    };
    unsafe {
        core::ptr::write_volatile(RESULT_ADDR, code);
        core::ptr::write_volatile(RESULT_ADDR.add(1), fail_mask);
        core::arch::asm!(
            "mv a0, {code}",
            "mv a1, {fail}",
            code = in(reg) code,
            fail = in(reg) fail_mask,
        );
    }
    loop {
        unsafe { core::arch::asm!("wfi") };
    }
}

fn is_valid_unicast_mac(mac: &[u8]) -> bool {
    mac.len() == 6 && mac.iter().any(|&b| b != 0) && (mac[0] & 0x01) == 0
}

fn st7789_cmd(
    spi: &mut Spi<'_, esp_hal::Blocking>,
    cs: &mut Output<'_>,
    dc: &mut Output<'_>,
    cmd: u8,
    data: &[u8],
) -> bool {
    cs.set_low();
    dc.set_low();
    if spi.write(&[cmd]).is_err() {
        cs.set_high();
        return false;
    }
    if !data.is_empty() {
        dc.set_high();
        if spi.write(data).is_err() {
            cs.set_high();
            return false;
        }
    }
    cs.set_high();
    true
}

#[main]
fn main() -> ! {
    let peripherals = esp_hal::init(esp_hal::Config::default());
    let mut fail = 0u32;

    // 1. UART0 RX interrupt (--uart-rx OK)
    let mut uart = Uart::new(
        peripherals.UART0,
        UartConfig::default().with_rx(RxConfig::default().with_fifo_full_threshold(1)),
    )
    .unwrap();
    uart.set_interrupt_handler(uart_handler);
    uart.listen(UartInterrupt::RxFifoFull);
    // RISC-V Privileged Spec §3.1.6.1: enable global machine interrupts (mstatus.MIE = bit 3).
    unsafe {
        core::arch::asm!("csrrsi zero, mstatus, 8");
    }
    let mut spins = 0u32;
    while UART_IRQS.load(Ordering::Acquire) == 0 && spins < 10_000 {
        spins += 1;
        core::hint::spin_loop();
    }
    uart.unlisten(UartInterrupt::RxFifoFull);
    let mut rx_buf = [0u8; 2];
    if UART_IRQS.load(Ordering::Acquire) == 0
        || uart.read(&mut rx_buf).is_err()
        || rx_buf != *b"OK"
    {
        fail |= 1 << 0;
    }

    // 2. I2C0 multi-byte read (@ 0x50, --i2c-read-seq I2C0:0x50:11223344)
    let mut i2c = I2c::new(peripherals.I2C0, I2cConfig::default()).unwrap();
    let mut i2c_buf = [0u8; 4];
    if i2c.read(0x50, &mut i2c_buf).is_err() || i2c_buf != [0x11, 0x22, 0x33, 0x44] {
        fail |= 1 << 1;
    }

    // 3. TIMG0 WDT enable + feed + disable
    let mut timg0 = TimerGroup::new(peripherals.TIMG0);
    timg0.wdt.set_timeout(MwdtStage::Stage0, Duration::from_millis(500));
    timg0.wdt.enable();
    timg0.wdt.feed();
    Delay::new().delay_millis(1);
    timg0.wdt.feed();
    timg0.wdt.disable();

    // 4. SPI2 ST7789 display (CS = GPIO4, DC = GPIO5)
    let mut cs = Output::new(peripherals.GPIO4, Level::High, OutputConfig::default());
    let mut dc = Output::new(peripherals.GPIO5, Level::Low, OutputConfig::default());
    let mut spi = Spi::new(
        peripherals.SPI2,
        SpiConfig::default()
            .with_frequency(Rate::from_mhz(4))
            .with_mode(Mode::_0),
    )
    .unwrap();
    let mut disp_ok = true;
    disp_ok &= st7789_cmd(&mut spi, &mut cs, &mut dc, 0x01, &[]);
    disp_ok &= st7789_cmd(&mut spi, &mut cs, &mut dc, 0x11, &[]);
    disp_ok &= st7789_cmd(&mut spi, &mut cs, &mut dc, 0x3A, &[0x55]);
    disp_ok &= st7789_cmd(&mut spi, &mut cs, &mut dc, 0x36, &[0x00]);
    disp_ok &= st7789_cmd(&mut spi, &mut cs, &mut dc, 0x21, &[]);
    disp_ok &= st7789_cmd(&mut spi, &mut cs, &mut dc, 0x29, &[]);
    disp_ok &= st7789_cmd(&mut spi, &mut cs, &mut dc, 0x2A, &[0x00, 0x00, 0x00, 0x07]);
    disp_ok &= st7789_cmd(&mut spi, &mut cs, &mut dc, 0x2B, &[0x00, 0x00, 0x00, 0x07]);
    cs.set_low();
    dc.set_low();
    disp_ok &= spi.write(&[0x2C]).is_ok();
    dc.set_high();
    let row = [0xF8u8, 0x00, 0x07, 0xE0, 0x00, 0x1F, 0xFF, 0xFF];
    for _ in 0..16 {
        if spi.write(&row).is_err() {
            disp_ok = false;
            break;
        }
    }
    cs.set_high();
    if !disp_ok {
        fail |= 1 << 2;
    }

    // 5. eFuse base MAC address
    let mac = efuse::base_mac_address();
    if !is_valid_unicast_mac(mac.as_bytes()) {
        fail |= 1 << 5;
    }

    // 6. Hardware RNG: two distinct non-zero words
    let rng = Rng::new();
    let r0 = rng.random();
    let r1 = rng.random();
    if r0 == 0 || r1 == 0 || r0 == r1 {
        fail |= 1 << 6;
    }

    // 7. SystemTimer alarm0 periodic IRQ (1ms, >=3 fires)
    let systimer = SystemTimer::new(peripherals.SYSTIMER);
    let alarm0 = systimer.alarm0;
    alarm0.set_interrupt_handler(systimer_handler);
    alarm0.enable_auto_reload(true);
    alarm0.load_value(Duration::from_millis(1)).unwrap();
    alarm0.enable_interrupt(true);
    alarm0.start();

    let mut wfi_loops = 0u32;
    while SYSTIMER_IRQS.load(Ordering::Acquire) < 3 && wfi_loops < 20 {
        wfi_loops += 1;
        unsafe { core::arch::asm!("wfi") };
    }
    alarm0.stop();
    alarm0.enable_interrupt(false);
    let sys_irqs = SYSTIMER_IRQS.load(Ordering::Acquire);
    if sys_irqs < 3 {
        fail |= 1 << 3;
    }

    // 8. GPIO3 rising-edge interrupt (--gpio-pulse GPIO:3:1).
    let mut io = Io::new(peripherals.IO_MUX);
    io.set_interrupt_handler(gpio_handler);
    let mut btn = Input::new(peripherals.GPIO3, InputConfig::default());
    btn.listen(Event::RisingEdge);

    while GPIO_IRQS.load(Ordering::Acquire) == 0 {
        unsafe { core::arch::asm!("wfi") };
    }
    btn.unlisten();
    if GPIO_IRQS.load(Ordering::Acquire) == 0 {
        fail |= 1 << 4;
    }

    if fail == 0 {
        let _ = write!(uart, "HAL_C6_EXT:PASS\n");
    } else {
        let _ = write!(uart, "HAL_C6_EXT:FAIL={fail:#x}\n");
    }
    let code = if fail == 0 {
        PASS_MAGIC
    } else {
        0xDEAD_0000 | (fail & 0xFFFF)
    };
    unsafe {
        core::ptr::write_volatile(RESULT_ADDR, code);
        core::ptr::write_volatile(RESULT_ADDR.add(1), fail);
    }
    let _ = uart.flush();
    finish(fail);
}
