use rsemu_core::{
    AccessWidth, AddressSpace, ClockTree, CpuBackend, InterruptController, MemorySegment,
    MmioPeripheral, PendingException, SimContext, SimMachine, StopReason,
};
use rsemu_cpu_interp::{InterpXtensa, XtensaProfile};

const IRAM_BASE: u64 = 0x4008_0000;
const DRAM_BASE: u64 = 0x3FFB_0000;
const CODE_OFF: usize = 0x0400;
const CODE_ADDR: u64 = IRAM_BASE + CODE_OFF as u64;

// Narrow 16-bit instruction encoders.
fn n_l32i(t: u8, s: u8, imm4: u8) -> u16 {
    8 | (u16::from(t) << 4) | (u16::from(s) << 8) | (u16::from(imm4) << 12)
}
fn n_s32i(t: u8, s: u8, imm4: u8) -> u16 {
    9 | (u16::from(t) << 4) | (u16::from(s) << 8) | (u16::from(imm4) << 12)
}
fn n_add(r: u8, s: u8, t: u8) -> u16 {
    10 | (u16::from(t) << 4) | (u16::from(s) << 8) | (u16::from(r) << 12)
}
fn n_addi(r: u8, s: u8, imm4: u8) -> u16 {
    11 | (u16::from(imm4) << 4) | (u16::from(s) << 8) | (u16::from(r) << 12)
}
fn n_movi(s: u8, imm7: i8) -> u16 {
    let v = (imm7 as u8) & 0x7F;
    12 | (u16::from((v >> 4) & 0x7) << 4) | (u16::from(s) << 8) | (u16::from(v & 0xF) << 12)
}
fn n_beqz(s: u8, imm6: u8) -> u16 {
    12 | (u16::from(0x8 | ((imm6 >> 4) & 0x3)) << 4)
        | (u16::from(s) << 8)
        | (u16::from(imm6 & 0xF) << 12)
}
fn n_mov(t: u8, s: u8) -> u16 {
    13 | (u16::from(t) << 4) | (u16::from(s) << 8)
}
fn n_retw() -> u16 {
    0xF01D
}
fn n_break() -> u16 {
    0xF02D
}
fn n_nop() -> u16 {
    0xF03D
}

// Wide 24-bit instruction encoders.
fn rrr(op2: u8, op1: u8, r: u8, s: u8, t: u8) -> u32 {
    (u32::from(op2) << 20)
        | (u32::from(op1) << 16)
        | (u32::from(r) << 12)
        | (u32::from(s) << 8)
        | (u32::from(t) << 4)
}
fn l32r(t: u8, imm16: u16) -> u32 {
    1 | (u32::from(t) << 4) | (u32::from(imm16) << 8)
}
fn lsai(r: u8, s: u8, t: u8, imm8: u8) -> u32 {
    2 | (u32::from(t) << 4) | (u32::from(s) << 8) | (u32::from(r) << 12) | (u32::from(imm8) << 16)
}
fn addi(t: u8, s: u8, imm8: i8) -> u32 {
    lsai(12, s, t, imm8 as u8)
}
fn addmi(t: u8, s: u8, imm8: i8) -> u32 {
    lsai(13, s, t, imm8 as u8)
}
fn l32e(t: u8, s: u8, off: i8) -> u32 {
    let r = (((off as i32) + 64) >> 2) as u8;
    rrr(0, 9, r, s, t)
}
fn s32e(t: u8, s: u8, off: i8) -> u32 {
    let r = (((off as i32) + 64) >> 2) as u8;
    rrr(4, 9, r, s, t)
}
fn rsr(t: u8, sr: u8) -> u32 {
    (3u32 << 16) | (u32::from(sr) << 8) | (u32::from(t) << 4)
}
fn wsr(t: u8, sr: u8) -> u32 {
    (1u32 << 20) | (3u32 << 16) | (u32::from(sr) << 8) | (u32::from(t) << 4)
}
fn xsr(t: u8, sr: u8) -> u32 {
    (6u32 << 20) | (1u32 << 16) | (u32::from(sr) << 8) | (u32::from(t) << 4)
}
fn rur(r: u8, ur: u8) -> u32 {
    rrr(14, 3, r, (ur >> 4) & 0xF, ur & 0xF)
}
fn wur(t: u8, ur: u8) -> u32 {
    rrr(15, 3, (ur >> 4) & 0xF, ur & 0xF, t)
}
fn extui(r: u8, t: u8, sh: u8, width: u8) -> u32 {
    rrr(width - 1, 4 | (sh >> 4), r, sh & 0xF, t)
}
fn slli(r: u8, s: u8, sa: u8) -> u32 {
    let enc = 32 - sa;
    rrr(enc >> 4, 1, r, s, enc & 0xF)
}
fn srai(r: u8, t: u8, sa: u8) -> u32 {
    rrr(2 | (sa >> 4), 1, r, sa & 0xF, t)
}
fn srli(r: u8, t: u8, sa: u8) -> u32 {
    rrr(4, 1, r, sa & 0xF, t)
}
fn ssai(sa: u8) -> u32 {
    rrr(4, 0, 4, sa & 0xF, sa >> 4)
}
fn entry(s: u8, framesize: u16) -> u32 {
    let imm12 = (framesize >> 3) & 0xFFF;
    6 | (3u32 << 4) | (u32::from(s) << 8) | (u32::from(imm12) << 12)
}
fn calln(n: u8, offset_words: i32) -> u32 {
    5 | (u32::from(n & 3) << 4) | (((offset_words as u32) & 0x3_FFFF) << 6)
}
fn jump(offset: i32) -> u32 {
    6 | (((offset as u32) & 0x3_FFFF) << 6)
}
fn loop_op(kind_r: u8, s: u8, imm8: u8) -> u32 {
    6 | (7u32 << 4) | (u32::from(s) << 8) | (u32::from(kind_r) << 12) | (u32::from(imm8) << 16)
}
fn branch_r(r: u8, s: u8, t: u8, imm8: i8) -> u32 {
    7 | (u32::from(t) << 4)
        | (u32::from(s) << 8)
        | (u32::from(r) << 12)
        | (u32::from(imm8 as u8) << 16)
}
fn bi0(m: u8, r: u8, s: u8, imm8: i8) -> u32 {
    6 | (u32::from(2 | (m << 2)) << 4)
        | (u32::from(s) << 8)
        | (u32::from(r) << 12)
        | (u32::from(imm8 as u8) << 16)
}
fn bi1(m: u8, r: u8, s: u8, imm8: i8) -> u32 {
    6 | (u32::from(3 | (m << 2)) << 4)
        | (u32::from(s) << 8)
        | (u32::from(r) << 12)
        | (u32::from(imm8 as u8) << 16)
}
fn rfe() -> u32 {
    0x003000
}
fn rfi(lvl: u8) -> u32 {
    0x003010 | (u32::from(lvl) << 8)
}
fn rfwo() -> u32 {
    0x003400
}
fn rfwu() -> u32 {
    0x003500
}
fn waiti(lvl: u8) -> u32 {
    0x007000 | (u32::from(lvl) << 8)
}
fn rsil(t: u8, lvl: u8) -> u32 {
    0x006000 | (u32::from(lvl) << 8) | (u32::from(t) << 4)
}
fn syscall() -> u32 {
    0x005000
}
fn rotw(imm4: i8) -> u32 {
    rrr(4, 0, 8, 0, (imm4 as u8) & 0xF)
}
fn lsi(ft: u8, s: u8, imm8: u8) -> u32 {
    3 | (u32::from(ft) << 4) | (u32::from(s) << 8) | (u32::from(imm8) << 16)
}
fn ssi(ft: u8, s: u8, imm8: u8) -> u32 {
    3 | (u32::from(ft) << 4) | (u32::from(s) << 8) | (4u32 << 12) | (u32::from(imm8) << 16)
}

