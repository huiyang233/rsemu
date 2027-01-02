#![no_std]
#![no_main]

use core::fmt::Write;
use core::sync::atomic::{AtomicU32, Ordering};
use cortex_m::asm;
use cortex_m_rt::{entry, exception};
use panic_halt as _;
use stm32f4xx_hal::pac::{self, interrupt};
use stm32f4xx_hal::prelude::*;
use stm32f4xx_hal::rcc::Config;
use stm32f4xx_hal::serial::{Config as SerialConfig, Serial};

const MAILBOX_ADDR: *mut u32 = 0x2001_FF00 as *mut u32;
const BB_TEST_WORD_ADDR: u32 = 0x2001_FF80;
const CCMRAM_ADDR: *mut u32 = 0x1000_0000 as *mut u32;
const SRAM_BASE: u32 = 0x2000_0000;
const SRAM_BB_BASE: u32 = 0x2200_0000;

static TIM2_IRQS: AtomicU32 = AtomicU32::new(0);
static EXTI0_IRQS: AtomicU32 = AtomicU32::new(0);
static SYSTICK_IRQS: AtomicU32 = AtomicU32::new(0);
static DMA2_S0_HT_IRQS: AtomicU32 = AtomicU32::new(0);
static DMA2_S0_TC_IRQS: AtomicU32 = AtomicU32::new(0);
static DMA2_S7_HT_IRQS: AtomicU32 = AtomicU32::new(0);
static DMA2_S7_TC_IRQS: AtomicU32 = AtomicU32::new(0);

static FAIL_MASK: AtomicU32 = AtomicU32::new(0);
static ADC_RAW: AtomicU32 = AtomicU32::new(0);

#[inline(always)]
fn bb_sram_alias(addr: u32, bit: u32) -> *mut u32 {
    let byte_off = addr - SRAM_BASE;
    (SRAM_BB_BASE + byte_off * 32 + bit * 4) as *mut u32
}

#[inline(always)]
fn update_mailbox() {
    let fail = FAIL_MASK.load(Ordering::Relaxed);
    let magic = if fail == 0 {
        0xCAFE_F401
    } else {
        0xDEAD_0000 | (fail & 0xFFFF)
    };
    let tim = TIM2_IRQS.load(Ordering::Relaxed);
    let exti = EXTI0_IRQS.load(Ordering::Relaxed);
    let adc = ADC_RAW.load(Ordering::Relaxed);
    let dma_m2m = DMA2_S0_TC_IRQS.load(Ordering::Relaxed);
    let dma_m2p = DMA2_S7_TC_IRQS.load(Ordering::Relaxed);
    unsafe {
        core::ptr::write_volatile(MAILBOX_ADDR.add(0), magic);
        core::ptr::write_volatile(MAILBOX_ADDR.add(1), fail);
        core::ptr::write_volatile(MAILBOX_ADDR.add(2), (tim << 16) | (exti & 0xFFFF));
        core::ptr::write_volatile(
            MAILBOX_ADDR.add(3),
            (adc << 16) | ((dma_m2p & 0xFF) << 8) | (dma_m2m & 0xFF),
        );
    }
}

#[exception]
fn SysTick() {
    SYSTICK_IRQS.fetch_add(1, Ordering::Relaxed);
}

#[exception]
unsafe fn HardFault(_ef: &cortex_m_rt::ExceptionFrame) -> ! {
    unsafe {
        core::ptr::write_volatile(MAILBOX_ADDR.add(0), 0xDEAD_FA01);
        core::ptr::write_volatile(MAILBOX_ADDR.add(1), 0xDEAD_FA01);
    }
    loop {
        asm::wfi();
    }
}

#[interrupt]
fn TIM2() {
    let tim2 = unsafe { &*pac::TIM2::ptr() };
    tim2.sr().modify(|_, w| w.uif().clear());
    TIM2_IRQS.fetch_add(1, Ordering::Relaxed);
}

