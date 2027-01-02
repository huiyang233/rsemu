//! Dual-core Xtensa LX7 SMP integration tests for ESP32-S3 (`configs/soc/esp32/esp32s3.json`):
//! 1. `esp32s3_smp_spinlock_counter_stress` — S32C1I spinlock + shared DRAM counter stress.
//! 2. `esp32s3_smp_bidirectional_ipi_ping_pong` — 5-round Core 0 <-> Core 1 IPI ping-pong.
//! 3. `esp32s3_smp_concurrent_windowed_recursion` — Concurrent CALL8/ENTRY/RETW recursion with
//!    isolated per-core VECBASE Window Overflow/Underflow handlers.
//! 4. `esp32s3_smp_core1_halt_restart_and_uart` — Live Core 1 halt, Core 0 heartbeat continuity,
//!    Core 1 restart at a new entry address, and UART0 output from both tasks.

use std::path::Path;
use std::sync::{Arc, Mutex};

use rsemu_core::{UartDevice, ms_to_ps};
use rsemu_soc::{BoardDevices, CpuEngine, SocBuilder};

const ESP32S3_SOC_MANIFEST: &str = "../../configs/soc/esp32/esp32s3.json";

// ESP32-S3 special register numbers (matching Xtensa LX7 architecture).
const SR_SCOMPARE1: u8 = 12;
const SR_INTENABLE: u8 = 228;
const SR_VECBASE: u8 = 231;
const SR_PRID: u8 = 235;

// ESP32-S3 peripheral addresses (TRM: SYSTEM_CPU_INTR_FROM_CPU_0..3 at 0x30..0x3C).
const UART0_BASE: u32 = 0x6000_0000;
const SYSTEM_FROM_CPU_0: u32 = 0x600C_0030;
const SYSTEM_FROM_CPU_1: u32 = 0x600C_0034;
const INTC_CORE0_BASE: u32 = 0x600C_2000;
const INTC_CORE1_BASE: u32 = 0x600C_2800;
const IRQ_FROM_CPU_0: u32 = 79;
const IRQ_FROM_CPU_1: u32 = 80;

struct CaptureUart(Arc<Mutex<Vec<u8>>>);

impl UartDevice for CaptureUart {
    fn on_tx(&mut self, byte: u8) {
        if let Ok(mut buf) = self.0.lock() {
            buf.push(byte);
        }
    }
    fn poll_rx(&mut self) -> Option<u8> {
        None
    }
    fn reset(&mut self) {}
}

fn load_esp32s3(uart_out: Option<Arc<Mutex<Vec<u8>>>>) -> rsemu_core::SimMachine {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join(ESP32S3_SOC_MANIFEST);
    let config = SocBuilder::load_config(&manifest).expect("load esp32s3.json");
    assert_eq!(config.cores, 2, "esp32s3 must be dual-core");

    let mut devices = BoardDevices::default();
    if let Some(buf) = uart_out {
        devices
            .uarts
            .insert("UART0".into(), Box::new(CaptureUart(buf)));
    }

    let (machine, _handles) =
        SocBuilder::build_with_engine(&config, None, devices, CpuEngine::Interp)
            .expect("build esp32s3");
    assert_eq!(machine.core_count(), 2);
    machine
}

fn read_u32(machine: &rsemu_core::SimMachine, addr: u32) -> u32 {
    let mut buf = [0u8; 4];
    machine
        .read_mem(u64::from(addr), &mut buf)
        .expect("read_mem u32");
    u32::from_le_bytes(buf)
}

fn write_u32(machine: &mut rsemu_core::SimMachine, addr: u32, val: u32) {
    machine
        .address_space_mut()
        .load_bytes(u64::from(addr), &val.to_le_bytes())
        .expect("load_bytes u32");
}

fn load_lits(machine: &mut rsemu_core::SimMachine, addr: u32, words: &[u32]) {
    let mut bytes = Vec::with_capacity(words.len() * 4);
    for &w in words {
        bytes.extend_from_slice(&w.to_le_bytes());
    }
    machine
        .address_space_mut()
        .load_bytes(u64::from(addr), &bytes)
        .expect("load_lits");
}

// --- Minimal Xtensa LX7 instruction encoders ---

