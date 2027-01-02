use rsemu_core::{
    AddressSpace, ClockTree, InterruptController, MemorySegment, PendingException, SimMachine,
    StopReason,
};
use rsemu_cpu_interp::{InterpRiscv32, Riscv32Profile};

const BASE: u64 = 0x4038_0000;
const DATA_ADDR: u32 = 0x4038_1000;
const TRAP_ADDR: u32 = 0x4038_0800;
const WFI: u32 = 0x1050_0073;
const MRET: u32 = 0x3020_0073;

const CANON_NAN: u32 = 0x7FC0_0000;
const SNAN: u32 = 0x7F80_0001;
const QNAN_PAYLOAD: u32 = 0x7FC1_2345;
const POS_INF: u32 = 0x7F80_0000;
const NEG_INF: u32 = 0xFF80_0000;
const POS_ZERO: u32 = 0x0000_0000;
const NEG_ZERO: u32 = 0x8000_0000;
const POS_SUB: u32 = 0x0000_0001;
const NEG_SUB: u32 = 0x8000_0001;

const FLAG_NX: u32 = 1 << 0;
const FLAG_UF: u32 = 1 << 1;
const FLAG_OF: u32 = 1 << 2;
const FLAG_DZ: u32 = 1 << 3;
const FLAG_NV: u32 = 1 << 4;

const RM_RNE: u32 = 0;
const RM_RTZ: u32 = 1;
const RM_RDN: u32 = 2;
const RM_RUP: u32 = 3;
const RM_RMM: u32 = 4;
const RM_DYN: u32 = 7;

struct NullIntc;
impl InterruptController for NullIntc {
    fn raise_irq(&mut self, _irq: u32) {}
    fn lower_irq(&mut self, _irq: u32) {}
    fn next_pending(&self) -> Option<PendingException> {
        None
    }
    fn acknowledge(&mut self, _exc_num: u32) {}
    fn complete(&mut self, _exc_num: u32) {}
    fn has_wake_event(&self) -> bool {
        false
    }
    fn reset(&mut self) {}
}

fn enc_r(funct7: u32, rs2: u32, rs1: u32, funct3: u32, rd: u32, op: u32) -> u32 {
    (funct7 << 25) | (rs2 << 20) | (rs1 << 15) | (funct3 << 12) | (rd << 7) | op
}

fn enc_r4(rs3: u32, rs2: u32, rs1: u32, rm: u32, rd: u32, op: u32) -> u32 {
    (rs3 << 27) | (rs2 << 20) | (rs1 << 15) | (rm << 12) | (rd << 7) | op
}

fn enc_i(imm: i32, rs1: u32, funct3: u32, rd: u32, op: u32) -> u32 {
    (((imm as u32) & 0xFFF) << 20) | (rs1 << 15) | (funct3 << 12) | (rd << 7) | op
}

fn enc_s(imm: i32, rs2: u32, rs1: u32, funct3: u32, op: u32) -> u32 {
    let u = (imm as u32) & 0xFFF;
    ((u >> 5) << 25) | (rs2 << 20) | (rs1 << 15) | (funct3 << 12) | ((u & 0x1F) << 7) | op
}

fn enc_lui(imm_hi: u32, rd: u32) -> u32 {
    (imm_hi & 0xFFFF_F000) | (rd << 7) | 0x37
}

fn enc_csrrw(rd: u32, csr: u32, rs1: u32) -> u32 {
    enc_i(csr as i32, rs1, 1, rd, 0x73)
}

fn enc_csrrs(rd: u32, csr: u32, rs1: u32) -> u32 {
    enc_i(csr as i32, rs1, 2, rd, 0x73)
}

fn enc_csrrwi(rd: u32, csr: u32, uimm: u32) -> u32 {
    enc_i(csr as i32, uimm & 0x1F, 5, rd, 0x73)
}

fn enable_fpu() -> Vec<u32> {
    // lui t0, 0x2000 (mstatus.FS = Initial); csrrs zero, mstatus, t0
    vec![enc_lui(0x2000, 5), enc_csrrs(0, 0x300, 5)]
}

fn load_imm32(rd: u32, val: u32) -> Vec<u32> {
    let lo = ((val as i32) << 20) >> 20;
    let hi = val.wrapping_sub(lo as u32);
    vec![enc_lui(hi, rd), enc_i(lo, rd, 0, rd, 0x13)]
}

fn load_freg(fd: u32, bits: u32) -> Vec<u32> {
    let mut v = load_imm32(28, bits); // t3 = bits
    v.push(enc_r(0x78, 0, 28, 0, fd, 0x53)); // fmv.w.x fd, t3
    v
}

fn fmv_x_w(rd: u32, fs: u32) -> u32 {
    enc_r(0x70, 0, fs, 0, rd, 0x53)
}

fn fclass_s(rd: u32, fs: u32) -> u32 {
    enc_r(0x70, 0, fs, 1, rd, 0x53)
}

fn fadd_s(fd: u32, f1: u32, f2: u32, rm: u32) -> u32 {
    enc_r(0x00, f2, f1, rm, fd, 0x53)
}

fn fsub_s(fd: u32, f1: u32, f2: u32, rm: u32) -> u32 {
    enc_r(0x04, f2, f1, rm, fd, 0x53)
}

fn fmul_s(fd: u32, f1: u32, f2: u32, rm: u32) -> u32 {
    enc_r(0x08, f2, f1, rm, fd, 0x53)
}

fn fdiv_s(fd: u32, f1: u32, f2: u32, rm: u32) -> u32 {
    enc_r(0x0C, f2, f1, rm, fd, 0x53)
}