#[interrupt]
fn EXTI0() {
    let exti = unsafe { &*pac::EXTI::ptr() };
    if exti.pr().read().pr0().bit_is_set() {
        exti.pr().write(|w| w.pr0().clear_bit_by_one());
        EXTI0_IRQS.fetch_add(1, Ordering::Relaxed);
    }
}

#[interrupt]
fn DMA2_STREAM0() {
    let dma2 = unsafe { &*pac::DMA2::ptr() };
    let lisr = dma2.lisr().read().bits();
    let mut clr = 0u32;
    if (lisr & (1 << 4)) != 0 {
        DMA2_S0_HT_IRQS.fetch_add(1, Ordering::Relaxed);
        clr |= 1 << 4;
    }
    if (lisr & (1 << 5)) != 0 {
        DMA2_S0_TC_IRQS.fetch_add(1, Ordering::Relaxed);
        clr |= 1 << 5;
    }
    if clr != 0 {
        dma2.lifcr().write(|w| unsafe { w.bits(clr) });
    }
}

#[interrupt]
fn DMA2_STREAM7() {
    let dma2 = unsafe { &*pac::DMA2::ptr() };
    let hisr = dma2.hisr().read().bits();
    let mut clr = 0u32;
    // Stream 7 is at bit offset 22 in HISR/HIFCR: HTIF7=26, TCIF7=27
    if (hisr & (1 << 26)) != 0 {
        DMA2_S7_HT_IRQS.fetch_add(1, Ordering::Relaxed);
        clr |= 1 << 26;
    }
    if (hisr & (1 << 27)) != 0 {
        DMA2_S7_TC_IRQS.fetch_add(1, Ordering::Relaxed);
        clr |= 1 << 27;
    }
    if clr != 0 {
        dma2.hifcr().write(|w| unsafe { w.bits(clr) });
    }
}

fn test_fpu() -> bool {
    let scb_cpacr = 0xE000_ED88 as *mut u32;
    unsafe {
        let mut cpacr = core::ptr::read_volatile(scb_cpacr);
        if (cpacr & (0xF << 20)) != (0xF << 20) {
            cpacr |= 0xF << 20;
            core::ptr::write_volatile(scb_cpacr, cpacr);
            asm::dsb();
            asm::isb();
        }
        if (core::ptr::read_volatile(scb_cpacr) & (0xF << 20)) != (0xF << 20) {
            return false;
        }
    }
    let a: f32 = core::hint::black_box(3.5);
    let b: f32 = core::hint::black_box(4.0);
    let c: f32 = core::hint::black_box(2.25);
    let mac: f32;
    let div_res: f32;
    let sqrt_res: f32;
    unsafe {
        core::arch::asm!(
            "vmov s0, {a}",
            "vmov s1, {b}",
            "vmov s2, {c}",
            "vmla.f32 s2, s0, s1",   // 2.25 + 3.5*4.0 = 16.25
            "vsqrt.f32 s3, s2",       // sqrt(16.25) ~= 4.0311288
            "vdiv.f32 s4, s2, s0",    // 16.25 / 3.5 ~= 4.642857
            "vmov {mac}, s2",
            "vmov {sqrt_res}, s3",
            "vmov {div_res}, s4",
            a = in(reg) a.to_bits(),
            b = in(reg) b.to_bits(),
            c = in(reg) c.to_bits(),
            mac = out(reg) mac,
            sqrt_res = out(reg) sqrt_res,
            div_res = out(reg) div_res,
            out("s0") _,
            out("s1") _,
            out("s2") _,
            out("s3") _,
            out("s4") _,
        );
    }
    let mac_ok = (mac - 16.25_f32).abs() < 1e-4;
    let sqrt_ok = (sqrt_res - 4.0311289_f32).abs() < 1e-4;
    let div_ok = (div_res - 4.6428571_f32).abs() < 1e-4;
    mac_ok && sqrt_ok && div_ok
}