struct Asm {
    buf: Vec<u8>,
}

impl Asm {
    fn new() -> Self {
        Self { buf: Vec::new() }
    }
    fn pos(&self) -> usize {
        self.buf.len()
    }
    fn w16(&mut self, insn: u16) -> &mut Self {
        self.buf.extend_from_slice(&insn.to_le_bytes());
        self
    }
    fn w24(&mut self, insn: u32) -> &mut Self {
        let b = insn.to_le_bytes();
        self.buf.extend_from_slice(&b[..3]);
        self
    }
}

fn make_machine(
    iram_data: &[(usize, &[u8])],
    entry_addr: u64,
    profile: XtensaProfile,
) -> SimMachine {
    make_machine_with_intc(
        iram_data,
        entry_addr,
        profile,
        Box::new(TestIntc::default()),
    )
}

fn make_machine_with_intc(
    iram_data: &[(usize, &[u8])],
    entry_addr: u64,
    profile: XtensaProfile,
    intc: Box<dyn InterruptController>,
) -> SimMachine {
    let mut iram = MemorySegment::new("iram", IRAM_BASE, 0x4000, true, true);
    for &(off, bytes) in iram_data {
        iram.data[off..off + bytes.len()].copy_from_slice(bytes);
    }
    let dram = MemorySegment::new("dram", DRAM_BASE, 0x4000, true, false);
    let mut space = AddressSpace::new();
    space.add_segment(iram);
    space.add_segment(dram);
    let mut cpu = InterpXtensa::new(profile).unwrap();
    cpu.reset(&space, entry_addr).unwrap();
    cpu.write_sr(231, IRAM_BASE as u32); // VECBASE = IRAM_BASE
    let mut clocks = ClockTree::new();
    clocks.set_hz("cpu", 240_000_000);
    SimMachine::new(Box::new(cpu), space, intc, clocks, "cpu", entry_addr)
}

#[derive(Default)]
struct TestIntc {
    pending: Option<PendingException>,
    completed: Vec<u32>,
}

impl InterruptController for TestIntc {
    fn raise_irq(&mut self, irq: u32) {
        self.pending = Some(PendingException {
            number: irq,
            priority: 14, // level 1 (15 - 14)
        });
    }
    fn lower_irq(&mut self, _irq: u32) {
        self.pending = None;
    }
    fn next_pending(&self) -> Option<PendingException> {
        self.pending
    }
    fn acknowledge(&mut self, _exc_num: u32) {
        self.pending = None;
    }
    fn complete(&mut self, exc_num: u32) {
        self.completed.push(exc_num);
    }
    fn has_wake_event(&self) -> bool {
        self.pending.is_some()
    }
    fn reset(&mut self) {
        self.pending = None;
        self.completed.clear();
    }
}

