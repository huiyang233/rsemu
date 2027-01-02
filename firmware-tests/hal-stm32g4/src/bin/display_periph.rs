#![no_std]
#![no_main]

use core::fmt::Write;
use cortex_m::asm;
use cortex_m_rt::{entry, exception, ExceptionFrame};
use embedded_hal::digital::OutputPin;
use embedded_hal::i2c::I2c as _;
use embedded_hal::spi::SpiBus;
use panic_halt as _;
use stm32g4xx_hal::prelude::*;
use stm32g4xx_hal::pwr::PwrExt;
use stm32g4xx_hal::rcc::{Config, PllConfig, PllMDiv, PllNMul, PllRDiv, PllSrc};
use stm32g4xx_hal::serial::FullConfig;
use stm32g4xx_hal::spi::{Mode, Phase, Polarity};
use stm32g4xx_hal::stm32;
use stm32g4xx_hal::time::RateExtU32;

const MAILBOX_ADDR: *mut u32 = 0x2000_7F00 as *mut u32;

fn finish(fail_mask: u32, i2c2_word: u32) -> ! {
    let code = if fail_mask == 0 {
        0xCAFE_0433
    } else {
        0xDEAD_0000 | (fail_mask & 0xFFFF)
    };
    unsafe {
        core::ptr::write_volatile(MAILBOX_ADDR.add(0), code);
        core::ptr::write_volatile(MAILBOX_ADDR.add(1), fail_mask);
        core::ptr::write_volatile(MAILBOX_ADDR.add(2), i2c2_word);
        core::ptr::write_volatile(MAILBOX_ADDR.add(3), 0);
    }
    loop {
        asm::wfi();
    }
}

#[exception]
unsafe fn HardFault(_ef: &ExceptionFrame) -> ! {
    unsafe {
        core::ptr::write_volatile(MAILBOX_ADDR.add(0), 0xDEAD_FA01);
        core::ptr::write_volatile(MAILBOX_ADDR.add(1), 0xDEAD_FA01);
    }
    loop {
        asm::wfi();
    }
}

fn st7789_cmd(
    spi: &mut impl SpiBus<u8>,
    cs: &mut impl OutputPin,
    dc: &mut impl OutputPin,
    cmd: u8,
    data: &[u8],
) {
    let _ = dc.set_low();
    let _ = cs.set_low();
    let _ = spi.write(&[cmd]);
    if !data.is_empty() {
        let _ = dc.set_high();
        let _ = spi.write(data);
    }
    let _ = cs.set_high();
}