fn wait_usart_tc(usart1: &pac::usart1::RegisterBlock) {
    for _ in 0..200_000u32 {
        if usart1.sr().read().tc().bit_is_set() {
            break;
        }
        asm::nop();
    }
}

#[entry]
fn main() -> ! {
    let dp = pac::Peripherals::take().unwrap();
    let mut cp = cortex_m::Peripherals::take().unwrap();

    let mut rcc = dp.RCC.freeze(
        Config::hse(8.MHz())
            .sysclk(168.MHz())
            .pclk1(42.MHz())
            .pclk2(84.MHz()),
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

    let mut fail = 0u32;

    // 1. CCMRAM (0x1000_0000) RW check
    let ccm_patterns: [u32; 4] = [0xA5A5_1234, 0x5A5A_4321, 0xDEAD_BEEF, 0x1234_5678];
    let mut ccm_ok = true;
    unsafe {
        for (i, &pat) in ccm_patterns.iter().enumerate() {
            core::ptr::write_volatile(CCMRAM_ADDR.add(i), pat);
        }
        for (i, &pat) in ccm_patterns.iter().enumerate() {
            if core::ptr::read_volatile(CCMRAM_ADDR.add(i)) != pat {
                ccm_ok = false;
            }
        }
    }
    if !ccm_ok {
        fail |= 1 << 0;
    }

    // 2. SRAM Bit-Band (0x2200_0000) check
    let bb_word = BB_TEST_WORD_ADDR as *mut u32;
    let bb_ok = unsafe {
        core::ptr::write_volatile(bb_word, 0);
        core::ptr::write_volatile(bb_sram_alias(BB_TEST_WORD_ADDR, 3), 1);
        core::ptr::write_volatile(bb_sram_alias(BB_TEST_WORD_ADDR, 17), 1);
        let v1 = core::ptr::read_volatile(bb_word);
        core::ptr::write_volatile(bb_sram_alias(BB_TEST_WORD_ADDR, 3), 0);
        let v2 = core::ptr::read_volatile(bb_word);
        v1 == ((1 << 3) | (1 << 17)) && v2 == (1 << 17)
    };
    if !bb_ok {
        fail |= 1 << 1;
    }

    // 3. FPU check
    let fpu_ok = test_fpu();
    if !fpu_ok {
        fail |= 1 << 2;
    }

    // Configure SysTick for 1 ms virtual time base (168 MHz / 1000 = 168_000)
    cp.SYST.set_clock_source(cortex_m::peripheral::syst::SystClkSource::Core);
    cp.SYST.set_reload(168_000 - 1);
    cp.SYST.clear_current();
    cp.SYST.enable_interrupt();
    cp.SYST.enable_counter();

    // 4. TIM2 update IRQ (>= 3 times)
    let rcc_raw = unsafe { &*pac::RCC::ptr() };
    rcc_raw.apb1enr().modify(|_, w| w.tim2en().set_bit());
    let tim2 = unsafe { &*pac::TIM2::ptr() };
    tim2.psc().write(|w| unsafe { w.psc().bits(41) }); // 42 MHz / 42 = 1 MHz
    tim2.arr().write(|w| unsafe { w.arr().bits(999) }); // 1 ms period (0.5 ms if 2x PCLK1)
    tim2.egr().write(|w| w.ug().set_bit());
    tim2.sr().write(|w| w.uif().clear());
    tim2.dier().write(|w| w.uie().set_bit());
    unsafe { pac::NVIC::unmask(pac::Interrupt::TIM2) };
    tim2.cr1().write(|w| w.cen().set_bit());

    let start_tick = SYSTICK_IRQS.load(Ordering::Relaxed);
    while TIM2_IRQS.load(Ordering::Relaxed) < 3
        && SYSTICK_IRQS.load(Ordering::Relaxed).wrapping_sub(start_tick) < 20
    {
        asm::wfi();
    }
    let tim_cnt = TIM2_IRQS.load(Ordering::Relaxed);
    if tim_cnt < 3 {
        fail |= 1 << 3;
    }

    // 5. DMA2 Stream 0 M2M + HT/TC IRQ
    rcc_raw.ahb1enr().modify(|_, w| w.dma2en().set_bit());
    let dma2 = unsafe { &*pac::DMA2::ptr() };
    let mut src_buf = [0u32; 16];
    let mut dst_buf = [0u32; 16];
    for (i, slot) in src_buf.iter_mut().enumerate() {
        *slot = 0x1000_0000 + (i as u32) * 0x0101_0101;
    }
    let s0 = dma2.st(0);
    s0.cr().write(|w| unsafe { w.bits(0) });
    dma2.lifcr().write(|w| unsafe { w.bits(0x3D) });
    s0.par().write(|w| unsafe { w.bits(src_buf.as_ptr() as u32) });
    s0.m0ar().write(|w| unsafe { w.bits(dst_buf.as_mut_ptr() as u32) });
    s0.ndtr().write(|w| unsafe { w.ndt().bits(16) });
    unsafe { pac::NVIC::unmask(pac::Interrupt::DMA2_STREAM0) };
    // DIR=2 (M2M, bits 7:6), PINC=1 (bit 9), MINC=1 (bit 10), PSIZE=2 (word, 12:11), MSIZE=2 (word, 14:13), HTIE (3), TCIE (4), EN (0)
    s0.cr().write(|w| unsafe {
        w.bits((2 << 6) | (1 << 9) | (1 << 10) | (2 << 11) | (2 << 13) | (1 << 3) | (1 << 4) | 1)
    });
    for _ in 0..50_000u32 {
        if DMA2_S0_TC_IRQS.load(Ordering::Relaxed) >= 1 {
            break;
        }
        asm::nop();
    }
    let mut m2m_data_ok = true;
    for i in 0..16 {
        if unsafe { core::ptr::read_volatile(&dst_buf[i]) } != src_buf[i] {
            m2m_data_ok = false;
        }
    }
    let m2m_tc = DMA2_S0_TC_IRQS.load(Ordering::Relaxed);
    let m2m_ht = DMA2_S0_HT_IRQS.load(Ordering::Relaxed);
    if !m2m_data_ok || m2m_tc < 1 || s0.ndtr().read().ndt().bits() != 0 {
        fail |= 1 << 4;
    }
    if m2m_ht < 1 {
        fail |= 1 << 5;
    }

    // 6. DMA2 Stream 7 M2P -> USART1->DR (Channel 4)
    let _ = tx.write_str("HAL_F4_IRQ:");
    let usart1 = unsafe { &*pac::USART1::ptr() };
    wait_usart_tc(usart1);
    let dma_msg: [u8; 4] = *b"DMA!";
    usart1.cr3().modify(|_, w| w.dmat().set_bit());
    let s7 = dma2.st(7);
    s7.cr().write(|w| unsafe { w.bits(0) });
    dma2.hifcr().write(|w| unsafe { w.bits(0x3D << 22) });
    s7.par().write(|w| unsafe { w.bits(usart1.dr().as_ptr() as u32) });
    s7.m0ar().write(|w| unsafe { w.bits(dma_msg.as_ptr() as u32) });
    s7.ndtr().write(|w| unsafe { w.ndt().bits(dma_msg.len() as u16) });
    unsafe { pac::NVIC::unmask(pac::Interrupt::DMA2_STREAM7) };
    // CHSEL=4 (bits 27:25), DIR=1 (M2P, bits 7:6), MINC=1 (bit 10), PSIZE=0, MSIZE=0, HTIE (3), TCIE (4), EN (0)
    s7.cr().write(|w| unsafe {
        w.bits((4 << 25) | (1 << 6) | (1 << 10) | (1 << 3) | (1 << 4) | 1)
    });
    for _ in 0..50_000u32 {
        if DMA2_S7_TC_IRQS.load(Ordering::Relaxed) >= 1 {
            break;
        }
        asm::nop();
    }
    usart1.cr3().modify(|_, w| w.dmat().clear_bit());
    let m2p_tc = DMA2_S7_TC_IRQS.load(Ordering::Relaxed);
    if m2p_tc < 1 || s7.ndtr().read().ndt().bits() != 0 {
        fail |= 1 << 6;
    }

    // 7. ADC1 (F4) single conversion on ch 1 (--adc-in ADC1:1:2048)
    rcc_raw.apb2enr().modify(|_, w| w.adc1en().set_bit());
    let adc1 = unsafe { &*pac::ADC1::ptr() };
    adc1.sqr1().write(|w| unsafe { w.bits(0) }); // L=0 (1 conversion)
    adc1.sqr3().write(|w| unsafe { w.bits(1) }); // SQ1 = channel 1
    adc1.cr2().write(|w| w.adon().set_bit());
    adc1.cr2().modify(|_, w| w.swstart().set_bit());
    let mut eoc_ok = false;
    for _ in 0..100_000u32 {
        if adc1.sr().read().eoc().bit_is_set() {
            eoc_ok = true;
            break;
        }
        asm::nop();
    }
    let adc_val = u32::from(adc1.dr().read().data().bits());
    ADC_RAW.store(adc_val, Ordering::Relaxed);
    if !eoc_ok || adc_val != 2048 {
        fail |= 1 << 7;
    }

    // 8. EXTI0 (SWIER check + leave armed for post-run --exti 0:rising)
    let exti = unsafe { &*pac::EXTI::ptr() };
    exti.imr().modify(|_, w| w.mr0().set_bit());
    exti.rtsr().modify(|_, w| w.tr0().set_bit());
    exti.pr().write(|w| w.pr0().clear_bit_by_one());
    unsafe { pac::NVIC::unmask(pac::Interrupt::EXTI0) };
    exti.swier().write(|w| w.swier0().set_bit());
    for _ in 0..10_000u32 {
        if EXTI0_IRQS.load(Ordering::Relaxed) >= 1 {
            break;
        }
        asm::nop();
    }
    let exti_cnt = EXTI0_IRQS.load(Ordering::Relaxed);
    if exti_cnt < 1 || exti.pr().read().pr0().bit_is_set() {
        fail |= 1 << 8;
    }

    // 9. WFI virtual time check (wait until at least 5 SysTick IRQs)
    let t0 = SYSTICK_IRQS.load(Ordering::Relaxed);
    let mut wfi_guard = 0u32;
    while SYSTICK_IRQS.load(Ordering::Relaxed).wrapping_sub(t0) < 5 && wfi_guard < 50 {
        asm::wfi();
        wfi_guard += 1;
    }
    if SYSTICK_IRQS.load(Ordering::Relaxed).wrapping_sub(t0) < 5 {
        fail |= 1 << 9;
    }

    FAIL_MASK.store(fail, Ordering::Relaxed);
    update_mailbox();

    let _ = write!(
        tx,
        ":TIM={tim_cnt}:DMA={}:HT={m2m_ht}:M2P={m2p_tc}:ADC={adc_val}:EXTI={exti_cnt}:CCM={}:BB={}:FPU={}",
        if (fail & (1 << 4)) == 0 { "OK" } else { "ERR" },
        if ccm_ok { "OK" } else { "ERR" },
        if bb_ok { "OK" } else { "ERR" },
        if fpu_ok { "OK" } else { "ERR" },
    );
    if fail == 0 {
        let _ = tx.write_str(":PASS\n");
    } else {
        let _ = write!(tx, ":FAIL={fail:#x}\n");
    }
    wait_usart_tc(usart1);

    loop {
        update_mailbox();
        asm::wfi();
    }
}
