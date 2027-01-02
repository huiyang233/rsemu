#![no_std]
#![no_main]

//! Isolated TIM2 (1 ms period vs RM0383 2x APB1 timer clock) and EXTI0 (SWIER + post-run edge)
//! diagnostic binary for STM32F411CE. Avoids hardware FPU instructions so TIM2/EXTI0 complete
//! cleanly even when `rsemu-cpu-interp::arm_m` lacks VFP decoding.

use core::fmt::Write;
use core::sync::atomic::{AtomicU32, Ordering};
use cortex_m::asm;
use cortex_m_rt::{entry, exception, ExceptionFrame};
use panic_halt as _;
use stm32f4xx_hal::pac::{self, interrupt};
use stm32f4xx_hal::prelude::*;
use stm32f4xx_hal::rcc::Config;
use stm32f4xx_hal::serial::{Config as SerialConfig, Serial};

const MAILBOX_ADDR: *mut u32 = 0x2001_FF00 as *mut u32;
const PASS_MAGIC: u32 = 0xCAFE_4113;
const FAULT_MAGIC: u32 = 0xDEAD_FA01;

static TIM2_IRQS: AtomicU32 = AtomicU32::new(0);
static EXTI0_IRQS: AtomicU32 = AtomicU32::new(0);
static SYSTICK_MS: AtomicU32 = AtomicU32::new(0);

#[inline(never)]
fn write_mailbox(magic: u32, info: u32, tim_irqs: u32, exti_irqs: u32) {
    unsafe {
        core::ptr::write_volatile(MAILBOX_ADDR, magic);
        core::ptr::write_volatile(MAILBOX_ADDR.add(1), info);
        core::ptr::write_volatile(MAILBOX_ADDR.add(2), tim_irqs);
        core::ptr::write_volatile(MAILBOX_ADDR.add(3), exti_irqs);
    }
}

#[exception]
fn SysTick() {
    SYSTICK_MS.fetch_add(1, Ordering::Relaxed);
}

#[interrupt]
fn TIM2() {
    let tim2 = unsafe { &*pac::TIM2::ptr() };
    if tim2.sr().read().uif().bit_is_set() {
        tim2.sr().modify(|_, w| w.uif().clear());
        TIM2_IRQS.fetch_add(1, Ordering::Relaxed);
    }
}

#[interrupt]
fn EXTI0() {
    let exti = unsafe { &*pac::EXTI::ptr() };
    if exti.pr().read().pr0().bit_is_set() {
        exti.pr().write(|w| w.pr0().clear_bit_by_one());
        let c = EXTI0_IRQS.fetch_add(1, Ordering::Relaxed) + 1;
        unsafe {
            core::ptr::write_volatile(MAILBOX_ADDR.add(3), c);
        }
    }
}

#[exception]
unsafe fn HardFault(_ef: &ExceptionFrame) -> ! {
    write_mailbox(
        FAULT_MAGIC,
        0xDEAD_0001,
        TIM2_IRQS.load(Ordering::Relaxed),
        EXTI0_IRQS.load(Ordering::Relaxed),
    );
    loop {
        asm::wfi();
    }
}