#[entry]
fn main() -> ! {
    let dp = stm32::Peripherals::take().unwrap();

    let pwr = dp
        .PWR
        .constrain()
        .vos(stm32g4xx_hal::pwr::VoltageScale::Range1 { enable_boost: true })
        .freeze();
    let mut rcc = dp.RCC.freeze(
        Config::pll().pll_cfg(PllConfig {
            mux: PllSrc::HSI,
            m: PllMDiv::DIV_4,
            n: PllNMul::MUL_85,
            r: Some(PllRDiv::DIV_2),
            q: None,
            p: None,
        }),
        pwr,
    );

    let mut fail = 0u32;

    let gpioa = dp.GPIOA.split(&mut rcc);
    let gpiob = dp.GPIOB.split(&mut rcc);
    let gpioc = dp.GPIOC.split(&mut rcc);
    let gpiof = dp.GPIOF.split(&mut rcc);

    // USART1 logging
    let tx_pin = gpioa.pa9.into_alternate();
    let rx_pin = gpioa.pa10.into_alternate();
    let (mut tx, _rx) = dp
        .USART1
        .usart(
            tx_pin,
            rx_pin,
            FullConfig::default().baudrate(115_200.bps()),
            &mut rcc,
        )
        .unwrap()
        .split();

    // 1. SPI1 (v2) ST7789 init + 16x16 filled rectangle (CS=PA4, DC=PA3)
    let sck = gpioa.pa5.into_alternate();
    let miso = gpioa.pa6.into_alternate();
    let mosi = gpioa.pa7.into_alternate();
    let mut cs = gpioa.pa4.into_push_pull_output();
    let mut dc = gpioa.pa3.into_push_pull_output();
    let _ = cs.set_high();
    let _ = dc.set_high();

    let mut spi = dp.SPI1.spi(
        (sck, miso, mosi),
        Mode {
            polarity: Polarity::IdleLow,
            phase: Phase::CaptureOnFirstTransition,
        },
        8u32.MHz(),
        &mut rcc,
    );

    st7789_cmd(&mut spi, &mut cs, &mut dc, 0x01, &[]); // SWRESET
    st7789_cmd(&mut spi, &mut cs, &mut dc, 0x11, &[]); // SLPOUT
    st7789_cmd(&mut spi, &mut cs, &mut dc, 0x3A, &[0x55]); // COLMOD RGB565
    st7789_cmd(&mut spi, &mut cs, &mut dc, 0x36, &[0x00]); // MADCTL
    st7789_cmd(&mut spi, &mut cs, &mut dc, 0x29, &[]); // DISPON

    // Set window x: 0..15, y: 0..15 (256 pixels)
    st7789_cmd(&mut spi, &mut cs, &mut dc, 0x2A, &[0x00, 0x00, 0x00, 0x0F]);
    st7789_cmd(&mut spi, &mut cs, &mut dc, 0x2B, &[0x00, 0x00, 0x00, 0x0F]);

    let _ = dc.set_low();
    let _ = cs.set_low();
    let _ = spi.write(&[0x2Cu8]); // RAMWR
    let _ = dc.set_high();
    let mut row = [0u8; 32]; // 16 pixels * 2 bytes
    for p in 0..16 {
        let color: u16 = if (p & 1) == 0 { 0xF800 } else { 0x07E0 };
        row[p * 2] = (color >> 8) as u8;
        row[p * 2 + 1] = color as u8;
    }
    for _ in 0..16 {
        if spi.write(&row).is_err() {
            fail |= 1 << 0;
        }
    }
    let _ = cs.set_high();

    // 2. I2C1 (v2) SSD1306 @ 0x3C (PB8=SCL, PB7=SDA)
    let scl1 = gpiob.pb8.into_alternate_open_drain();
    let sda1 = gpiob.pb7.into_alternate_open_drain();
    let mut i2c1 = dp.I2C1.i2c(
        (sda1, scl1),
        stm32g4xx_hal::i2c::Config::new(100u32.kHz()),
        &mut rcc,
    );
    let ssd_cmd = [0x00u8, 0xAE, 0x20, 0x00, 0x8D, 0x14, 0xAF];
    let ssd_data = [0x40u8, 0xAA, 0x55, 0xFF, 0x0F, 0xF0, 0xCC, 0x33, 0xFF];
    if i2c1.write(0x3Cu8, &ssd_cmd).is_err() || i2c1.write(0x3Cu8, &ssd_data).is_err() {
        fail |= 1 << 1;
    }

    // 3. I2C2 (v2) multi-byte read @ 0x50 (PC4=SCL, PF0=SDA)
    let scl2 = gpioc.pc4.into_alternate_open_drain();
    let sda2 = gpiof.pf0.into_alternate_open_drain();
    let mut i2c2 = dp.I2C2.i2c(
        (sda2, scl2),
        stm32g4xx_hal::i2c::Config::new(100u32.kHz()),
        &mut rcc,
    );
    let mut rd = [0u8; 4];
    if i2c2.read(0x50u8, &mut rd).is_err() {
        fail |= 1 << 2;
    }
    if rd != [0x11, 0x22, 0x33, 0x44] {
        fail |= 1 << 3;
    }
    let word = u32::from_be_bytes(rd);

    if fail == 0 {
        let _ = write!(tx, "HAL_G4_DISP:ST7789=OK:SSD1306=OK:I2C2={word:08X}:PASS\n");
    } else {
        let _ = write!(tx, "HAL_G4_DISP:I2C2={word:08X}:FAIL={fail:#x}\n");
    }
    finish(fail, word);
}