#[test]
fn alu_shifts_mul_div_and_narrow() {
    let mut a = Asm::new();
    a.w16(n_movi(2, 10))
        .w16(n_movi(3, -3))
        .w16(n_add(4, 2, 3)) // a4 = 7
        .w16(n_addi(5, 4, 0)) // a5 = 6 (imm4=0 => -1)
        .w16(n_mov(6, 5)) // a6 = 6
        .w16(n_nop())
        .w24(addmi(7, 6, 1)) // a7 = 6 + 256 = 262
        .w24(rrr(8, 2, 8, 7, 2)) // MULL a8 = 262 * 10 = 2620
        .w24(rrr(12, 2, 9, 8, 3)) // QUOU a9 = 2620 / -3u = 0
        .w24(rrr(13, 2, 9, 8, 3)) // QUOS a9 = 2620 / -3 = -873
        .w24(rrr(15, 2, 10, 8, 3)) // REMS a10 = 2620 % -3 = 1
        .w24(slli(11, 2, 4)) // a11 = 10 << 4 = 160
        .w24(srli(12, 11, 2)) // a12 = 160 >> 2 = 40
        .w24(srai(13, 3, 1)) // a13 = -3 >> 1 = -2
        .w24(extui(14, 11, 4, 4)) // a14 = (160 >> 4) & 0xF = 10
        .w24(ssai(8))
        .w24(rrr(8, 1, 15, 2, 7)) // SRC a15 = ((10 << 32) | 262) >> 8 = 0x0A00_0001
        .w24(rrr(2, 3, 2, 11, 0)) // SEXT a2 = sext8(160) = -96
        .w24(rrr(3, 3, 3, 7, 0)) // CLAMPS a3 = clamp8(262) = 127
        .w24(rrr(6, 0, 4, 0, 2)) // NEG a4 = -(-96) = 96
        .w24(rrr(6, 0, 5, 1, 2)) // ABS a5 = abs(-96) = 96
        .w24(rrr(4, 0, 15, 12, 6)) // NSAU a6 = leading_zeros(40) = 26
        .w16(n_break());

    let mut m = make_machine(&[(CODE_OFF, &a.buf)], CODE_ADDR, XtensaProfile::Lx6);
    let (_, reason) = m.run_insns_with_reason(100).unwrap();
    assert_eq!(reason, StopReason::Halted);
    assert_eq!(m.read_reg(4).unwrap(), 96);
    assert_eq!(m.read_reg(5).unwrap(), 96);
    assert_eq!(m.read_reg(6).unwrap(), 26);
    assert_eq!(m.read_reg(7).unwrap(), 262);
    assert_eq!(m.read_reg(8).unwrap(), 2620);
    assert_eq!(m.read_reg(9).unwrap() as i32, -873);
    assert_eq!(m.read_reg(10).unwrap() as i32, 1);
    assert_eq!(m.read_reg(11).unwrap(), 160);
    assert_eq!(m.read_reg(12).unwrap(), 40);
    assert_eq!(m.read_reg(13).unwrap() as i32, -2);
    assert_eq!(m.read_reg(14).unwrap(), 10);
    assert_eq!(m.read_reg(15).unwrap(), 0x0A00_0001);
    assert_eq!(m.read_reg(2).unwrap() as i32, -96);
    assert_eq!(m.read_reg(3).unwrap(), 127);
}

#[test]
fn l32r_pc_relative_and_litbase() {
    let mut a = Asm::new();
    // Place literal pool at CODE_OFF - 4 (0x3FC) for PC-relative L32R.
    a.w24(l32r(2, 0xFFFF)) // a2 = *(0x40080400 - 4) = 0xDEAD_BEEF
        .w24(l32r(3, 0xFFFD)) // a3 = *(0x40080404 - 12) = *(0x400803F8) = LITBASE = 0x4008_1001
        .w24(wsr(3, 5)) // WSR LITBASE, a3
        .w24(l32r(4, 0xFFFF)) // a4 = *(0x4008_1000 - 4) = 0xCAFE_BABE
        .w16(n_break());

    let lit1 = 0xDEAD_BEEFu32.to_le_bytes();
    let lit2 = 0x4008_1001u32.to_le_bytes();
    let lit3 = 0xCAFE_BABEu32.to_le_bytes();
    let mut m = make_machine(
        &[
            (CODE_OFF - 4, &lit1),
            (CODE_OFF - 8, &lit2),
            (0x0FFC, &lit3),
            (CODE_OFF, &a.buf),
        ],
        CODE_ADDR,
        XtensaProfile::Lx7,
    );
    let (_, reason) = m.run_insns_with_reason(32).unwrap();
    assert_eq!(reason, StopReason::Halted);
    assert_eq!(m.read_reg(2).unwrap(), 0xDEAD_BEEF);
    assert_eq!(m.read_reg(4).unwrap(), 0xCAFE_BABE);
}

#[test]
fn hardware_loops_and_b4const() {
    let mut a = Asm::new();
    // Sum 1..=5 using LOOP (imm8 = 2 covers single 3-byte instruction at pc+3..pc+6).
    a.w16(n_movi(2, 5)) // count = 5
        .w16(n_movi(3, 0)) // sum = 0
        .w24(loop_op(8, 2, 2)) // LOOP a2, end (pc+6)
        .w24(addi(3, 3, 1)) // sum += 1 (repeated 5x)
        // LOOPNEZ with a4 = 0 skips body entirely.
        .w16(n_movi(4, 0))
        .w24(loop_op(9, 4, 2)) // LOOPNEZ a4, skip
        .w24(addi(3, 3, 99)) // skipped
        // B4CONST: BEQI a3, 5 (r=5 => B4CONST[5]=5) skips 3-byte addi(5,5,1) (imm8=2 => pc+6).
        .w16(n_movi(5, 0))
        .w24(bi0(0, 5, 3, 2)) // BEQI a3, 5, +6
        .w24(addi(5, 5, 1)) // skipped
        // B4CONSTU: BGEUI a3, 3 (r=3 => B4CONSTU[3]=3) skips 3-byte addi(6,6,1) (imm8=2 => pc+6).
        .w16(n_movi(6, 0))
        .w24(bi1(3, 3, 3, 2)) // BGEUI a3, 3, +6
        .w24(addi(6, 6, 1)) // skipped
        // LOOPGTZ with negative skips body.
        .w16(n_movi(7, -2))
        .w24(loop_op(10, 7, 2))
        .w24(addi(5, 5, 50)) // skipped
        .w16(n_break());

    let mut m = make_machine(&[(CODE_OFF, &a.buf)], CODE_ADDR, XtensaProfile::Lx6);
    let (_, reason) = m.run_insns_with_reason(100).unwrap();
    assert_eq!(reason, StopReason::Halted);
    assert_eq!(m.read_reg(3).unwrap(), 5);
    assert_eq!(m.read_reg(5).unwrap(), 0);
    assert_eq!(m.read_reg(6).unwrap(), 0);
}