#[entry]
fn main() -> ! {
    let dp = pac::Peripherals::take().unwrap();
    let mut cp = cortex_m::Peripherals::take().unwrap();

    // HSE 8 MHz -> PLL 100 MHz (APB1 = 50 MHz, APB2 = 100 MHz)
    let mut rcc = dp.RCC.freeze(
        Config::hse(8.MHz())
            .sysclk(100.MHz())
            .pclk1(50.MHz())
            .pclk2(100.MHz()),
    );

    let gpioa = dp.GPIOA.split(&mut rcc);
    let tx_pin = gpioa.pa9.into_alternate();
    let rx_pin = gpioa.pa10.into_alternate();
    let (mut tx, _rx) = Serial::new(
        dp.USART1,
        (tx_pin, rx_pin),
        SerialConfig::default().baudrate(115_200.bps()),
        &mut rcc,
    )
    .unwrap()
    .split();

    // Configure SysTick for 1 ms tick using HCLK (100 MHz)
    let hclk_hz = rcc.clocks.hclk().raw();
    cp.SYST
        .set_clock_source(cortex_m::peripheral::syst::SystClkSource::Core);
    cp.SYST.set_reload(hclk_hz / 1_000 - 1);
    cp.SYST.clear_current();
    cp.SYST.enable_interrupt();
    cp.SYST.enable_counter();

    let mut fail = 0u32;

    // 1. EXTI0 rising edge (PA0)
    let _pa0 = gpioa.pa0.into_floating_input();
    let rcc_reg = unsafe { &*pac::RCC::ptr() };
    rcc_reg.apb2enr().modify(|_, w| w.syscfgen().set_bit());
    dp.SYSCFG
        .exticr1()
        .modify(|_, w| unsafe { w.exti0().bits(0) });
    dp.EXTI.rtsr().modify(|_, w| w.tr0().set_bit());
    dp.EXTI.ftsr().modify(|_, w| w.tr0().clear_bit());
    dp.EXTI.imr().modify(|_, w| w.mr0().set_bit());
    unsafe {
        pac::NVIC::unmask(pac::Interrupt::EXTI0);
    }

    dp.EXTI.swier().write(|w| w.swier0().set_bit());
    asm::dsb();
    asm::isb();
    for _ in 0..32 {
        if EXTI0_IRQS.load(Ordering::Relaxed) >= 1 {
            break;
        }
        asm::nop();
    }
    let exti_sw = EXTI0_IRQS.load(Ordering::Relaxed);
    if exti_sw < 1 {
        fail |= 1 << 0;
    }

    // 2. TIM2 1 ms periodic IRQ (RM0383: APB1=/2 => TIM2CLK = 2 * PCLK1 = 100 MHz)
    let pclk1_hz = rcc.clocks.pclk1().raw();
    let tim2_clk_hz = if pclk1_hz < hclk_hz {
        pclk1_hz * 2
    } else {
        pclk1_hz
    };
    rcc_reg.apb1enr().modify(|_, w| w.tim2en().set_bit());
    rcc_reg.apb1rstr().modify(|_, w| w.tim2rst().set_bit());
    rcc_reg.apb1rstr().modify(|_, w| w.tim2rst().clear_bit());

    let psc = (tim2_clk_hz / 1_000_000).saturating_sub(1);
    dp.TIM2.psc().write(|w| unsafe { w.bits(psc) });
    dp.TIM2.arr().write(|w| unsafe { w.bits(1_000 - 1) });
    dp.TIM2.egr().write(|w| w.ug().set_bit());
    dp.TIM2.sr().write(|w| w.uif().clear());
    dp.TIM2.dier().modify(|_, w| w.uie().set_bit());
    unsafe {
        pac::NVIC::unmask(pac::Interrupt::TIM2);
    }
    let ms_start = SYSTICK_MS.load(Ordering::Relaxed);
    dp.TIM2.cr1().modify(|_, w| w.cen().set_bit());

    // Wait for 10 SysTick ms, compare against TIM2 IRQ count
    while SYSTICK_MS.load(Ordering::Relaxed).wrapping_sub(ms_start) < 10 {
        asm::wfi();
    }
    let tim_10ms = TIM2_IRQS.load(Ordering::Relaxed);
    let ms_elapsed = SYSTICK_MS.load(Ordering::Relaxed).wrapping_sub(ms_start);
    // Tolerance: 10 ms at 1 kHz => expect 9..=11 IRQs (strict <= ±10% / ±1 tick)
    if !(9..=11).contains(&tim_10ms) {
        fail |= 1 << 1;
    }

    let _ = write!(
        tx,
        "HAL_F411_TIM_EXTI:MS={ms_elapsed}:TIM10={tim_10ms}:TIMCLK={tim2_clk_hz}:EXTI={exti_sw}:"
    );
    if fail == 0 {
        let _ = tx.write_str("PASS\n");
    } else {
        let _ = write!(tx, "FAIL={fail:#x}\n");
    }

    let (magic, info) = if fail == 0 {
        (PASS_MAGIC, 0x03)
    } else {
        (0xDEAD_0000 | (fail & 0xFFFF), fail)
    };
    write_mailbox(
        magic,
        info,
        TIM2_IRQS.load(Ordering::Relaxed),
        EXTI0_IRQS.load(Ordering::Relaxed),
    );

    loop {
        write_mailbox(
            magic,
            info,
            TIM2_IRQS.load(Ordering::Relaxed),
            EXTI0_IRQS.load(Ordering::Relaxed),
        );
        asm::wfi();
    }
}
