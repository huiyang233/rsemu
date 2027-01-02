#![no_std]
#![no_main]

use core::fmt::Write;
use cortex_m::asm;
use cortex_m_rt::{entry, exception, ExceptionFrame};
use panic_halt as _;
use stm32f4xx_hal::pac;
use stm32f4xx_hal::prelude::*;
use stm32f4xx_hal::rcc::Config;
use stm32f4xx_hal::serial::{Config as SerialConfig, Serial};
use stm32f4xx_hal::spi::{Mode, Phase, Polarity, Spi};

const MAILBOX_ADDR: *mut u32 = 0x2001_FF00 as *mut u32;
const PASS_MAGIC: u32 = 0xCAFE_F411;
const FAULT_MAGIC: u32 = 0xDEAD_FA01;
const STAGE_MASK_ALL: u32 = 0x1F; // GPIO | USART1 | SPI1 | I2C1 | SysTick

#[inline(never)]
fn write_mailbox(magic: u32, info: u32, ext0: u32, ext1: u32) {
    unsafe {
        core::ptr::write_volatile(MAILBOX_ADDR, magic);
        core::ptr::write_volatile(MAILBOX_ADDR.add(1), info);
        core::ptr::write_volatile(MAILBOX_ADDR.add(2), ext0);
        core::ptr::write_volatile(MAILBOX_ADDR.add(3), ext1);
    }
}

fn finish(fail_mask: u32, sysclk_hz: u32) -> ! {
    let (magic, info) = if fail_mask == 0 {
        (PASS_MAGIC, STAGE_MASK_ALL)
    } else {
        (0xDEAD_0000 | (fail_mask & 0xFFFF), fail_mask)
    };
    write_mailbox(magic, info, 0, sysclk_hz);
    unsafe {
        core::arch::asm!(
            "mov r0, {code}",
            "mov r1, {fail}",
            code = in(reg) magic,
            fail = in(reg) fail_mask,
        );
    }
    loop {
        write_mailbox(magic, info, 0, sysclk_hz);
        asm::wfi();
    }
}

#[exception]
unsafe fn HardFault(_ef: &ExceptionFrame) -> ! {
    write_mailbox(FAULT_MAGIC, 0xDEAD_0001, 0, 0);
    loop {
        asm::wfi();
    }
}

#[exception]
unsafe fn DefaultHandler(irqn: i16) {
    write_mailbox(FAULT_MAGIC, irqn as u32, 0, 0);
    loop {
        asm::wfi();
    }
}

#[entry]
fn main() -> ! {
    let dp = pac::Peripherals::take().unwrap();
    let cp = cortex_m::Peripherals::take().unwrap();

    // HSE 8 MHz -> PLL 100 MHz (APB1 = 50 MHz, APB2 = 100 MHz) per stm32f411ce.json
    let mut rcc = dp.RCC.freeze(
        Config::hse(8.MHz())
            .sysclk(100.MHz())
            .pclk1(50.MHz())
            .pclk2(100.MHz()),
    );
    let sysclk_hz = rcc.clocks.sysclk().raw();

    let mut fail = 0u32;

    let gpioa = dp.GPIOA.split(&mut rcc);
    let gpiob = dp.GPIOB.split(&mut rcc);

    // 1. GPIO output (PA1) + input (PA2 expected high via --gpio-in GPIOA:2:1)
    let mut led = gpioa.pa1.into_push_pull_output();
    let btn = gpioa.pa2.into_floating_input();
    led.set_high();
    led.set_low();
    led.set_high();
    if btn.is_low() {
        fail |= 1 << 0;
    }

    // 2. USART1 TX/RX @ 115200
    let tx_pin = gpioa.pa9.into_alternate();
    let rx_pin = gpioa.pa10.into_alternate();
    let (mut tx, mut rx) = Serial::new(
        dp.USART1,
        (tx_pin, rx_pin),
        SerialConfig::default().baudrate(115_200.bps()),
        &mut rcc,
    )
    .unwrap()
    .split();
    let _ = tx.write_str("HAL_F411:");
    let mut rx_buf = [0u8; 2];
    for slot in &mut rx_buf {
        let mut tries = 200_000u32;
        loop {
            match rx.read() {
                Ok(b) => {
                    *slot = b;
                    break;
                }
                Err(nb::Error::WouldBlock) => {
                    tries = tries.saturating_sub(1);
                    if tries == 0 {
                        fail |= 1 << 1;
                        break;
                    }
                }
                Err(_) => {
                    fail |= 1 << 1;
                    break;
                }
            }
        }
    }
    if rx_buf != *b"OK" {
        fail |= 1 << 2;
    }
    let _ = tx.write_str("RX=");
    let _ = core::str::from_utf8(&rx_buf).map(|s| tx.write_str(s));

    // 3. SPI1 master loopback (xor 0xFF)
    let sck = gpioa.pa5.into_alternate();
    let miso = gpioa.pa6.into_alternate();
    let mosi = gpioa.pa7.into_alternate();
    let mut spi = Spi::new(
        dp.SPI1,
        (Some(sck), Some(miso), Some(mosi)),
        Mode {
            polarity: Polarity::IdleLow,
            phase: Phase::CaptureOnFirstTransition,
        },
        4.MHz(),
        &mut rcc,
    );
    let mut spi_buf = [0xA5u8, 0x5A, 0x12, 0x34];
    let _ = spi.transfer_in_place(&mut spi_buf);
    if spi_buf != [0x5Au8, 0xA5, 0xED, 0xCB] {
        fail |= 1 << 3;
    }

    // 4. I2C1 master write (SSD1306 @ 0x3C)
    let scl = gpiob.pb6.into_alternate_open_drain();
    let sda = gpiob.pb7.into_alternate_open_drain();
    let mut i2c = dp.I2C1.i2c((scl, sda), 100.kHz(), &mut rcc);
    if i2c.write(0x3Cu8, &[0x00, 0xAF]).is_err() {
        fail |= 1 << 4;
    }
    if i2c.write(0x3Cu8, &[0x40, 0xAA, 0x55, 0xFF]).is_err() {
        fail |= 1 << 4;
    }

    // 5. SysTick delay (1 ms)
    let mut delay = cp.SYST.delay(&rcc.clocks);
    delay.delay_ms(1u32);

    if fail == 0 {
        let _ = tx.write_str(":PASS\n");
    } else {
        let _ = write!(tx, ":FAIL={fail:#x}\n");
    }
    finish(fail, sysclk_hz);
}