#[test]
fn s32c1i_atomic_cas_and_mmio_stop() {
    struct TriggerMmio(u32);
    impl MmioPeripheral for TriggerMmio {
        fn name(&self) -> &str {
            "trigger"
        }
        fn read(&mut self, _off: u64, _w: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
            self.0
        }
        fn write(&mut self, _off: u64, _w: AccessWidth, val: u32, ctx: &mut SimContext<'_>) {
            self.0 = val;
            ctx.request_cpu_stop();
        }
    }

    let dram_ptr = (DRAM_BASE as u32).to_le_bytes();
    let mmio_ptr = 0x5000_0000u32.to_le_bytes();
    let mut b = Asm::new();
    let lit_base = CODE_OFF - 8;
    let l1_pc = CODE_ADDR as u32;
    let l1_imm =
        (((lit_base as i32 - ((l1_pc + 3) & !3) as i32 + IRAM_BASE as i32) >> 2) & 0xFFFF) as u16;
    b.w24(l32r(2, l1_imm)) // a2 = DRAM_BASE
        .w16(n_movi(3, 42))
        .w16(n_s32i(3, 2, 0))
        .w16(n_movi(4, 42))
        .w24(wsr(4, 12))
        .w16(n_movi(5, 77))
        .w24(lsai(14, 2, 5, 0))
        .w16(n_movi(6, 99))
        .w24(lsai(14, 2, 6, 0))
        .w16(n_l32i(7, 2, 0));
    let l2_pc = CODE_ADDR as u32 + b.pos() as u32;
    let l2_imm = ((((lit_base + 4) as i32 - ((l2_pc + 3) & !3) as i32 + IRAM_BASE as i32) >> 2)
        & 0xFFFF) as u16;
    b.w24(l32r(8, l2_imm)).w16(n_s32i(7, 8, 0)).w16(n_break());
    let mut m = make_machine(
        &[
            (lit_base, &dram_ptr),
            (lit_base + 4, &mmio_ptr),
            (CODE_OFF, &b.buf),
        ],
        CODE_ADDR,
        XtensaProfile::Lx6,
    );
    m.address_space_mut()
        .register_peripheral(0x5000_0000, 0x100, Box::new(TriggerMmio(0)));

    let r = m.step_quantum(64).unwrap();
    assert_eq!(r.stop_reason, StopReason::MmioStop);
    assert_eq!(m.read_reg(5).unwrap(), 42);
    assert_eq!(m.read_reg(6).unwrap(), 77);
    assert_eq!(m.read_reg(7).unwrap(), 77);
}

#[test]
fn windowed_abi_deep_recursion_overflow_and_underflow() {
    // Real Xtensa WindowOverflow8 handler at VECBASE + 0x080.
    // Bumps overflow counter at DRAM_BASE + 0x100 using `a0` and `a3` (both already saved to stack).
    let mut of8 = Asm::new();
    of8.w24(s32e(0, 9, -16))
        .w24(l32e(0, 1, -12))
        .w24(s32e(1, 9, -12))
        .w24(s32e(2, 9, -8))
        .w24(s32e(3, 9, -4))
        .w24(s32e(4, 0, -32))
        .w24(s32e(5, 0, -28))
        .w24(s32e(6, 0, -24))
        .w24(s32e(7, 0, -20));
    let of8_lit_off = 0x7Cu32;
    let of8_l32r_pc = 0x80u32 + of8.pos() as u32;
    let of8_l32r_imm =
        (((of8_lit_off as i32 - ((of8_l32r_pc + 3) & !3) as i32) >> 2) & 0xFFFF) as u16;
    of8.w24(l32r(0, of8_l32r_imm))
        .w16(n_l32i(3, 0, 0))
        .w16(n_addi(3, 3, 1))
        .w16(n_s32i(3, 0, 0))
        .w24(rfwo());

    // Real Xtensa WindowUnderflow8 handler at VECBASE + 0x0C0.
    // Bump underflow counter at DRAM_BASE + 0x104 before restoring a0..a7!
    let mut uf8 = Asm::new();
    let uf8_lit_off = 0xBCu32;
    let uf8_l32r_pc = 0xC0u32;
    let uf8_l32r_imm =
        (((uf8_lit_off as i32 - ((uf8_l32r_pc + 3) & !3) as i32) >> 2) & 0xFFFF) as u16;
    uf8.w24(l32r(0, uf8_l32r_imm))
        .w16(n_l32i(1, 0, 0))
        .w16(n_addi(1, 1, 1))
        .w16(n_s32i(1, 0, 0))
        .w24(l32e(0, 9, -16))
        .w24(l32e(1, 9, -12))
        .w24(l32e(2, 9, -8))
        .w24(l32e(3, 9, -4))
        .w24(l32e(7, 1, -12))
        .w24(l32e(4, 7, -32))
        .w24(l32e(5, 7, -28))
        .w24(l32e(6, 7, -24))
        .w24(l32e(7, 7, -20))
        .w24(rfwu());

    // Main code at CODE_OFF (0x400):
    // Sets sp = DRAM_BASE + 0x2000, writes root parent sp at [sp - 12], calls sum(12) with CALL8.
    let mut main = Asm::new();
    let main_lit_off = CODE_OFF as u32 - 4;
    let main_l32r_imm =
        (((main_lit_off as i32 - ((CODE_OFF as u32 + 3) & !3) as i32) >> 2) & 0xFFFF) as u16;
    main.w24(l32r(1, main_l32r_imm)) // a1 = DRAM_BASE + 0x2000
        .w24(addi(2, 1, 64))
        .w24(s32e(2, 1, -12)) // root save area parent sp
        .w16(n_movi(10, 12)); // arg for callee's a2 = 12
    // Place `sum` at CODE_OFF + 0x40 (0x440).
    let call_pc = CODE_ADDR as u32 + main.pos() as u32;
    let sum_pc = CODE_ADDR as u32 + 0x40;
    let call_off = ((sum_pc as i32) - ((call_pc & !3) as i32 + 4)) >> 2;
    main.w24(calln(2, call_off)) // CALL8 sum
        .w16(n_mov(3, 10)) // a3 = result (a10 is callee's a2)
        .w16(n_break());

    // Recursive function `sum(n)` at CODE_OFF + 0x40:
    //   int sum(int n) { if (n == 0) return 0; return n + sum(n - 1); }
    let mut sum = Asm::new();
    sum.w24(entry(1, 32)); // off 0 (3 bytes)
    let beqz_off = sum.pos(); // off 3 (2 bytes)
    sum.w16(n_beqz(2, 0)); // placeholder
    sum.w24(addi(10, 2, -1)); // off 5 (3 bytes)
    let rec_call_off = sum.pos(); // off 8 (3 bytes)
    sum.w24(calln(2, 0)); // placeholder
    sum.w16(n_add(2, 2, 10)); // off 11 (2 bytes)
    let ret_off = sum.pos(); // off 13 (2 bytes)
    sum.w16(n_retw());
    // Patch BEQZ.N -> ret_off: target = pc + imm6 + 4 => imm6 = ret_off - beqz_off - 4.
    let imm6 = (ret_off - beqz_off - 4) as u8;
    sum.buf[beqz_off..beqz_off + 2].copy_from_slice(&n_beqz(2, imm6).to_le_bytes());
    // Patch recursive CALL8 -> sum_pc:
    let rec_call_pc = sum_pc + rec_call_off as u32;
    let rec_off_words = ((sum_pc as i32) - ((rec_call_pc & !3) as i32 + 4)) >> 2;
    let enc = calln(2, rec_off_words).to_le_bytes();
    sum.buf[rec_call_off..rec_call_off + 3].copy_from_slice(&enc[..3]);

    let of_cnt_ptr = (DRAM_BASE as u32 + 0x100).to_le_bytes();
    let uf_cnt_ptr = (DRAM_BASE as u32 + 0x104).to_le_bytes();
    let init_sp = (DRAM_BASE as u32 + 0x2000).to_le_bytes();

    let mut m = make_machine(
        &[
            (0x7C, &of_cnt_ptr),
            (0x80, &of8.buf),
            (0xBC, &uf_cnt_ptr),
            (0xC0, &uf8.buf),
            (CODE_OFF - 4, &init_sp),
            (CODE_OFF, &main.buf),
            (CODE_OFF + 0x40, &sum.buf),
        ],
        CODE_ADDR,
        XtensaProfile::Lx6,
    );

    let (_, reason) = m.run_insns_with_reason(2000).unwrap();
    assert_eq!(reason, StopReason::Halted);
    // sum(12) = 12 * 13 / 2 = 78
    assert_eq!(m.read_reg(3).unwrap(), 78);

    let mut cnt = [0u8; 4];
    m.read_mem(DRAM_BASE + 0x100, &mut cnt).unwrap();
    let of_count = u32::from_le_bytes(cnt);
    m.read_mem(DRAM_BASE + 0x104, &mut cnt).unwrap();
    let uf_count = u32::from_le_bytes(cnt);
    assert!(of_count > 0, "expected real WindowOverflow8 to fire");
    assert_eq!(
        of_count, uf_count,
        "overflow and underflow counts must match"
    );
}