fn xt_entry(s: u8, frame_bytes: u16) -> [u8; 3] {
    let imm12 = frame_bytes >> 3;
    let w = ((imm12 as u32) << 12) | ((s as u32) << 8) | (3 << 4) | 0x06;
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

fn xt_retw_n() -> [u8; 2] {
    // op0=0xD, r=15, s=0, t=1
    0xF01Du16.to_le_bytes()
}

fn xt_call8(pc: u32, target: u32) -> [u8; 3] {
    let pc_aligned = pc & !3;
    let imm18 = (target.wrapping_sub(pc_aligned).wrapping_sub(4) >> 2) & 0x3_FFFF;
    let w = (imm18 << 6) | (2 << 4) | 0x05;
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

fn xt_l32r(t: u8, pc: u32, lit_addr: u32) -> [u8; 3] {
    let base = (pc.wrapping_add(3)) & !3;
    let imm16 = ((lit_addr.wrapping_sub(base)) >> 2) as u16;
    let w = ((imm16 as u32) << 8) | ((t as u32) << 4) | 0x01;
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

fn xt_l8ui(t: u8, s: u8, imm8: u8) -> [u8; 3] {
    let w = ((imm8 as u32) << 16) | ((s as u32) << 8) | ((t as u32) << 4) | 0x02;
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

fn xt_l32i(t: u8, s: u8, imm8_words: u8) -> [u8; 3] {
    let w = ((imm8_words as u32) << 16) | (2 << 12) | ((s as u32) << 8) | ((t as u32) << 4) | 0x02;
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

fn xt_s32i(t: u8, s: u8, imm8_words: u8) -> [u8; 3] {
    let w = ((imm8_words as u32) << 16) | (6 << 12) | ((s as u32) << 8) | ((t as u32) << 4) | 0x02;
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

fn xt_s32c1i(t: u8, s: u8, imm8_words: u8) -> [u8; 3] {
    let w = ((imm8_words as u32) << 16) | (14 << 12) | ((s as u32) << 8) | ((t as u32) << 4) | 0x02;
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

fn xt_l32e(t: u8, s: u8, off: i32) -> [u8; 3] {
    let r = ((off + 64) >> 2) as u32;
    let w = (9u32 << 16) | (r << 12) | ((s as u32) << 8) | ((t as u32) << 4);
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

fn xt_s32e(t: u8, s: u8, off: i32) -> [u8; 3] {
    let r = ((off + 64) >> 2) as u32;
    let w = (4u32 << 20) | (9u32 << 16) | (r << 12) | ((s as u32) << 8) | ((t as u32) << 4);
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

fn xt_add(r: u8, s: u8, t: u8) -> [u8; 3] {
    let w = (8u32 << 20) | ((r as u32) << 12) | ((s as u32) << 8) | ((t as u32) << 4);
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

fn xt_addi(t: u8, s: u8, imm8: i8) -> [u8; 3] {
    let w = ((imm8 as u8 as u32) << 16) | (12 << 12) | ((s as u32) << 8) | ((t as u32) << 4) | 0x02;
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

fn xt_addi_n(r: u8, s: u8, imm: u8) -> [u8; 2] {
    // imm=1..15 encodes +imm; imm=0 encodes -1.
    let w = ((r as u16) << 12) | ((s as u16) << 8) | ((imm as u16) << 4) | 0x0B;
    w.to_le_bytes()
}

fn xt_mov_n(t: u8, s: u8) -> [u8; 2] {
    let w = ((s as u16) << 8) | ((t as u16) << 4) | 0x0D;
    w.to_le_bytes()
}

fn xt_movi_n(s: u8, imm7: u8) -> [u8; 2] {
    let hi3 = (imm7 >> 4) & 0x7;
    let lo4 = imm7 & 0xF;
    let w = ((lo4 as u16) << 12) | ((s as u16) << 8) | ((hi3 as u16) << 4) | 0x0C;
    w.to_le_bytes()
}

fn xt_movi(t: u8, imm12: u16) -> [u8; 3] {
    let s = ((imm12 >> 8) & 0xF) as u32;
    let imm8 = (imm12 & 0xFF) as u32;
    let w = (imm8 << 16) | (10 << 12) | (s << 8) | ((t as u32) << 4) | 0x02;
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

fn xt_beqz_n(s: u8, offset: u8) -> [u8; 2] {
    let imm6 = offset - 4;
    let hi2 = (imm6 >> 4) & 0x3;
    let lo4 = imm6 & 0xF;
    let w = ((lo4 as u16) << 12) | ((s as u16) << 8) | (0b10 << 6) | ((hi2 as u16) << 4) | 0x0C;
    w.to_le_bytes()
}

fn xt_bnez_n(s: u8, offset: u8) -> [u8; 2] {
    let imm6 = offset - 4;
    let hi2 = (imm6 >> 4) & 0x3;
    let lo4 = imm6 & 0xF;
    let w = ((lo4 as u16) << 12) | ((s as u16) << 8) | (0b11 << 6) | ((hi2 as u16) << 4) | 0x0C;
    w.to_le_bytes()
}

fn xt_beqz(s: u8, offset: i32) -> [u8; 3] {
    let imm12 = ((offset - 4) & 0xFFF) as u32;
    let w = (imm12 << 12) | ((s as u32) << 8) | (1 << 4) | 0x06;
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

fn xt_bnez(s: u8, offset: i32) -> [u8; 3] {
    let imm12 = ((offset - 4) & 0xFFF) as u32;
    let w = (imm12 << 12) | ((s as u32) << 8) | (5 << 4) | 0x06;
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

fn xt_bne(s: u8, t: u8, offset: i32) -> [u8; 3] {
    let imm8 = ((offset - 4) & 0xFF) as u32;
    let w = (imm8 << 16) | (9 << 12) | ((s as u32) << 8) | ((t as u32) << 4) | 0x07;
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

fn xt_j(offset: i32) -> [u8; 3] {
    let imm18 = ((offset - 4) & 0x3_FFFF) as u32;
    let w = (imm18 << 6) | 0x06;
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

fn xt_rsr(t: u8, sr: u8) -> [u8; 3] {
    let w = (3u32 << 16) | ((sr as u32) << 8) | ((t as u32) << 4);
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

fn xt_wsr(t: u8, sr: u8) -> [u8; 3] {
    let w = (1u32 << 20) | (3u32 << 16) | ((sr as u32) << 8) | ((t as u32) << 4);
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

fn xt_rfe() -> [u8; 3] {
    [0x00, 0x30, 0x00]
}

fn xt_rfwo() -> [u8; 3] {
    [0x00, 0x34, 0x00]
}

fn xt_rfwu() -> [u8; 3] {
    [0x00, 0x35, 0x00]
}

fn xt_waiti(level: u8) -> [u8; 3] {
    let w = (7u32 << 12) | ((level as u32 & 0xF) << 8);
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

/// Builds a shared `emit_uart_str` sequence writing a null-terminated string at `msg_addr` to
/// `UART0`, then storing `flag_val` at `flag_addr`, then sleeping on `WAITI 0`.
fn build_uart_and_flag_task(
    entry: u32,
    lit_addr: u32,
    msg_addr: u32,
    flag_addr: u32,
    flag_val: u8,
) -> (Vec<u8>, Vec<u32>) {
    let mut code = Vec::new();
    // a2 = UART0_BASE, a3 = msg_addr
    code.extend_from_slice(&xt_l32r(2, entry + code.len() as u32, lit_addr));
    code.extend_from_slice(&xt_l32r(3, entry + code.len() as u32, lit_addr + 4));
    let loop_pc = entry + code.len() as u32;
    code.extend_from_slice(&xt_l8ui(4, 3, 0));
    code.extend_from_slice(&xt_beqz_n(4, 10)); // skip s32i(3) + addi.n(2) + j(3) = 8 -> +2=10
    code.extend_from_slice(&xt_s32i(4, 2, 0));
    code.extend_from_slice(&xt_addi_n(3, 3, 1));
    let j_pc = entry + code.len() as u32;
    code.extend_from_slice(&xt_j(loop_pc as i32 - j_pc as i32));
    // done:
    code.extend_from_slice(&xt_l32r(5, entry + code.len() as u32, lit_addr + 8));
    code.extend_from_slice(&xt_movi_n(6, flag_val));
    code.extend_from_slice(&xt_s32i(6, 5, 0));
    code.extend_from_slice(&xt_waiti(0));
    (code, vec![UART0_BASE, msg_addr, flag_addr])
}

/// Installs Window Overflow/Underflow 4/8/12 exception vectors at `vecbase`, with per-core
/// overflow/underflow instrumentation counters incremented inside `WindowOverflow8` and
/// `WindowUnderflow8`.
fn install_window_vectors(
    machine: &mut rsemu_core::SimMachine,
    vecbase: u32,
    lit_addr: u32,
    of_counter_addr: u32,
    uf_counter_addr: u32,
) {
    load_lits(machine, lit_addr, &[of_counter_addr, uf_counter_addr]);

    // WindowOverflow4 (+0x000)
    let mut of4 = Vec::new();
    of4.extend_from_slice(&xt_s32e(0, 5, -16));
    of4.extend_from_slice(&xt_s32e(1, 5, -12));
    of4.extend_from_slice(&xt_s32e(2, 5, -8));
    of4.extend_from_slice(&xt_s32e(3, 5, -4));
    of4.extend_from_slice(&xt_rfwo());
    assert!(of4.len() <= 0x40);
    machine
        .address_space_mut()
        .load_bytes(u64::from(vecbase), &of4)
        .expect("load of4");

    // WindowUnderflow4 (+0x040)
    let mut uf4 = Vec::new();
    uf4.extend_from_slice(&xt_l32e(0, 5, -16));
    uf4.extend_from_slice(&xt_l32e(1, 5, -12));
    uf4.extend_from_slice(&xt_l32e(2, 5, -8));
    uf4.extend_from_slice(&xt_l32e(3, 5, -4));
    uf4.extend_from_slice(&xt_rfwu());
    assert!(uf4.len() <= 0x40);
    machine
        .address_space_mut()
        .load_bytes(u64::from(vecbase + 0x040), &uf4)
        .expect("load uf4");

    // WindowOverflow8 (+0x080): save a0..a7 first, then bump of_counter using clobberable a0/a2.
    let of8_base = vecbase + 0x080;
    let mut of8 = Vec::new();
    of8.extend_from_slice(&xt_s32e(0, 9, -16));
    of8.extend_from_slice(&xt_l32e(0, 1, -12));
    of8.extend_from_slice(&xt_s32e(1, 9, -12));
    of8.extend_from_slice(&xt_s32e(2, 9, -8));
    of8.extend_from_slice(&xt_s32e(3, 9, -4));
    of8.extend_from_slice(&xt_s32e(4, 0, -32));
    of8.extend_from_slice(&xt_s32e(5, 0, -28));
    of8.extend_from_slice(&xt_s32e(6, 0, -24));
    of8.extend_from_slice(&xt_s32e(7, 0, -20));
    of8.extend_from_slice(&xt_l32r(0, of8_base + of8.len() as u32, lit_addr));
    of8.extend_from_slice(&xt_l32i(2, 0, 0));
    of8.extend_from_slice(&xt_addi_n(2, 2, 1));
    of8.extend_from_slice(&xt_s32i(2, 0, 0));
    of8.extend_from_slice(&xt_rfwo());
    assert!(of8.len() <= 0x40, "of8 too large: {} bytes", of8.len());
    machine
        .address_space_mut()
        .load_bytes(u64::from(of8_base), &of8)
        .expect("load of8");

    // WindowUnderflow8 (+0x0C0): bump uf_counter first using clobberable a0/a2, then restore a0..a7.
    let uf8_base = vecbase + 0x0C0;
    let mut uf8 = Vec::new();
    uf8.extend_from_slice(&xt_l32r(0, uf8_base + uf8.len() as u32, lit_addr + 4));
    uf8.extend_from_slice(&xt_l32i(2, 0, 0));
    uf8.extend_from_slice(&xt_addi_n(2, 2, 1));
    uf8.extend_from_slice(&xt_s32i(2, 0, 0));
    uf8.extend_from_slice(&xt_l32e(0, 9, -16));
    uf8.extend_from_slice(&xt_l32e(1, 9, -12));
    uf8.extend_from_slice(&xt_l32e(2, 9, -8));
    uf8.extend_from_slice(&xt_l32e(7, 1, -12));
    uf8.extend_from_slice(&xt_l32e(3, 9, -4));
    uf8.extend_from_slice(&xt_l32e(4, 7, -32));
    uf8.extend_from_slice(&xt_l32e(5, 7, -28));
    uf8.extend_from_slice(&xt_l32e(6, 7, -24));
    uf8.extend_from_slice(&xt_l32e(7, 7, -20));
    uf8.extend_from_slice(&xt_rfwu());
    assert!(uf8.len() <= 0x40, "uf8 too large: {} bytes", uf8.len());
    machine
        .address_space_mut()
        .load_bytes(u64::from(uf8_base), &uf8)
        .expect("load uf8");

    // WindowOverflow12 (+0x100)
    let mut of12 = Vec::new();
    of12.extend_from_slice(&xt_s32e(0, 13, -16));
    of12.extend_from_slice(&xt_l32e(0, 1, -12));
    of12.extend_from_slice(&xt_s32e(1, 13, -12));
    of12.extend_from_slice(&xt_s32e(2, 13, -8));
    of12.extend_from_slice(&xt_s32e(3, 13, -4));
    for (reg, off) in [
        (4, -48),
        (5, -44),
        (6, -40),
        (7, -36),
        (8, -32),
        (9, -28),
        (10, -24),
        (11, -20),
    ] {
        of12.extend_from_slice(&xt_s32e(reg, 0, off));
    }
    of12.extend_from_slice(&xt_rfwo());
    assert!(of12.len() <= 0x40);
    machine
        .address_space_mut()
        .load_bytes(u64::from(vecbase + 0x100), &of12)
        .expect("load of12");

    // WindowUnderflow12 (+0x140)
    let mut uf12 = Vec::new();
    uf12.extend_from_slice(&xt_l32e(0, 13, -16));
    uf12.extend_from_slice(&xt_l32e(1, 13, -12));
    uf12.extend_from_slice(&xt_l32e(2, 13, -8));
    uf12.extend_from_slice(&xt_l32e(11, 1, -12));
    uf12.extend_from_slice(&xt_l32e(3, 13, -4));
    for (reg, off) in [
        (4, -48),
        (5, -44),
        (6, -40),
        (7, -36),
        (8, -32),
        (9, -28),
        (10, -24),
        (11, -20),
    ] {
        uf12.extend_from_slice(&xt_l32e(reg, 11, off));
    }
    uf12.extend_from_slice(&xt_rfwu());
    assert!(uf12.len() <= 0x40);
    machine
        .address_space_mut()
        .load_bytes(u64::from(vecbase + 0x140), &uf12)
        .expect("load uf12");
}

#[test]
fn esp32s3_smp_spinlock_counter_stress() {
    let mut machine = load_esp32s3(None);

    let shared_base = 0x3FC9_0000u32;
    let lock_addr = shared_base;
    let counter_addr = shared_base + 4;
    let prid0_addr = shared_base + 8;
    let prid1_addr = shared_base + 12;
    let done0_addr = shared_base + 16;
    let done1_addr = shared_base + 20;

    // Initialize shared state (sentinels for PRID so writing 0 by Core 0 is observable).
    write_u32(&mut machine, lock_addr, 0);
    write_u32(&mut machine, counter_addr, 0);
    write_u32(&mut machine, prid0_addr, 0xFFFF_FFFF);
    write_u32(&mut machine, prid1_addr, 0xFFFF_FFFF);
    write_u32(&mut machine, done0_addr, 0);
    write_u32(&mut machine, done1_addr, 0);

    // Shared program run simultaneously on Core 0 and Core 1 (differentiated by RSR PRID).
    let entry = 0x4037_8000u32;
    let lit = 0x4037_7E00u32;
    load_lits(&mut machine, lit, &[shared_base]);

    let mut code = Vec::new();
    code.extend_from_slice(&xt_l32r(2, entry + code.len() as u32, lit)); // a2 = shared_base
    code.extend_from_slice(&xt_rsr(3, SR_PRID)); // a3 = PRID (0 or 1)
    code.extend_from_slice(&xt_movi(4, 200)); // a4 = 200 iterations
    code.extend_from_slice(&xt_movi_n(5, 0)); // a5 = 0
    code.extend_from_slice(&xt_movi_n(6, 1)); // a6 = 1
    code.extend_from_slice(&xt_wsr(5, SR_SCOMPARE1)); // SCOMPARE1 = 0

    // loop:
    let loop_pc = entry + code.len() as u32;
    // acquire:
    let acq_pc = entry + code.len() as u32;
    code.extend_from_slice(&xt_mov_n(7, 6)); // a7 = 1
    code.extend_from_slice(&xt_s32c1i(7, 2, 0)); // CAS lock: 0 -> 1
    let bnez_acq_pc = entry + code.len() as u32;
    code.extend_from_slice(&xt_bnez(7, acq_pc as i32 - bnez_acq_pc as i32));
    // critical section: counter += 1
    code.extend_from_slice(&xt_l32i(8, 2, 1));
    code.extend_from_slice(&xt_addi_n(8, 8, 1));
    code.extend_from_slice(&xt_s32i(8, 2, 1));
    // release lock
    code.extend_from_slice(&xt_s32i(5, 2, 0));
    // i -= 1; if i != 0 goto loop
    code.extend_from_slice(&xt_addi_n(4, 4, 0)); // -1
    let bnez_loop_pc = entry + code.len() as u32;
    code.extend_from_slice(&xt_bnez(4, loop_pc as i32 - bnez_loop_pc as i32));

    // Record per-core PRID (0xCDCD on Core 0, 0xABCD on Core 1; bit 13 selects core) and done flag.
    code.extend_from_slice(&[0x30, 0x9D, 0x04]); // extui a9, a3, 13, 1 (verified via xtensa-esp32s3-elf-as)
    code.extend_from_slice(&xt_bnez_n(9, 11)); // skip s32i(3) + s32i(3) + waiti(3) = 9 -> +2=11
    code.extend_from_slice(&xt_s32i(3, 2, 2)); // prid0 = 0xCDCD
    code.extend_from_slice(&xt_s32i(6, 2, 4)); // done0 = 1
    code.extend_from_slice(&xt_waiti(0));
    // is_core1:
    code.extend_from_slice(&xt_s32i(3, 2, 3)); // prid1 = 0xABCD
    code.extend_from_slice(&xt_s32i(6, 2, 5)); // done1 = 1
    code.extend_from_slice(&xt_waiti(0));

    machine
        .address_space_mut()
        .load_bytes(u64::from(entry), &code)
        .expect("load spinlock code");

    machine.reset().expect("reset esp32s3");
    machine
        .start_core(1, Some(u64::from(entry)))
        .expect("start core 1");

    for _ in 0..200 {
        let _ = machine.step_quantum(2_000).expect("step");
        if read_u32(&machine, done0_addr) == 1 && read_u32(&machine, done1_addr) == 1 {
            break;
        }
    }

    assert_eq!(read_u32(&machine, done0_addr), 1, "core 0 did not finish");
    assert_eq!(read_u32(&machine, done1_addr), 1, "core 1 did not finish");
    assert_eq!(
        read_u32(&machine, prid0_addr),
        0x0000_CDCD,
        "core 0 PRID mismatch"
    );
    assert_eq!(
        read_u32(&machine, prid1_addr),
        0x0000_ABCD,
        "core 1 PRID mismatch"
    );
    assert_eq!(
        read_u32(&machine, lock_addr),
        0,
        "spinlock must be released"
    );
    assert_eq!(
        read_u32(&machine, counter_addr),
        400,
        "shared counter must equal 200 + 200 with zero lost updates"
    );
}

#[test]
fn esp32s3_smp_bidirectional_ipi_ping_pong() {
    let mut machine = load_esp32s3(None);

    let shared_addr = 0x3FC9_0000u32;
    let c0_rounds_addr = 0x3FC9_0004u32;
    let c1_rounds_addr = 0x3FC9_0008u32;
    let done_addr = 0x3FC9_000Cu32;
    let c1_ready_addr = 0x3FC9_0010u32;

    for off in [0, 4, 8, 12, 16] {
        write_u32(&mut machine, shared_addr + off, 0);
    }

    let c0_entry = 0x4037_8000u32;
    let c0_lit = 0x4037_7E00u32;
    let c0_vecbase = 0x4037_A000u32;
    let c0_isr = c0_vecbase + 0x340;
    let c0_isr_lit = c0_vecbase + 0x200;

    let c1_entry = 0x4037_9000u32;
    let c1_lit = 0x4037_8E00u32;
    let c1_vecbase = 0x4037_B000u32;
    let c1_isr = c1_vecbase + 0x340;
    let c1_isr_lit = c1_vecbase + 0x200;

    let c1_map_from_cpu0 = INTC_CORE1_BASE + IRQ_FROM_CPU_0 * 4;
    let c0_map_from_cpu1 = INTC_CORE0_BASE + IRQ_FROM_CPU_1 * 4;

    // Core 0 main: set VECBASE, map source 79 on Core 1 -> line 0 and source 80 on Core 0 -> line 1,
    // enable line 1 (INTENABLE=2), wait for Core 1 ready, trigger round 1, loop on WAITI 0.
    load_lits(
        &mut machine,
        c0_lit,
        &[
            c0_vecbase,
            c1_map_from_cpu0,
            c0_map_from_cpu1,
            c1_ready_addr,
            SYSTEM_FROM_CPU_0,
        ],
    );
    let mut c0 = Vec::new();
    c0.extend_from_slice(&xt_l32r(2, c0_entry + c0.len() as u32, c0_lit));
    c0.extend_from_slice(&xt_wsr(2, SR_VECBASE));
    // Map FROM_CPU_INTR0 (79) on Core 1 matrix to CPU line 0 (L1).
    c0.extend_from_slice(&xt_l32r(2, c0_entry + c0.len() as u32, c0_lit + 4));
    c0.extend_from_slice(&xt_movi_n(3, 0));
    c0.extend_from_slice(&xt_s32i(3, 2, 0));
    // Map FROM_CPU_INTR1 (80) on Core 0 matrix to CPU line 1 (L1).
    c0.extend_from_slice(&xt_l32r(2, c0_entry + c0.len() as u32, c0_lit + 8));
    c0.extend_from_slice(&xt_movi_n(3, 1));
    c0.extend_from_slice(&xt_s32i(3, 2, 0));
    // Enable CPU line 1 on Core 0.
    c0.extend_from_slice(&xt_movi_n(3, 2));
    c0.extend_from_slice(&xt_wsr(3, SR_INTENABLE));
    // Wait until Core 1 signals ready.
    c0.extend_from_slice(&xt_l32r(2, c0_entry + c0.len() as u32, c0_lit + 12));
    let wait_ready_pc = c0_entry + c0.len() as u32;
    c0.extend_from_slice(&xt_l32i(3, 2, 0));
    let beqz_ready_pc = c0_entry + c0.len() as u32;
    c0.extend_from_slice(&xt_beqz(3, wait_ready_pc as i32 - beqz_ready_pc as i32));
    // Kick Core 1 via SYSTEM + 0x28 = 1.
    c0.extend_from_slice(&xt_l32r(2, c0_entry + c0.len() as u32, c0_lit + 16));
    c0.extend_from_slice(&xt_movi_n(3, 1));
    c0.extend_from_slice(&xt_s32i(3, 2, 0));
    // Sleep loop waiting for FROM_CPU_INTR1 wakeups.
    let c0_wait_pc = c0_entry + c0.len() as u32;
    c0.extend_from_slice(&xt_waiti(0));
    let c0_j_pc = c0_entry + c0.len() as u32;
    c0.extend_from_slice(&xt_j(c0_wait_pc as i32 - c0_j_pc as i32));

    // Core 0 ISR (VECBASE + 0x340): clear SYSTEM+0x2C, shared += 1, c0_rounds += 1,
    // if c0_rounds < 5 trigger SYSTEM+0x28 else done = 1, RFE.
    load_lits(
        &mut machine,
        c0_isr_lit,
        &[shared_addr, SYSTEM_FROM_CPU_0, SYSTEM_FROM_CPU_1],
    );
    let mut isr0 = Vec::new();
    isr0.extend_from_slice(&xt_l32r(2, c0_isr + isr0.len() as u32, c0_isr_lit));
    isr0.extend_from_slice(&xt_l32r(4, c0_isr + isr0.len() as u32, c0_isr_lit + 8)); // 0x600C_002C
    isr0.extend_from_slice(&xt_movi_n(5, 0));
    isr0.extend_from_slice(&xt_s32i(5, 4, 0)); // clear FROM_CPU_INTR1
    isr0.extend_from_slice(&xt_l32i(3, 2, 0));
    isr0.extend_from_slice(&xt_addi_n(3, 3, 1)); // shared += 1
    isr0.extend_from_slice(&xt_s32i(3, 2, 0));
    isr0.extend_from_slice(&xt_l32i(6, 2, 1));
    isr0.extend_from_slice(&xt_addi_n(6, 6, 1)); // c0_rounds += 1
    isr0.extend_from_slice(&xt_s32i(6, 2, 1));
    isr0.extend_from_slice(&xt_movi_n(7, 5));
    // bne a6, a7, send_next (skip movi_n(2) + s32i(3) + j(3) = 8 -> +3=11)
    isr0.extend_from_slice(&xt_bne(6, 7, 11));
    isr0.extend_from_slice(&xt_movi_n(5, 1));
    isr0.extend_from_slice(&xt_s32i(5, 2, 3)); // done = 1
    isr0.extend_from_slice(&xt_j(11)); // skip l32r(3) + movi_n(2) + s32i(3) = 8 -> +3=11
    // send_next:
    isr0.extend_from_slice(&xt_l32r(4, c0_isr + isr0.len() as u32, c0_isr_lit + 4)); // 0x600C_0028
    isr0.extend_from_slice(&xt_movi_n(5, 1));
    isr0.extend_from_slice(&xt_s32i(5, 4, 0)); // trigger FROM_CPU_INTR0
    // end_isr:
    isr0.extend_from_slice(&xt_rfe());

    // Core 1 main: set VECBASE, enable line 0 (INTENABLE=1), signal c1_ready=1, loop on WAITI 0.
    load_lits(&mut machine, c1_lit, &[c1_vecbase, c1_ready_addr]);
    let mut c1 = Vec::new();
    c1.extend_from_slice(&xt_l32r(2, c1_entry + c1.len() as u32, c1_lit));
    c1.extend_from_slice(&xt_wsr(2, SR_VECBASE));
    c1.extend_from_slice(&xt_movi_n(3, 1));
    c1.extend_from_slice(&xt_wsr(3, SR_INTENABLE));
    c1.extend_from_slice(&xt_l32r(2, c1_entry + c1.len() as u32, c1_lit + 4));
    c1.extend_from_slice(&xt_s32i(3, 2, 0)); // c1_ready = 1
    let c1_wait_pc = c1_entry + c1.len() as u32;
    c1.extend_from_slice(&xt_waiti(0));
    let c1_j_pc = c1_entry + c1.len() as u32;
    c1.extend_from_slice(&xt_j(c1_wait_pc as i32 - c1_j_pc as i32));

    // Core 1 ISR (VECBASE + 0x340): shared += 10, c1_rounds += 1, clear SYSTEM+0x28,
    // trigger SYSTEM+0x2C, RFE.
    load_lits(
        &mut machine,
        c1_isr_lit,
        &[shared_addr, SYSTEM_FROM_CPU_0, SYSTEM_FROM_CPU_1],
    );
    let mut isr1 = Vec::new();
    isr1.extend_from_slice(&xt_l32r(2, c1_isr + isr1.len() as u32, c1_isr_lit));
    isr1.extend_from_slice(&xt_l32i(3, 2, 0));
    isr1.extend_from_slice(&xt_addi_n(3, 3, 10)); // shared += 10
    isr1.extend_from_slice(&xt_s32i(3, 2, 0));
    isr1.extend_from_slice(&xt_l32i(4, 2, 2));
    isr1.extend_from_slice(&xt_addi_n(4, 4, 1)); // c1_rounds += 1
    isr1.extend_from_slice(&xt_s32i(4, 2, 2));
    isr1.extend_from_slice(&xt_l32r(5, c1_isr + isr1.len() as u32, c1_isr_lit + 4)); // 0x600C_0028
    isr1.extend_from_slice(&xt_movi_n(6, 0));
    isr1.extend_from_slice(&xt_s32i(6, 5, 0)); // clear FROM_CPU_INTR0
    isr1.extend_from_slice(&xt_l32r(5, c1_isr + isr1.len() as u32, c1_isr_lit + 8)); // 0x600C_002C
    isr1.extend_from_slice(&xt_movi_n(6, 1));
    isr1.extend_from_slice(&xt_s32i(6, 5, 0)); // trigger FROM_CPU_INTR1
    isr1.extend_from_slice(&xt_rfe());

    machine
        .address_space_mut()
        .load_bytes(u64::from(c0_entry), &c0)
        .expect("c0 code");
    machine
        .address_space_mut()
        .load_bytes(u64::from(c0_isr), &isr0)
        .expect("c0 isr");
    machine
        .address_space_mut()
        .load_bytes(u64::from(c1_entry), &c1)
        .expect("c1 code");
    machine
        .address_space_mut()
        .load_bytes(u64::from(c1_isr), &isr1)
        .expect("c1 isr");

    machine.reset().expect("reset esp32s3");
    machine
        .start_core(1, Some(u64::from(c1_entry)))
        .expect("start core 1");

    for _ in 0..200 {
        let _ = machine.step_quantum(2_000).expect("step");
        if read_u32(&machine, done_addr) == 1 {
            break;
        }
    }

    assert_eq!(read_u32(&machine, done_addr), 1, "ping-pong did not finish");
    assert_eq!(
        read_u32(&machine, c0_rounds_addr),
        5,
        "core 0 round count mismatch"
    );
    assert_eq!(
        read_u32(&machine, c1_rounds_addr),
        5,
        "core 1 round count mismatch"
    );
    assert_eq!(
        read_u32(&machine, shared_addr),
        55,
        "expected 5 * (10 + 1) = 55 from bidirectional IPI ping-pong"
    );
}

#[test]
fn esp32s3_smp_concurrent_windowed_recursion() {
    let mut machine = load_esp32s3(None);

    let res0_addr = 0x3FC9_0000u32;
    let res1_addr = 0x3FC9_0004u32;
    let done0_addr = 0x3FC9_0008u32;
    let done1_addr = 0x3FC9_000Cu32;
    let of0_addr = 0x3FC9_0010u32;
    let uf0_addr = 0x3FC9_0014u32;
    let of1_addr = 0x3FC9_0018u32;
    let uf1_addr = 0x3FC9_001Cu32;

    for off in (0..32).step_by(4) {
        write_u32(&mut machine, res0_addr + off, 0);
    }

    // Separate per-core stacks with initialized caller-SP slot at [root_sp - 12] so spilling
    // window 0 at depth >= 8 writes cleanly into each core's own stack top.
    let c0_stack_top = 0x3FCF_FF00u32;
    let c0_root_sp = 0x3FCF_FE80u32;
    let c1_stack_top = 0x3FCE_FF00u32;
    let c1_root_sp = 0x3FCE_FE80u32;
    write_u32(&mut machine, c0_root_sp - 12, c0_stack_top);
    write_u32(&mut machine, c1_root_sp - 12, c1_stack_top);

    // Distinct per-core VECBASE addresses verify VECBASE isolation across SMP cores.
    let c0_vecbase = 0x4037_A000u32;
    let c1_vecbase = 0x4037_B000u32;
    install_window_vectors(&mut machine, c0_vecbase, 0x4037_9F00, of0_addr, uf0_addr);
    install_window_vectors(&mut machine, c1_vecbase, 0x4037_AF00, of1_addr, uf1_addr);

    // Shared recursive Windowed ABI function `sum(n)` at 0x4037_8800 (4-byte aligned):
    //   sum:     entry  a1, 48
    //            bnez.n a2, recurse
    //            retw.n
    //   recurse: addi   a10, a2, -1
    //            call8  sum
    //            add    a2, a2, a10
    //            retw.n
    let sum_addr = 0x4037_8800u32;
    let mut sum_code = Vec::new();
    sum_code.extend_from_slice(&xt_entry(1, 48));
    sum_code.extend_from_slice(&xt_bnez_n(2, 4)); // skip retw.n (2) -> +2=4
    sum_code.extend_from_slice(&xt_retw_n());
    sum_code.extend_from_slice(&xt_addi(10, 2, -1));
    let call_pc = sum_addr + sum_code.len() as u32;
    sum_code.extend_from_slice(&xt_call8(call_pc, sum_addr));
    sum_code.extend_from_slice(&xt_add(2, 2, 10));
    sum_code.extend_from_slice(&xt_retw_n());
    machine
        .address_space_mut()
        .load_bytes(u64::from(sum_addr), &sum_code)
        .expect("load sum");

    let build_core_stub = |entry: u32,
                           lit: u32,
                           vecbase: u32,
                           root_sp: u32,
                           n: u8,
                           res_addr: u32,
                           done_addr: u32|
     -> (Vec<u8>, Vec<u32>) {
        let mut code = Vec::new();
        code.extend_from_slice(&xt_l32r(2, entry + code.len() as u32, lit)); // vecbase
        code.extend_from_slice(&xt_wsr(2, SR_VECBASE));
        code.extend_from_slice(&xt_l32r(1, entry + code.len() as u32, lit + 4)); // root_sp
        code.extend_from_slice(&xt_movi_n(10, n));
        let cp = entry + code.len() as u32;
        code.extend_from_slice(&xt_call8(cp, sum_addr));
        code.extend_from_slice(&xt_l32r(2, entry + code.len() as u32, lit + 8)); // res_addr
        code.extend_from_slice(&xt_s32i(10, 2, 0));
        code.extend_from_slice(&xt_l32r(3, entry + code.len() as u32, lit + 12)); // done_addr
        code.extend_from_slice(&xt_movi_n(4, 1));
        code.extend_from_slice(&xt_s32i(4, 3, 0));
        code.extend_from_slice(&xt_waiti(0));
        (code, vec![vecbase, root_sp, res_addr, done_addr])
    };

    let c0_entry = 0x4037_8000u32;
    let c0_lit = 0x4037_7E00u32;
    let (c0_code, c0_lits) = build_core_stub(
        c0_entry, c0_lit, c0_vecbase, c0_root_sp, 14, res0_addr, done0_addr,
    );
    load_lits(&mut machine, c0_lit, &c0_lits);
    machine
        .address_space_mut()
        .load_bytes(u64::from(c0_entry), &c0_code)
        .expect("c0 stub");

    let c1_entry = 0x4037_9000u32;
    let c1_lit = 0x4037_8E00u32;
    let (c1_code, c1_lits) = build_core_stub(
        c1_entry, c1_lit, c1_vecbase, c1_root_sp, 16, res1_addr, done1_addr,
    );
    load_lits(&mut machine, c1_lit, &c1_lits);
    machine
        .address_space_mut()
        .load_bytes(u64::from(c1_entry), &c1_code)
        .expect("c1 stub");

    machine.reset().expect("reset esp32s3");
    machine
        .start_core(1, Some(u64::from(c1_entry)))
        .expect("start core 1");

    for _ in 0..200 {
        let _ = machine.step_quantum(2_000).expect("step");
        if read_u32(&machine, done0_addr) == 1 && read_u32(&machine, done1_addr) == 1 {
            break;
        }
    }

    assert_eq!(read_u32(&machine, done0_addr), 1, "core 0 did not finish");
    assert_eq!(read_u32(&machine, done1_addr), 1, "core 1 did not finish");
    assert_eq!(read_u32(&machine, res0_addr), 105, "sum(14) must equal 105");
    assert_eq!(read_u32(&machine, res1_addr), 136, "sum(16) must equal 136");
    let (of0, uf0) = (read_u32(&machine, of0_addr), read_u32(&machine, uf0_addr));
    let (of1, uf1) = (read_u32(&machine, of1_addr), read_u32(&machine, uf1_addr));
    assert!(
        of0 > 0 && uf0 > 0,
        "core 0 window exceptions expected: of={of0} uf={uf0}"
    );
    assert!(
        of1 > 0 && uf1 > 0,
        "core 1 window exceptions expected: of={of1} uf={uf1}"
    );
    assert!(
        of1 > of0,
        "deeper recursion on core 1 should spill more windows: of0={of0} of1={of1}"
    );
}

#[test]
fn esp32s3_smp_core1_halt_restart_and_uart() {
    let uart_out = Arc::new(Mutex::new(Vec::new()));
    let mut machine = load_esp32s3(Some(uart_out.clone()));

    let hb_addr = 0x3FC9_0000u32;
    let flag_addr = 0x3FC9_0004u32;
    write_u32(&mut machine, hb_addr, 0);
    write_u32(&mut machine, flag_addr, 0);

    // Core 0: continuously increments heartbeat counter at 0x3FC9_0000.
    let c0_entry = 0x4037_8000u32;
    let c0_lit = 0x4037_7E00u32;
    load_lits(&mut machine, c0_lit, &[hb_addr]);
    let mut c0 = Vec::new();
    c0.extend_from_slice(&xt_l32r(2, c0_entry + c0.len() as u32, c0_lit));
    let c0_loop = c0_entry + c0.len() as u32;
    c0.extend_from_slice(&xt_l32i(3, 2, 0));
    c0.extend_from_slice(&xt_addi_n(3, 3, 1));
    c0.extend_from_slice(&xt_s32i(3, 2, 0));
    let c0_j = c0_entry + c0.len() as u32;
    c0.extend_from_slice(&xt_j(c0_loop as i32 - c0_j as i32));
    machine
        .address_space_mut()
        .load_bytes(u64::from(c0_entry), &c0)
        .expect("load c0");

    // Core 1 Task A: print "C1_A\n", set flag = 1, waiti 0.
    let task_a_entry = 0x4037_9000u32;
    let task_a_lit = 0x4037_8E00u32;
    let task_a_msg = 0x4037_9100u32;
    let (task_a_code, task_a_lits) =
        build_uart_and_flag_task(task_a_entry, task_a_lit, task_a_msg, flag_addr, 1);
    load_lits(&mut machine, task_a_lit, &task_a_lits);
    machine
        .address_space_mut()
        .load_bytes(u64::from(task_a_entry), &task_a_code)
        .expect("load task A");
    machine
        .address_space_mut()
        .load_bytes(u64::from(task_a_msg), b"C1_A\n\0")
        .expect("load msg A");

    // Core 1 Task B: print "C1_B\n", set flag = 2, waiti 0.
    let task_b_entry = 0x4037_9400u32;
    let task_b_lit = 0x4037_9300u32;
    let task_b_msg = 0x4037_9500u32;
    let (task_b_code, task_b_lits) =
        build_uart_and_flag_task(task_b_entry, task_b_lit, task_b_msg, flag_addr, 2);
    load_lits(&mut machine, task_b_lit, &task_b_lits);
    machine
        .address_space_mut()
        .load_bytes(u64::from(task_b_entry), &task_b_code)
        .expect("load task B");
    machine
        .address_space_mut()
        .load_bytes(u64::from(task_b_msg), b"C1_B\n\0")
        .expect("load msg B");

    machine.reset().expect("reset esp32s3");
    machine
        .start_core(1, Some(u64::from(task_a_entry)))
        .expect("start core 1 task A");

    // Wait for Core 1 Task A to print and raise flag 1.
    for _ in 0..100 {
        let _ = machine.step_quantum(1_000).expect("step");
        if read_u32(&machine, flag_addr) == 1 {
            break;
        }
    }
    assert_eq!(
        read_u32(&machine, flag_addr),
        1,
        "Task A did not set flag 1"
    );
    let text_a = String::from_utf8(uart_out.lock().expect("lock").clone()).expect("utf8");
    assert!(text_a.contains("C1_A\n"), "missing C1_A\\n in {text_a:?}");

    // Halt Core 1 and confirm Core 0 keeps advancing while Core 1's PC/flag stay frozen.
    machine.halt_core(1);
    let hb_before_halt = read_u32(&machine, hb_addr);
    let c1_pc_halted = machine.core_pc(1).expect("core 1 pc");
    for _ in 0..20 {
        let _ = machine.step_quantum(500).expect("step halted");
    }
    let hb_while_halted = read_u32(&machine, hb_addr);
    assert!(
        hb_while_halted > hb_before_halt + 10,
        "Core 0 heartbeat stalled while Core 1 halted: {hb_before_halt} -> {hb_while_halted}"
    );
    assert_eq!(
        machine.core_pc(1),
        Some(c1_pc_halted),
        "halted Core 1 PC must stay frozen"
    );
    assert_eq!(read_u32(&machine, flag_addr), 1, "flag must remain 1");

    // Restart Core 1 at Task B and verify both cores proceed cleanly.
    machine
        .start_core(1, Some(u64::from(task_b_entry)))
        .expect("restart core 1 task B");
    let _ = machine.run_for_ps(ms_to_ps(1)).expect("run 1ms");
    let hb_after_restart = read_u32(&machine, hb_addr);
    assert!(
        hb_after_restart > hb_while_halted,
        "Core 0 heartbeat should keep advancing after Core 1 restart"
    );
    assert_eq!(
        read_u32(&machine, flag_addr),
        2,
        "Core 1 Task B did not set flag 2"
    );
    let text_final = String::from_utf8(uart_out.lock().expect("lock").clone()).expect("utf8");
    assert!(
        text_final.contains("C1_A\n") && text_final.contains("C1_B\n"),
        "expected both C1_A and C1_B in UART output, got {text_final:?}"
    );
}