fn fsqrt_s(fd: u32, f1: u32, rm: u32) -> u32 {
    enc_r(0x2C, 0, f1, rm, fd, 0x53)
}

fn fmadd_s(fd: u32, f1: u32, f2: u32, f3: u32, rm: u32) -> u32 {
    enc_r4(f3, f2, f1, rm, fd, 0x43)
}

fn fmsub_s(fd: u32, f1: u32, f2: u32, f3: u32, rm: u32) -> u32 {
    enc_r4(f3, f2, f1, rm, fd, 0x47)
}

fn fnmsub_s(fd: u32, f1: u32, f2: u32, f3: u32, rm: u32) -> u32 {
    enc_r4(f3, f2, f1, rm, fd, 0x4B)
}

fn fnmadd_s(fd: u32, f1: u32, f2: u32, f3: u32, rm: u32) -> u32 {
    enc_r4(f3, f2, f1, rm, fd, 0x4F)
}

fn fsgnj_s(fd: u32, f1: u32, f2: u32) -> u32 {
    enc_r(0x10, f2, f1, 0, fd, 0x53)
}

fn fsgnjn_s(fd: u32, f1: u32, f2: u32) -> u32 {
    enc_r(0x10, f2, f1, 1, fd, 0x53)
}

fn fsgnjx_s(fd: u32, f1: u32, f2: u32) -> u32 {
    enc_r(0x10, f2, f1, 2, fd, 0x53)
}

fn fmin_s(fd: u32, f1: u32, f2: u32) -> u32 {
    enc_r(0x14, f2, f1, 0, fd, 0x53)
}

fn fmax_s(fd: u32, f1: u32, f2: u32) -> u32 {
    enc_r(0x14, f2, f1, 1, fd, 0x53)
}

fn fle_s(rd: u32, f1: u32, f2: u32) -> u32 {
    enc_r(0x50, f2, f1, 0, rd, 0x53)
}

fn flt_s(rd: u32, f1: u32, f2: u32) -> u32 {
    enc_r(0x50, f2, f1, 1, rd, 0x53)
}

fn feq_s(rd: u32, f1: u32, f2: u32) -> u32 {
    enc_r(0x50, f2, f1, 2, rd, 0x53)
}

fn fcvt_w_s(rd: u32, f1: u32, rm: u32) -> u32 {
    enc_r(0x60, 0, f1, rm, rd, 0x53)
}

fn fcvt_wu_s(rd: u32, f1: u32, rm: u32) -> u32 {
    enc_r(0x60, 1, f1, rm, rd, 0x53)
}

fn fcvt_s_w(fd: u32, r1: u32, rm: u32) -> u32 {
    enc_r(0x68, 0, r1, rm, fd, 0x53)
}

fn fcvt_s_wu(fd: u32, r1: u32, rm: u32) -> u32 {
    enc_r(0x68, 1, r1, rm, fd, 0x53)
}

fn run_words(profile: Riscv32Profile, words: &[u32]) -> (SimMachine, StopReason) {
    run_words_with_trap(profile, words, &[])
}