#[test]
fn rotw_and_movsp() {
    let mut a = Asm::new();
    a.w16(n_movi(6, 55)) // a6 = 55
        .w24(rotw(1)) // windowbase += 1 => old a6 is now a2
        .w16(n_mov(3, 2)) // a3 = 55
        .w24(0x001000 | (3 << 8) | (4 << 4)) // MOVSP a4, a3
        .w24(rotw(-1)) // windowbase -= 1 => a4 is now a8
        .w16(n_break());

    let mut m = make_machine(&[(CODE_OFF, &a.buf)], CODE_ADDR, XtensaProfile::Lx6);
    let (_, reason) = m.run_insns_with_reason(32).unwrap();
    assert_eq!(reason, StopReason::Halted);
    assert_eq!(m.read_reg(8).unwrap(), 55);
}

#[test]
fn level1_and_level2_interrupts_and_waiti() {
    // Level 1 handler at VECBASE + 0x340: sets a11 = 11, RFE.
    let mut l1 = Asm::new();
    l1.w16(n_movi(11, 11)).w24(rfe());

    // Level 2 handler at VECBASE + 0x180: sets a12 = 22, RFI 2.
    let mut l2 = Asm::new();
    l2.w16(n_movi(12, 22)).w24(rfi(2));

    // Main code: enable IRQ 5 and 6 in INTENABLE, run WAITI 0, then SYSCALL check -> break.
    let mut main = Asm::new();
    main.w16(n_movi(2, 0x60)) // bits 5 and 6
        .w24(wsr(2, 228)) // WSR INTENABLE, a2
        .w24(rsil(3, 0)) // RSIL a3, 0
        .w24(waiti(0))
        .w24(waiti(0))
        .w16(n_break());

    let mut m = make_machine(
        &[(0x340, &l1.buf), (0x180, &l2.buf), (CODE_OFF, &main.buf)],
        CODE_ADDR,
        XtensaProfile::Lx6,
    );

    // Step until WAITI 0 (WSR INTENABLE yields MmioStop first).
    let r = m.step_quantum(16).unwrap();
    assert_eq!(r.stop_reason, StopReason::MmioStop);
    let r = m.step_quantum(16).unwrap();
    assert_eq!(r.stop_reason, StopReason::Wfi);

    // Raise Level-1 IRQ 5 (priority 14 => level 1).
    m.intc_mut().raise_irq(5);
    let r = m.step_quantum(16).unwrap();
    assert_eq!(r.interrupts_delivered, 1);
    assert_eq!(m.read_reg(11).unwrap(), 11);

    // Now test Level-2 IRQ directly via a custom intc with priority 13 (15 - 13 = level 2).
    struct Lvl2Intc(Option<PendingException>);
    impl InterruptController for Lvl2Intc {
        fn raise_irq(&mut self, irq: u32) {
            self.0 = Some(PendingException {
                number: irq,
                priority: 13,
            });
        }
        fn lower_irq(&mut self, _irq: u32) {
            self.0 = None;
        }
        fn next_pending(&self) -> Option<PendingException> {
            self.0
        }
        fn acknowledge(&mut self, _exc_num: u32) {
            self.0 = None;
        }
        fn complete(&mut self, _exc_num: u32) {}
        fn has_wake_event(&self) -> bool {
            self.0.is_some()
        }
        fn reset(&mut self) {
            self.0 = None;
        }
    }

    let mut m2 = make_machine_with_intc(
        &[(0x180, &l2.buf), (CODE_OFF, &main.buf)],
        CODE_ADDR,
        XtensaProfile::Lx7,
        Box::new(Lvl2Intc(None)),
    );
    let r = m2.step_quantum(16).unwrap();
    assert_eq!(r.stop_reason, StopReason::MmioStop);
    let r = m2.step_quantum(16).unwrap();
    assert_eq!(r.stop_reason, StopReason::Wfi);
    m2.intc_mut().raise_irq(6);
    let r = m2.step_quantum(16).unwrap();
    assert_eq!(r.interrupts_delivered, 1);
    assert_eq!(m2.read_reg(12).unwrap(), 22);
    assert_eq!(r.stop_reason, StopReason::Wfi);
}

#[test]
fn syscall_and_div_by_zero_and_sr_xsr() {
    let mut exc = Asm::new();
    // Save EXCCAUSE into a13, skip faulting 3-byte instruction via EPC1 += 3, RFE.
    exc.w24(rsr(13, 232)) // RSR a13, EXCCAUSE
        .w24(rsr(14, 177)) // RSR a14, EPC1
        .w24(addi(14, 14, 3))
        .w24(wsr(14, 177))
        .w24(rfe());

    let mut main = Asm::new();
    main.w16(n_movi(2, 7))
        .w24(wsr(2, 244)) // WSR MISC0, 7
        .w16(n_movi(3, 9))
        .w24(xsr(3, 244)) // XSR a3, MISC0 => a3=7, MISC0=9
        .w24(rsr(4, 244)) // a4 = 9
        .w24(syscall()) // EXCCAUSE = 1
        .w16(n_mov(5, 13)) // a5 = 1
        .w16(n_movi(6, 0))
        .w24(rrr(12, 2, 7, 2, 6)) // QUOU 7/0 => EXCCAUSE = 6
        .w16(n_mov(8, 13)) // a8 = 6
        .w16(n_break());

    let mut m = make_machine(
        &[(0x340, &exc.buf), (CODE_OFF, &main.buf)],
        CODE_ADDR,
        XtensaProfile::Lx6,
    );
    let (_, reason) = m.run_insns_with_reason(64).unwrap();
    assert_eq!(reason, StopReason::Halted);
    assert_eq!(m.read_reg(3).unwrap(), 7);
    assert_eq!(m.read_reg(4).unwrap(), 9);
    assert_eq!(m.read_reg(5).unwrap(), 1);
    assert_eq!(m.read_reg(8).unwrap(), 6);
}

#[test]
fn fpu_and_boolean_ops() {
    let mut a = Asm::new();
    a.w16(n_movi(2, 3))
        .w16(n_movi(3, 4))
        .w24(rrr(12, 10, 0, 2, 0))
        .w24(rrr(12, 10, 1, 3, 0))
        .w24(rrr(0, 10, 2, 0, 1))
        .w24(rrr(2, 10, 3, 0, 1))
        .w24(rrr(4, 10, 2, 0, 1))
        .w24(rrr(1, 10, 4, 2, 3))
        .w24(rrr(15, 10, 5, 4, 6))
        .w24(rrr(15, 10, 6, 5, 1))
        .w24(rrr(9, 10, 4, 2, 0))
        .w24(rrr(15, 10, 5, 4, 4))
        .w24(rrr(15, 10, 7, 5, 5))
        .w24(rrr(2, 11, 0, 4, 7))
        .w24(rrr(4, 11, 1, 0, 1))
        .w24(rrr(6, 11, 2, 1, 0))
        .w24(rrr(0, 2, 3, 0, 1))
        .w24(rrr(4, 2, 4, 0, 1))
        .w24(rrr(13, 3, 6, 2, 3))
        .w24(rrr(12, 3, 7, 3, 4))
        .w24(bi1(1, 1, 3, 2)) // BT b3, +6 (skips 3-byte addi)
        .w24(addi(6, 6, 99))
        .w24(bi1(1, 0, 4, 2)) // BF b4, +6 (skips 3-byte addi)
        .w24(addi(7, 7, 99))
        .w24(wur(4, 232))
        .w24(rur(8, 232));
    let l_pc = CODE_OFF as u32 + a.pos() as u32;
    let l_imm = ((((CODE_OFF as u32 - 4) as i32 - ((l_pc + 3) & !3) as i32) >> 2) & 0xFFFF) as u16;
    a.w24(l32r(9, l_imm))
        .w24(ssi(2, 9, 0)) // store f2 (19.0)
        .w24(lsi(8, 9, 0)) // load into f8
        .w24(rrr(9, 10, 10, 8, 0)) // TRUNC.S a10, f8, 0 (19)
        .w16(n_break());

    let dram_ptr = (DRAM_BASE as u32).to_le_bytes();
    let mut m = make_machine(
        &[(CODE_OFF - 4, &dram_ptr), (CODE_OFF, &a.buf)],
        CODE_ADDR,
        XtensaProfile::Lx7,
    );
    let (_, reason) = m.run_insns_with_reason(100).unwrap();
    assert_eq!(reason, StopReason::Halted);
    assert_eq!(m.read_reg(4).unwrap(), 19);
    assert_eq!(m.read_reg(5).unwrap(), 7.0f32.to_bits() as u64);
    assert_eq!(m.read_reg(6).unwrap(), 3);
    assert_eq!(m.read_reg(7).unwrap(), 4);
    assert_eq!(m.read_reg(8).unwrap(), 19);
    assert_eq!(m.read_reg(10).unwrap(), 19);
}