fn run_words_with_trap(
    profile: Riscv32Profile,
    words: &[u32],
    trap_words: &[u32],
) -> (SimMachine, StopReason) {
    let mut iram = MemorySegment::new("iram", BASE, 0x2000, true, true);
    for (i, &w) in words.iter().enumerate() {
        iram.data[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    let trap_off = (TRAP_ADDR as u64 - BASE) as usize;
    for (i, &w) in trap_words.iter().enumerate() {
        iram.data[trap_off + i * 4..trap_off + i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    let mut space = AddressSpace::new();
    space.add_segment(iram);
    let cpu = InterpRiscv32::new(profile).unwrap();
    let mut clocks = ClockTree::new();
    clocks.set_hz("cpu", 360_000_000);
    let mut m = SimMachine::new(
        Box::new(cpu),
        space,
        Box::new(NullIntc),
        clocks,
        "cpu",
        BASE,
    );
    m.reset().unwrap();
    let r = m.step_quantum(2048).unwrap();
    (m, r.stop_reason)
}

fn run_bytes(profile: Riscv32Profile, code: &[u8]) -> (SimMachine, StopReason) {
    let mut iram = MemorySegment::new("iram", BASE, 0x2000, true, true);
    iram.data[..code.len()].copy_from_slice(code);
    let mut space = AddressSpace::new();
    space.add_segment(iram);
    let cpu = InterpRiscv32::new(profile).unwrap();
    let mut clocks = ClockTree::new();
    clocks.set_hz("cpu", 360_000_000);
    let mut m = SimMachine::new(
        Box::new(cpu),
        space,
        Box::new(NullIntc),
        clocks,
        "cpu",
        BASE,
    );
    m.reset().unwrap();
    let r = m.step_quantum(2048).unwrap();
    (m, r.stop_reason)
}

fn read_reg32(m: &SimMachine, r: u32) -> u32 {
    m.read_reg(r).unwrap() as u32
}

#[test]
fn rv32imafc_misa_and_atomic_support() {
    let mut prog = vec![
        enc_csrrs(10, 0x301, 0),                                 // a0 = misa
        enc_lui(DATA_ADDR, 1),                                   // x1 = DATA_ADDR
        enc_i(42, 0, 0, 2, 0x13),                                // x2 = 42
        enc_s(0, 2, 1, 2, 0x23),                                 // sw x2, 0(x1)
        (0x02 << 27) | (1 << 15) | (2 << 12) | (11 << 7) | 0x2F, // lr.w a1, (x1)
        WFI,
    ];
    let (m, reason) = run_words(Riscv32Profile::Rv32Imafc, &prog);
    assert_eq!(reason, StopReason::Wfi);
    let misa = read_reg32(&m, 10);
    assert_ne!(misa & (1 << 0), 0, "misa.A must be set");
    assert_ne!(misa & (1 << 2), 0, "misa.C must be set");
    assert_ne!(misa & (1 << 5), 0, "misa.F must be set");
    assert_ne!(misa & (1 << 8), 0, "misa.I must be set");
    assert_ne!(misa & (1 << 12), 0, "misa.M must be set");
    assert_eq!(misa >> 30, 1, "misa.MXL must be RV32");
    assert_eq!(read_reg32(&m, 11), 42);

    // Ensure non-F profiles report misa.F = 0 and trap on FP ops.
    prog.clear();
    prog.push(enc_csrrs(10, 0x301, 0));
    let (m_c, _) = run_words(Riscv32Profile::Rv32Imac, &[enc_csrrs(10, 0x301, 0), WFI]);
    assert_eq!(read_reg32(&m_c, 10) & (1 << 5), 0);

    let (_, fault_reason) = run_words(Riscv32Profile::Rv32Imac, &[fadd_s(0, 1, 2, RM_RNE), WFI]);
    assert!(matches!(fault_reason, StopReason::Fault(_)));
}

#[test]
fn rv32f_mstatus_fs_gating_and_dirty_tracking() {
    // Trap handler increments s0, records mcause in s1, advances mepc by 4, mret.
    let trap = [
        enc_i(1, 8, 0, 8, 0x13),   // addi s0, s0, 1
        enc_csrrs(9, 0x342, 0),    // csrr s1, mcause
        enc_csrrs(29, 0x341, 0),   // csrr t4, mepc
        enc_i(4, 29, 0, 29, 0x13), // addi t4, t4, 4
        enc_csrrw(0, 0x341, 29),   // csrw mepc, t4
        MRET,
    ];

    let mut prog = Vec::new();
    prog.extend(load_imm32(5, TRAP_ADDR));
    prog.push(enc_csrrw(0, 0x305, 5)); // mtvec = TRAP_ADDR
    // With FS == Off, all FP ops and FP CSR accesses must trap with mcause = 2.
    prog.push(enc_csrrs(10, 0x003, 0)); // csrr a0, fcsr -> trap 1
    prog.push(fadd_s(0, 1, 2, RM_RNE)); // fadd.s -> trap 2
    prog.push(fclass_s(10, 0)); // fclass.s -> trap 3
    prog.push(enc_i(0, 0, 2, 0, 0x07)); // flw -> trap 4
    prog.push(enc_s(0, 0, 0, 2, 0x27)); // fsw -> trap 5
    // Enable FS = Initial (01 << 13 = 0x2000) and verify SD == 0.
    prog.extend(load_imm32(5, 0x2000));
    prog.push(enc_csrrw(0, 0x300, 5));
    prog.push(enc_csrrs(12, 0x300, 0)); // a2 = mstatus before FP write
    // Write f0 via fmv.w.x -> FS becomes Dirty (0x6000) and SD (bit 31) becomes 1.
    prog.push(enc_r(0x78, 0, 0, 0, 0, 0x53));
    prog.push(enc_csrrs(13, 0x300, 0)); // a3 = mstatus after FP write
    // Set FS = Clean (0x4000), run fmv.x.w and fclass.s -> must stay Clean (SD == 0).
    prog.extend(load_imm32(5, 0x4000));
    prog.push(enc_csrrw(0, 0x300, 5));
    prog.push(fmv_x_w(14, 0));
    prog.push(fclass_s(15, 0));
    prog.push(enc_csrrs(16, 0x300, 0)); // a6 = mstatus after read-only FP ops
    prog.push(WFI);

    let (m, reason) = run_words_with_trap(Riscv32Profile::Rv32Imafc, &prog, &trap);
    assert_eq!(reason, StopReason::Wfi);
    assert_eq!(read_reg32(&m, 8), 5);
    assert_eq!(read_reg32(&m, 9), 2);
    assert_eq!(read_reg32(&m, 12) & (0x3 << 13), 0x2000);
    assert_eq!(read_reg32(&m, 12) & (1 << 31), 0);
    assert_eq!(read_reg32(&m, 13) & (0x3 << 13), 0x6000);
    assert_ne!(read_reg32(&m, 13) & (1 << 31), 0);
    assert_eq!(read_reg32(&m, 16) & (0x3 << 13), 0x4000);
    assert_eq!(read_reg32(&m, 16) & (1 << 31), 0);
}

#[test]
fn rv32f_fcsr_aliasing_and_reserved_rm_traps() {
    let trap = [
        enc_i(1, 8, 0, 8, 0x13), // s0 += 1
        enc_csrrs(9, 0x342, 0),  // s1 = mcause
        enc_csrrs(29, 0x341, 0),
        enc_i(4, 29, 0, 29, 0x13),
        enc_csrrw(0, 0x341, 29),
        MRET,
    ];
    let mut prog = enable_fpu();
    prog.extend(load_imm32(5, TRAP_ADDR));
    prog.push(enc_csrrw(0, 0x305, 5));
    // Write fcsr = 0xFFFF -> masked to 0xFF (frm=7, fflags=0x1F)
    prog.extend(load_imm32(6, 0xFFFF));
    prog.push(enc_csrrw(0, 0x003, 6));
    prog.push(enc_csrrs(10, 0x003, 0)); // a0 = fcsr
    prog.push(enc_csrrs(11, 0x002, 0)); // a1 = frm
    prog.push(enc_csrrs(12, 0x001, 0)); // a2 = fflags
    // Dynamic rounding with frm == 7 must trap (cause 2).
    prog.push(fadd_s(1, 1, 2, RM_DYN));
    // Static reserved rounding modes 5 and 6 must trap (cause 2).
    prog.push(fadd_s(1, 1, 2, 5));
    prog.push(fadd_s(1, 1, 2, 6));
    // Setting frm = RM_RDN (2) clears only frm bits; fflags remains 0x1F.
    prog.push(enc_csrrwi(0, 0x002, RM_RDN));
    prog.push(enc_csrrs(13, 0x003, 0)); // a3 = fcsr == (2 << 5) | 0x1F
    prog.push(enc_csrrwi(0, 0x001, 0x05));
    prog.push(enc_csrrs(14, 0x003, 0)); // a4 = fcsr == (2 << 5) | 0x05
    prog.push(WFI);

    let (m, reason) = run_words_with_trap(Riscv32Profile::Rv32Imafc, &prog, &trap);
    assert_eq!(reason, StopReason::Wfi);
    assert_eq!(read_reg32(&m, 10), 0xFF);
    assert_eq!(read_reg32(&m, 11), 0x07);
    assert_eq!(read_reg32(&m, 12), 0x1F);
    assert_eq!(read_reg32(&m, 8), 3);
    assert_eq!(read_reg32(&m, 9), 2);
    assert_eq!(read_reg32(&m, 13), (RM_RDN << 5) | 0x1F);
    assert_eq!(read_reg32(&m, 14), (RM_RDN << 5) | 0x05);
}

#[test]
fn rv32f_arith_special_values_and_flags() {
    let mut prog = enable_fpu();
    // Load test operands: f1 = 1.5, f2 = 2.5, f3 = -0.0, f4 = +0.0, f5 = +inf, f6 = sNaN, f7 = qNaN
    prog.extend(load_freg(1, 1.5f32.to_bits()));
    prog.extend(load_freg(2, 2.5f32.to_bits()));
    prog.extend(load_freg(3, NEG_ZERO));
    prog.extend(load_freg(4, POS_ZERO));
    prog.extend(load_freg(5, POS_INF));
    prog.extend(load_freg(6, SNAN));
    prog.extend(load_freg(7, QNAN_PAYLOAD));
    prog.extend(load_freg(8, 3.0f32.to_bits()));
    prog.extend(load_freg(9, 2.0f32.to_bits()));
    prog.extend(load_freg(10, (-1.0f32).to_bits()));

    // Normal ops (clear fflags first).
    prog.push(enc_csrrwi(0, 0x001, 0));
    prog.push(fadd_s(11, 1, 2, RM_RNE)); // 4.0
    prog.push(fsub_s(12, 2, 1, RM_RNE)); // 1.0
    prog.push(fmul_s(13, 1, 9, RM_RNE)); // 3.0
    prog.push(fdiv_s(14, 1, 9, RM_RNE)); // 0.75
    prog.push(fsqrt_s(15, 11, RM_RNE)); // 2.0
    prog.push(fsqrt_s(16, 3, RM_RNE)); // sqrt(-0.0) = -0.0
    prog.push(enc_csrrs(10, 0x001, 0)); // a0 = fflags (must be 0)

    // Divide by zero: 1.5 / +0.0 = +inf, DZ.
    prog.push(enc_csrrwi(0, 0x001, 0));
    prog.push(fdiv_s(17, 1, 4, RM_RNE));
    prog.push(enc_csrrs(11, 0x001, 0)); // a1 = DZ

    // 0 * inf = canonical NaN, NV.
    prog.push(enc_csrrwi(0, 0x001, 0));
    prog.push(fmul_s(18, 4, 5, RM_RNE));
    prog.push(enc_csrrs(12, 0x001, 0)); // a2 = NV

    // inf - inf = canonical NaN, NV.
    prog.push(enc_csrrwi(0, 0x001, 0));
    prog.push(fsub_s(19, 5, 5, RM_RNE));
    prog.push(enc_csrrs(13, 0x001, 0)); // a3 = NV

    // sqrt(-1.0) = canonical NaN, NV.
    prog.push(enc_csrrwi(0, 0x001, 0));
    prog.push(fsqrt_s(20, 10, RM_RNE));
    prog.push(enc_csrrs(14, 0x001, 0)); // a4 = NV

    // qNaN + 1.5 = canonical NaN, no flags.
    prog.push(enc_csrrwi(0, 0x001, 0));
    prog.push(fadd_s(21, 7, 1, RM_RNE));
    prog.push(enc_csrrs(15, 0x001, 0)); // a5 = 0

    // sNaN + 1.5 = canonical NaN, NV.
    prog.push(enc_csrrwi(0, 0x001, 0));
    prog.push(fadd_s(22, 6, 1, RM_RNE));
    prog.push(enc_csrrs(16, 0x001, 0)); // a6 = NV

    // 1.0 / 3.0 is inexact (NX).
    prog.push(enc_csrrwi(0, 0x001, 0));
    prog.push(fdiv_s(23, 12, 8, RM_RNE));
    prog.push(enc_csrrs(17, 0x001, 0)); // a7 = NX

    // Move results to integer registers s2..s11.
    prog.push(fmv_x_w(18, 11)); // 4.0
    prog.push(fmv_x_w(19, 12)); // 1.0
    prog.push(fmv_x_w(20, 13)); // 3.0
    prog.push(fmv_x_w(21, 14)); // 0.75
    prog.push(fmv_x_w(22, 15)); // 2.0
    prog.push(fmv_x_w(23, 16)); // -0.0
    prog.push(fmv_x_w(24, 17)); // +inf
    prog.push(fmv_x_w(25, 18)); // cNaN
    prog.push(fmv_x_w(26, 21)); // cNaN
    prog.push(fmv_x_w(27, 23)); // 1.0/3.0
    prog.push(WFI);

    let (m, reason) = run_words(Riscv32Profile::Rv32Imafc, &prog);
    assert_eq!(reason, StopReason::Wfi);
    assert_eq!(read_reg32(&m, 10), 0);
    assert_eq!(read_reg32(&m, 11), FLAG_DZ);
    assert_eq!(read_reg32(&m, 12), FLAG_NV);
    assert_eq!(read_reg32(&m, 13), FLAG_NV);
    assert_eq!(read_reg32(&m, 14), FLAG_NV);
    assert_eq!(read_reg32(&m, 15), 0);
    assert_eq!(read_reg32(&m, 16), FLAG_NV);
    assert_eq!(read_reg32(&m, 17), FLAG_NX);

    assert_eq!(read_reg32(&m, 18), 4.0f32.to_bits());
    assert_eq!(read_reg32(&m, 19), 1.0f32.to_bits());
    assert_eq!(read_reg32(&m, 20), 3.0f32.to_bits());
    assert_eq!(read_reg32(&m, 21), 0.75f32.to_bits());
    assert_eq!(read_reg32(&m, 22), 2.0f32.to_bits());
    assert_eq!(read_reg32(&m, 23), NEG_ZERO);
    assert_eq!(read_reg32(&m, 24), POS_INF);
    assert_eq!(read_reg32(&m, 25), CANON_NAN);
    assert_eq!(read_reg32(&m, 26), CANON_NAN);
    assert_eq!(read_reg32(&m, 27), (1.0f32 / 3.0f32).to_bits());
}

#[test]
fn rv32f_fused_multiply_add_single_rounding() {
    // Classic FMA proof: a = 1 + 2^-23 (0x3F80_0001), b = a, c = -(1 + 2^-22).
    // Exact a*b = 1 + 2^-22 + 2^-46; subtracting (1 + 2^-22) yields exact 2^-46 (0x2880_0000).
    // Separate mul+sub would round a*b to 1 + 2^-22 and cancel to 0.0.
    let a = 0x3F80_0001u32;
    let c_neg = -f32::from_bits(0x3F80_0002u32); // -(1 + 2^-22)
    let c_pos = 0x3F80_0002u32;

    let mut prog = enable_fpu();
    prog.extend(load_freg(1, a));
    prog.extend(load_freg(2, a));
    prog.extend(load_freg(3, c_neg.to_bits()));
    prog.extend(load_freg(4, c_pos));
    prog.extend(load_freg(5, POS_ZERO));
    prog.extend(load_freg(6, POS_INF));
    prog.extend(load_freg(7, QNAN_PAYLOAD));

    prog.push(enc_csrrwi(0, 0x001, 0));
    prog.push(fmadd_s(10, 1, 2, 3, RM_RNE)); // 2^-46 exact
    prog.push(fmsub_s(11, 1, 2, 4, RM_RNE)); // 2^-46 exact
    prog.push(fnmsub_s(12, 1, 2, 4, RM_RNE)); // -2^-46 exact
    prog.push(fnmadd_s(13, 1, 2, 3, RM_RNE)); // -2^-46 exact
    prog.push(enc_csrrs(14, 0x001, 0)); // exact -> fflags == 0

    // 0 * inf + qNaN must raise NV and return canonical NaN (RISC-V F spec).
    prog.push(fmadd_s(15, 5, 6, 7, RM_RNE));
    prog.push(enc_csrrs(15, 0x001, 0)); // a5 = NV

    prog.push(fmv_x_w(10, 10));
    prog.push(fmv_x_w(11, 11));
    prog.push(fmv_x_w(12, 12));
    prog.push(fmv_x_w(13, 13));
    prog.push(fmv_x_w(16, 15));
    prog.push(WFI);

    let (m, reason) = run_words(Riscv32Profile::Rv32Imafc, &prog);
    assert_eq!(reason, StopReason::Wfi);
    assert_eq!(read_reg32(&m, 10), 0x2880_0000);
    assert_eq!(read_reg32(&m, 11), 0x2880_0000);
    assert_eq!(read_reg32(&m, 12), 0xA880_0000);
    assert_eq!(read_reg32(&m, 13), 0xA880_0000);
    assert_eq!(read_reg32(&m, 14), 0);
    assert_eq!(read_reg32(&m, 15), FLAG_NV);
    assert_eq!(read_reg32(&m, 16), CANON_NAN);
}

#[test]
fn rv32f_rounding_modes_overflow_and_tininess_after_rounding() {
    // 1.0 + 2^-24 is an exact midpoint between 1.0 (even) and 1.0 + 2^-23 (odd).
    let one = 1.0f32.to_bits();
    let half_ulp = 0x3380_0000u32; // 2^-24
    let neg_one = (-1.0f32).to_bits();
    let neg_half_ulp = 0xB380_0000u32;
    let max_f32 = 0x7F7F_FFFFu32;

    // After-rounding tininess case:
    // (1 - 2^-24) * 2^-126 -> product = 0x007F_FFFF + 0.5ulp, wait: use
    // a = 0x00FF_FFFF (2^-126 * (2 - 2^-23)), b = 0x3F00_0001 (0.5 + 2^-24)
    // exact = 2^-126 * (1 - 2^-25 - 2^-47) -> actually let's test both:
    // a = 0x00FF_FFFF (largest subnormal? no, exp=1, 0x00FF_FFFF is smallest normal*(2-2^-23))
    // Wait: smallest normal is 0x0080_0000 (2^-126).
    // Take x = 0x00FF_FFFF * 0x3F00_0000 = 2^-127 * (2 - 2^-23) = 2^-126 * (1 - 2^-24) ->
    // rounded RNE to 24-bit unbounded exp gives 1.0 * 2^-126 (NOT tiny after rounding!),
    // so UF MUST be 0, NX MUST be 1, result = 0x0080_0000!
    // Take y = 0x00FF_FFFE * 0x3F00_0000 = 2^-126 * (1 - 2^-23) -> exact subnormal 0x007F_FFFF, flags = 0.
    // Take z = 0x0000_0001 * 0x3F00_0000 = 0.5 * 2^-149 -> tiny & inexact, UF | NX!
    let mut prog = enable_fpu();
    prog.extend(load_freg(1, one));
    prog.extend(load_freg(2, half_ulp));
    prog.extend(load_freg(3, neg_one));
    prog.extend(load_freg(4, neg_half_ulp));
    prog.extend(load_freg(5, max_f32));

    prog.push(fadd_s(10, 1, 2, RM_RNE)); // 1.0 (tie to even)
    prog.push(fadd_s(11, 1, 2, RM_RTZ)); // 1.0
    prog.push(fadd_s(12, 1, 2, RM_RDN)); // 1.0
    prog.push(fadd_s(13, 1, 2, RM_RUP)); // 0x3F80_0001
    prog.push(fadd_s(14, 1, 2, RM_RMM)); // 0x3F80_0001 (tie away from zero)
    prog.push(fadd_s(15, 3, 4, RM_RDN)); // 0xBF80_0001
    prog.push(fadd_s(16, 3, 4, RM_RUP)); // -1.0

    // Overflow with RTZ -> MAX_FINITE, with RNE -> +INF.
    prog.push(enc_csrrwi(0, 0x001, 0));
    prog.push(fmul_s(17, 5, 5, RM_RTZ));
    prog.push(fmul_s(18, 5, 5, RM_RNE));
    prog.push(enc_csrrs(18, 0x001, 0)); // s2 = OF | NX

    // After-rounding tininess check (RISC-V F spec / SoftFloat tininess_afterRounding):
    // 1) 2^-126 - 2^-151 via fnmsub.s(2^-149, 0.25, 2^-126):
    //    Unbounded 24-bit RNE rounds up to 2^-126 (NOT tiny after rounding) -> NX only (no UF).
    // 2) 2^-126 - 2^-150 via fmul.s(0x00FF_FFFF, 0.5):
    //    Exact in unbounded 24-bit precision and < 2^-126 (IS tiny after rounding) -> UF | NX.
    prog.extend(load_freg(20, POS_SUB)); // 2^-149
    prog.extend(load_freg(21, 0x3E80_0000)); // 0.25
    prog.extend(load_freg(25, 0x0080_0000)); // 2^-126
    prog.push(enc_csrrwi(0, 0x001, 0));
    prog.push(fnmsub_s(22, 20, 21, 25, RM_RNE));
    prog.push(enc_csrrs(19, 0x001, 0)); // s3 = NX only

    // Tiny after rounding: 0x00FF_FFFF * 0.5 = 2^-126 - 2^-150 -> 0x0080_0000, UF | NX.
    prog.extend(load_freg(23, 0x00FF_FFFF));
    prog.extend(load_freg(26, 0x3F00_0000)); // 0.5
    prog.push(enc_csrrwi(0, 0x001, 0));
    prog.push(fmul_s(24, 23, 26, RM_RNE));
    prog.push(enc_csrrs(20, 0x001, 0)); // s4 = UF | NX

    // Dynamic rounding via frm CSR.
    prog.push(enc_csrrwi(0, 0x002, RM_RUP));
    prog.push(fadd_s(27, 1, 2, RM_DYN));

    prog.push(fmv_x_w(10, 10));
    prog.push(fmv_x_w(11, 11));
    prog.push(fmv_x_w(12, 12));
    prog.push(fmv_x_w(13, 13));
    prog.push(fmv_x_w(14, 14));
    prog.push(fmv_x_w(15, 15));
    prog.push(fmv_x_w(16, 16));
    prog.push(fmv_x_w(17, 17));
    prog.push(fmv_x_w(21, 18));
    prog.push(fmv_x_w(22, 22));
    prog.push(fmv_x_w(23, 24));
    prog.push(fmv_x_w(24, 27));
    prog.push(WFI);

    let (m, reason) = run_words(Riscv32Profile::Rv32Imafc, &prog);
    assert_eq!(reason, StopReason::Wfi);
    assert_eq!(read_reg32(&m, 10), 0x3F80_0000);
    assert_eq!(read_reg32(&m, 11), 0x3F80_0000);
    assert_eq!(read_reg32(&m, 12), 0x3F80_0000);
    assert_eq!(read_reg32(&m, 13), 0x3F80_0001);
    assert_eq!(read_reg32(&m, 14), 0x3F80_0001);
    assert_eq!(read_reg32(&m, 15), 0xBF80_0001);
    assert_eq!(read_reg32(&m, 16), 0xBF80_0000);
    assert_eq!(read_reg32(&m, 17), max_f32);
    assert_eq!(read_reg32(&m, 21), POS_INF);
    assert_eq!(read_reg32(&m, 18), FLAG_OF | FLAG_NX);
    assert_eq!(read_reg32(&m, 22), 0x0080_0000);
    assert_eq!(read_reg32(&m, 19), FLAG_NX);
    assert_eq!(read_reg32(&m, 23), 0x0080_0000);
    assert_eq!(read_reg32(&m, 20), FLAG_UF | FLAG_NX);
    assert_eq!(read_reg32(&m, 24), 0x3F80_0001);
}

#[test]
fn rv32f_sign_injection_minmax_compare_and_fclass() {
    let mut prog = enable_fpu();
    prog.extend(load_freg(1, 2.0f32.to_bits()));
    prog.extend(load_freg(2, (-3.0f32).to_bits()));
    prog.extend(load_freg(3, NEG_ZERO));
    prog.extend(load_freg(4, POS_ZERO));
    prog.extend(load_freg(5, SNAN));
    prog.extend(load_freg(6, QNAN_PAYLOAD));

    // FSGNJ* preserves payloads without raising flags.
    prog.push(enc_csrrwi(0, 0x001, 0));
    prog.push(fsgnj_s(10, 5, 2)); // -sNaN (same payload, sign from -3.0)
    prog.push(fsgnjn_s(11, 1, 2)); // +2.0
    prog.push(fsgnjx_s(12, 2, 2)); // +3.0
    prog.push(enc_csrrs(10, 0x001, 0)); // a0 = 0 (no flags)

    // FMIN / FMAX with signed zero & NaN.
    prog.push(fmin_s(13, 3, 4)); // -0.0
    prog.push(fmax_s(14, 3, 4)); // +0.0
    prog.push(fmin_s(15, 6, 1)); // 2.0
    prog.push(fmax_s(16, 6, 6)); // canonical NaN
    prog.push(fmin_s(17, 5, 1)); // 2.0, raises NV
    prog.push(enc_csrrs(11, 0x001, 0)); // a1 = NV

    // Comparisons: -0.0 == +0.0, FEQ quiet on qNaN, FLT/FLE signaling on qNaN.
    prog.push(enc_csrrwi(0, 0x001, 0));
    prog.push(feq_s(12, 3, 4)); // 1
    prog.push(feq_s(13, 6, 6)); // 0, no NV
    prog.push(enc_csrrs(14, 0x001, 0)); // a4 = 0
    prog.push(flt_s(15, 6, 1)); // 0, NV
    prog.push(enc_csrrs(16, 0x001, 0)); // a6 = NV
    prog.push(fle_s(17, 3, 4)); // 1

    prog.push(fmv_x_w(18, 10));
    prog.push(fmv_x_w(19, 11));
    prog.push(fmv_x_w(20, 12));
    prog.push(fmv_x_w(21, 13));
    prog.push(fmv_x_w(22, 14));
    prog.push(fmv_x_w(23, 15));
    prog.push(fmv_x_w(24, 16));
    prog.push(fmv_x_w(25, 17));
    prog.push(WFI);

    let (m, reason) = run_words(Riscv32Profile::Rv32Imafc, &prog);
    assert_eq!(reason, StopReason::Wfi);
    assert_eq!(read_reg32(&m, 10), 0);
    assert_eq!(read_reg32(&m, 11), FLAG_NV);
    assert_eq!(read_reg32(&m, 12), 1);
    assert_eq!(read_reg32(&m, 13), 0);
    assert_eq!(read_reg32(&m, 14), 0);
    assert_eq!(read_reg32(&m, 15), 0);
    assert_eq!(read_reg32(&m, 16), FLAG_NV);
    assert_eq!(read_reg32(&m, 17), 1);

    assert_eq!(read_reg32(&m, 18), SNAN | 0x8000_0000);
    assert_eq!(read_reg32(&m, 19), 2.0f32.to_bits());
    assert_eq!(read_reg32(&m, 20), 3.0f32.to_bits());
    assert_eq!(read_reg32(&m, 21), NEG_ZERO);
    assert_eq!(read_reg32(&m, 22), POS_ZERO);
    assert_eq!(read_reg32(&m, 23), 2.0f32.to_bits());
    assert_eq!(read_reg32(&m, 24), CANON_NAN);
    assert_eq!(read_reg32(&m, 25), 2.0f32.to_bits());

    // FCLASS.S across all 10 classes.
    let classes = [
        NEG_INF,
        (-1.0f32).to_bits(),
        NEG_SUB,
        NEG_ZERO,
        POS_ZERO,
        POS_SUB,
        1.0f32.to_bits(),
        POS_INF,
        SNAN,
        QNAN_PAYLOAD,
    ];
    let mut cprog = enable_fpu();
    for (i, &bits) in classes.iter().enumerate() {
        cprog.extend(load_freg(1, bits));
        cprog.push(fclass_s(10 + i as u32, 1));
    }
    cprog.push(WFI);
    let (mc, rc) = run_words(Riscv32Profile::Rv32Imafc, &cprog);
    assert_eq!(rc, StopReason::Wfi);
    for bit in 0..10u32 {
        assert_eq!(read_reg32(&mc, 10 + bit), 1 << bit, "fclass bit {bit}");
    }
}

#[test]
fn rv32f_conversions_int_and_float() {
    let mut prog = enable_fpu();
    prog.extend(load_freg(1, (-0.4f32).to_bits()));
    prog.extend(load_freg(2, (-0.6f32).to_bits()));
    prog.extend(load_freg(3, (-2147483648.0f32).to_bits())); // i32::MIN exact
    prog.extend(load_freg(4, 2147483648.0f32.to_bits())); // > i32::MAX
    prog.extend(load_freg(5, POS_INF));
    prog.extend(load_freg(6, QNAN_PAYLOAD));

    // -0.4 -> u32 under RNE rounds to 0: NX only, NOT NV.
    prog.push(enc_csrrwi(0, 0x001, 0));
    prog.push(fcvt_wu_s(10, 1, RM_RNE));
    prog.push(enc_csrrs(11, 0x001, 0)); // a1 = NX

    // -0.6 -> u32 under RNE rounds to -1: NV only, saturates to 0.
    prog.push(enc_csrrwi(0, 0x001, 0));
    prog.push(fcvt_wu_s(12, 2, RM_RNE));
    prog.push(enc_csrrs(13, 0x001, 0)); // a3 = NV

    // i32::MIN exact conversion.
    prog.push(enc_csrrwi(0, 0x001, 0));
    prog.push(fcvt_w_s(14, 3, RM_RNE));
    prog.push(enc_csrrs(15, 0x001, 0)); // a5 = 0

    // Overflow & NaN saturation.
    prog.push(fcvt_w_s(16, 4, RM_RNE)); // i32::MAX
    prog.push(fcvt_w_s(17, 6, RM_RNE)); // i32::MAX
    prog.push(fcvt_wu_s(18, 5, RM_RNE)); // u32::MAX

    // Int -> Float: -7 and u32::MAX under RNE vs RTZ.
    prog.extend(load_imm32(5, (-7i32) as u32));
    prog.extend(load_imm32(6, u32::MAX));
    prog.push(fcvt_s_w(10, 5, RM_RNE));
    prog.push(fcvt_s_wu(11, 6, RM_RNE)); // 2^32 (0x4F80_0000)
    prog.push(fcvt_s_wu(12, 6, RM_RTZ)); // 0x4F7F_FFFF
    prog.push(fmv_x_w(19, 10));
    prog.push(fmv_x_w(20, 11));
    prog.push(fmv_x_w(21, 12));
    prog.push(WFI);

    let (m, reason) = run_words(Riscv32Profile::Rv32Imafc, &prog);
    assert_eq!(reason, StopReason::Wfi);
    assert_eq!(read_reg32(&m, 10), 0);
    assert_eq!(read_reg32(&m, 11), FLAG_NX);
    assert_eq!(read_reg32(&m, 12), 0);
    assert_eq!(read_reg32(&m, 13), FLAG_NV);
    assert_eq!(read_reg32(&m, 14), i32::MIN as u32);
    assert_eq!(read_reg32(&m, 15), 0);
    assert_eq!(read_reg32(&m, 16), i32::MAX as u32);
    assert_eq!(read_reg32(&m, 17), i32::MAX as u32);
    assert_eq!(read_reg32(&m, 18), u32::MAX);
    assert_eq!(read_reg32(&m, 19), (-7.0f32).to_bits());
    assert_eq!(read_reg32(&m, 20), 0x4F80_0000);
    assert_eq!(read_reg32(&m, 21), 0x4F7F_FFFF);
}

#[test]
fn rv32fc_load_store_and_compressed_flw_fsw() {
    let c_flw = |rdp: u16, r1p: u16, off: u16| -> u16 {
        (0b011 << 13)
            | (((off >> 3) & 7) << 10)
            | (r1p << 7)
            | (((off >> 2) & 1) << 6)
            | (((off >> 6) & 1) << 5)
            | (rdp << 2)
    };
    let c_fsw = |r1p: u16, r2p: u16, off: u16| -> u16 {
        (0b111 << 13)
            | (((off >> 3) & 7) << 10)
            | (r1p << 7)
            | (((off >> 2) & 1) << 6)
            | (((off >> 6) & 1) << 5)
            | (r2p << 2)
    };
    let c_flwsp = |rd: u16, off: u16| -> u16 {
        (0b011 << 13)
            | (((off >> 5) & 1) << 12)
            | (rd << 7)
            | (((off >> 2) & 7) << 4)
            | (((off >> 6) & 3) << 2)
            | 0b10
    };
    let c_fswsp = |rs2: u16, off: u16| -> u16 {
        (0b111 << 13) | (((off >> 2) & 0xF) << 9) | (((off >> 6) & 0x3) << 7) | (rs2 << 2) | 0b10
    };

    let mut code = Vec::new();
    let push32 = |buf: &mut Vec<u8>, w: u32| buf.extend_from_slice(&w.to_le_bytes());
    let push16 = |buf: &mut Vec<u8>, h: u16| buf.extend_from_slice(&h.to_le_bytes());

    for w in enable_fpu() {
        push32(&mut code, w);
    }
    for w in load_imm32(2, DATA_ADDR) {
        push32(&mut code, w); // sp = DATA_ADDR
    }
    for w in load_imm32(8, DATA_ADDR) {
        push32(&mut code, w); // s0 = DATA_ADDR
    }
    // Load sNaN via fmv.w.x into f0 and store via 32-bit fsw, reload via c.flwsp into f0.
    for w in load_freg(0, SNAN) {
        push32(&mut code, w);
    }
    push32(&mut code, enc_s(0, 0, 8, 2, 0x27)); // fsw f0, 0(s0)
    push16(&mut code, c_fswsp(0, 12)); // c.fswsp f0, 12(sp)
    push16(&mut code, c_flw(1, 0, 0)); // c.flw f9, 0(s0)
    push16(&mut code, c_fsw(0, 1, 8)); // c.fsw f9, 8(s0)
    push32(&mut code, enc_i(8, 8, 2, 10, 0x07)); // flw f10, 8(s0)
    push16(&mut code, c_flwsp(0, 12)); // c.flwsp f0, 12(sp) (f0 is valid!)
    push32(&mut code, fmv_x_w(10, 10)); // a0 = SNAN
    push32(&mut code, fmv_x_w(11, 0)); // a1 = SNAN
    push32(&mut code, WFI);

    let (m, reason) = run_bytes(Riscv32Profile::Rv32Imafc, &code);
    assert_eq!(reason, StopReason::Wfi);
    assert_eq!(read_reg32(&m, 10), SNAN);
    assert_eq!(read_reg32(&m, 11), SNAN);

    // Non-F profile must reject C.FLWSP.
    let mut bad = Vec::new();
    push16(&mut bad, c_flwsp(1, 0));
    push32(&mut bad, WFI);
    let (_, bad_reason) = run_bytes(Riscv32Profile::Rv32Imc, &bad);
    assert!(matches!(bad_reason, StopReason::Fault(_)));
}