#[test]
fn branches_and_bit_branches() {
    let mut a = Asm::new();
    a.w16(n_movi(2, 0b1010))
        .w16(n_movi(3, 0b0101))
        .w16(n_movi(4, 0))
        .w24(branch_r(0, 2, 3, 2)) // BNONE -> taken (pc+6)
        .w24(addi(4, 4, 1))
        .w24(branch_r(4, 2, 2, 2)) // BALL -> taken (pc+6)
        .w24(addi(4, 4, 2))
        .w24(branch_r(14, 2, 3, 2)) // BBSI a2, 3 -> taken (pc+6)
        .w24(addi(4, 4, 4))
        .w24(branch_r(6, 2, 2, 2)) // BBCI a2, 2 -> taken (pc+6)
        .w24(addi(4, 4, 8))
        .w24(jump(2)) // J +6 (skips 3-byte addi(4,4,16))
        .w24(addi(4, 4, 16))
        .w16(n_break());

    let mut m = make_machine(&[(CODE_OFF, &a.buf)], CODE_ADDR, XtensaProfile::Lx6);
    let (_, reason) = m.run_insns_with_reason(32).unwrap();
    assert_eq!(reason, StopReason::Halted);
    assert_eq!(m.read_reg(4).unwrap(), 0);
}

#[test]
fn smp_dual_core_prid_ipi_waiti_and_s32c1i() {
    use rsemu_core::CoreSpec;
    use std::sync::{Arc, Mutex};

    const IPI_ADDR: u64 = 0x5000_0100;
    const CORE1_OFF: usize = 0x0600;
    const CORE1_ADDR: u64 = IRAM_BASE + CORE1_OFF as u64;
    const MAGIC_OLD: u32 = 0x1122_3344;
    const MAGIC_NEW: u32 = 0x5566_7788;

    #[derive(Clone, Default)]
    struct SharedIrq(Arc<Mutex<Option<PendingException>>>);

    impl InterruptController for SharedIrq {
        fn raise_irq(&mut self, irq: u32) {
            *self.0.lock().unwrap() = Some(PendingException {
                number: irq,
                priority: 14, // level 1
            });
        }
        fn lower_irq(&mut self, _irq: u32) {
            *self.0.lock().unwrap() = None;
        }
        fn next_pending(&self) -> Option<PendingException> {
            *self.0.lock().unwrap()
        }
        fn acknowledge(&mut self, _exc_num: u32) {
            *self.0.lock().unwrap() = None;
        }
        fn complete(&mut self, _exc_num: u32) {}
        fn has_wake_event(&self) -> bool {
            self.0.lock().unwrap().is_some()
        }
        fn reset(&mut self) {
            *self.0.lock().unwrap() = None;
        }
    }

    struct IpiMmio(SharedIrq);
    impl MmioPeripheral for IpiMmio {
        fn name(&self) -> &str {
            "ipi"
        }
        fn read(&mut self, _off: u64, _w: AccessWidth, _ctx: &mut SimContext<'_>) -> u32 {
            0
        }
        fn write(&mut self, _off: u64, _w: AccessWidth, val: u32, ctx: &mut SimContext<'_>) {
            self.0.raise_irq(val);
            ctx.request_cpu_stop();
        }
    }

    fn emit_l32r(a: &mut Asm, base_off: usize, lit_off: usize, reg: u8) {
        let pc = base_off as u32 + a.pos() as u32;
        let imm = (((lit_off as i32 - ((pc + 3) & !3) as i32) >> 2) & 0xFFFF) as u16;
        a.w24(l32r(reg, imm));
    }

    fn n_bnez(s: u8, imm6: u8) -> u16 {
        12 | (u16::from(0xC | ((imm6 >> 4) & 0x3)) << 4)
            | (u16::from(s) << 8)
            | (u16::from(imm6 & 0xF) << 12)
    }

    // Core 1 L1 ISR at VECBASE + 0x340: record EXCCAUSE in a12, a11 = 11, and RFE.
    let mut isr = Asm::new();
    isr.w24(rsr(12, 232)).w16(n_movi(11, 11)).w24(rfe());

    // Literal pool before Core 0 (CODE_OFF = 0x400):
    //   0x3F0: DRAM_BASE
    //   0x3F4: IPI_ADDR
    //   0x3F8: MAGIC_OLD
    //   0x3FC: MAGIC_NEW
    let lit_dram = CODE_OFF - 16;
    let lit_ipi = CODE_OFF - 12;
    let lit_old = CODE_OFF - 8;
    let lit_new = CODE_OFF - 4;

    // Core 0: read PRID, write MAGIC_OLD to DRAM[0], wait for Core 1 ready (DRAM[8]),
    // raise Core 1 IRQ 5 via IPI_ADDR, poll completion flag (DRAM[4]), read DRAM[0] into a8.
    let mut c0 = Asm::new();
    c0.w24(rsr(2, 235)); // a2 = PRID (0)
    emit_l32r(&mut c0, CODE_OFF, lit_dram, 3);
    emit_l32r(&mut c0, CODE_OFF, lit_old, 4);
    c0.w16(n_s32i(4, 3, 0)); // DRAM[0] = MAGIC_OLD
    // wait_ready: load DRAM[8]; if nonzero skip J; else J wait_ready
    c0.w16(n_l32i(6, 3, 2));
    c0.w16(n_bnez(6, 1)); // pc+5 -> +2 bytes past 3-byte J
    c0.w24(jump(-8)); // back to n_l32i(6, 3, 2)
    emit_l32r(&mut c0, CODE_OFF, lit_ipi, 5);
    c0.w16(n_movi(6, 5));
    c0.w16(n_s32i(6, 5, 0)); // trigger Core 1 IRQ 5
    // wait_done: load DRAM[4]; if nonzero skip J; else J wait_done
    c0.w16(n_l32i(7, 3, 1));
    c0.w16(n_bnez(7, 1));
    c0.w24(jump(-8));
    c0.w16(n_l32i(8, 3, 0)); // a8 = updated DRAM[0]
    c0.w16(n_break());

    // Core 1: read PRID, enable IRQ 5, signal ready (DRAM[8]=1), WAITI 0,
    // after L1 ISR returns save EXCCAUSE (DRAM[12]), perform S32C1I (MAGIC_OLD -> MAGIC_NEW),
    // set DRAM[4]=1, break.
    let mut c1 = Asm::new();
    c1.w24(rsr(2, 235)); // a2 = PRID (1)
    c1.w16(n_movi(3, 0x20)); // bit 5
    c1.w24(wsr(3, 228)); // WSR INTENABLE, a3
    c1.w24(rsil(4, 0));
    emit_l32r(&mut c1, CORE1_OFF, lit_dram, 5);
    c1.w16(n_movi(6, 1));
    c1.w16(n_s32i(6, 5, 2)); // DRAM[8] = 1 (ready before WAITI)
    c1.w24(waiti(0));
    c1.w16(n_s32i(12, 5, 3)); // DRAM[12] = EXCCAUSE captured by ISR (4 = LEVEL1_INT)
    emit_l32r(&mut c1, CORE1_OFF, lit_old, 6);
    c1.w24(wsr(6, 12)); // WSR SCOMPARE1, MAGIC_OLD
    emit_l32r(&mut c1, CORE1_OFF, lit_new, 7);
    c1.w24(lsai(14, 5, 7, 0)); // S32C1I a7, a5, 0 (old -> a7, mem <- MAGIC_NEW)
    c1.w16(n_movi(8, 1));
    c1.w16(n_s32i(8, 5, 1)); // DRAM[4] = 1 (done)
    c1.w16(n_break());

    let mut iram = MemorySegment::new("iram", IRAM_BASE, 0x4000, true, true);
    iram.data[0x340..0x340 + isr.buf.len()].copy_from_slice(&isr.buf);
    iram.data[lit_dram..lit_dram + 4].copy_from_slice(&(DRAM_BASE as u32).to_le_bytes());
    iram.data[lit_ipi..lit_ipi + 4].copy_from_slice(&(IPI_ADDR as u32).to_le_bytes());
    iram.data[lit_old..lit_old + 4].copy_from_slice(&MAGIC_OLD.to_le_bytes());
    iram.data[lit_new..lit_new + 4].copy_from_slice(&MAGIC_NEW.to_le_bytes());
    iram.data[CODE_OFF..CODE_OFF + c0.buf.len()].copy_from_slice(&c0.buf);
    iram.data[CORE1_OFF..CORE1_OFF + c1.buf.len()].copy_from_slice(&c1.buf);
    let dram = MemorySegment::new("dram", DRAM_BASE, 0x4000, true, false);

    let core1_irq = SharedIrq::default();
    let mut space = AddressSpace::new();
    space.add_segment(iram);
    space.add_segment(dram);
    space.register_peripheral(IPI_ADDR, 0x100, Box::new(IpiMmio(core1_irq.clone())));

    let (mut cpu0, mut cpu1) = InterpXtensa::new_smp_pair(XtensaProfile::Lx6).unwrap();
    cpu0.reset(&space, CODE_ADDR).unwrap();
    cpu1.reset(&space, CORE1_ADDR).unwrap();
    cpu0.write_sr(231, IRAM_BASE as u32);
    cpu1.write_sr(231, IRAM_BASE as u32);

    let mut clocks = ClockTree::new();
    clocks.set_hz("cpu", 240_000_000);
    let mut m = SimMachine::new_smp(
        vec![
            CoreSpec {
                cpu: Box::new(cpu0),
                intc: Box::new(TestIntc::default()),
                entry_addr: CODE_ADDR,
                started: true,
            },
            CoreSpec {
                cpu: Box::new(cpu1),
                intc: Box::new(core1_irq),
                entry_addr: CORE1_ADDR,
                started: true,
            },
        ],
        space,
        clocks,
        "cpu",
    )
    .unwrap();

    let mut finished = false;
    for _ in 0..64 {
        let r = m.step_quantum(64).unwrap();
        if r.stop_reason == StopReason::Halted
            || m.core_read_reg(0, 8).unwrap() == u64::from(MAGIC_NEW)
        {
            finished = true;
            break;
        }
    }
    assert!(finished, "SMP handshake did not complete");
    assert_eq!(
        m.core_read_reg(0, 2).unwrap(),
        0x0000_CDCD,
        "Core 0 PRID must be 0xCDCD (bit 13 = 0)"
    );
    assert_eq!(
        m.core_read_reg(1, 2).unwrap(),
        0x0000_ABCD,
        "Core 1 PRID must be 0xABCD (bit 13 = 1)"
    );
    assert_eq!(
        m.core_read_reg(1, 11).unwrap(),
        11,
        "Core 1 L1 ISR must have executed"
    );
    assert_eq!(m.core_read_reg(1, 7).unwrap(), u64::from(MAGIC_OLD));
    assert_eq!(m.core_read_reg(0, 8).unwrap(), u64::from(MAGIC_NEW));

    let mut word = [0u8; 4];
    m.read_mem(DRAM_BASE, &mut word).unwrap();
    assert_eq!(u32::from_le_bytes(word), MAGIC_NEW);

    let mut done_flag = [0u8; 4];
    m.read_mem(DRAM_BASE + 4, &mut done_flag).unwrap();
    assert_eq!(u32::from_le_bytes(done_flag), 1);

    let mut isr_cause = [0u8; 4];
    m.read_mem(DRAM_BASE + 12, &mut isr_cause).unwrap();
    assert_eq!(
        u32::from_le_bytes(isr_cause),
        4,
        "Core 1 must have woken from WAITI via Level-1 interrupt (EXCCAUSE=4)"
    );
}
