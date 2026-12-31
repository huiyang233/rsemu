use rsemu_core::{
    AddressSpace, ClockTree, InterruptController, MemorySegment, PendingException, SimMachine,
    StopReason,
};
use rsemu_cpu_interp::{InterpRiscv32, Riscv32Profile};

const BASE: u64 = 0x4038_0000;
const WFI: u32 = 0x1050_0073;

struct OneShotIntc(Option<u32>, Vec<u32>);

impl OneShotIntc {
    fn new(irq: Option<u32>) -> Self {
        Self(irq, Vec::new())
    }
}

impl InterruptController for OneShotIntc {
    fn raise_irq(&mut self, irq: u32) {
        self.0 = Some(irq);
    }
    fn lower_irq(&mut self, _irq: u32) {
        self.0 = None;
    }
    fn next_pending(&self) -> Option<PendingException> {
        self.0.map(|number| PendingException {
            number,
            priority: 1,
        })
    }
    fn acknowledge(&mut self, _exc_num: u32) {
        self.0 = None;
    }
    fn complete(&mut self, exc_num: u32) {
        self.1.push(exc_num);
    }
    fn has_wake_event(&self) -> bool {
        self.0.is_some()
    }
    fn reset(&mut self) {
        self.0 = None;
        self.1.clear();
    }
}

fn make_machine(profile: Riscv32Profile, words: &[u32], irq: Option<u32>) -> SimMachine {
    let mut iram = MemorySegment::new("iram", BASE, 0x2000, true, true);
    for (i, &w) in words.iter().enumerate() {
        iram.data[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    let mut space = AddressSpace::new();
    space.add_segment(iram);
    let cpu = InterpRiscv32::new(profile).unwrap();
    let mut clocks = ClockTree::new();
    clocks.set_hz("cpu", 160_000_000);
    let mut machine = SimMachine::new(
        Box::new(cpu),
        space,
        Box::new(OneShotIntc::new(irq)),
        clocks,
        "cpu",
        BASE,
    );
    machine.reset().unwrap();
    machine
}

fn run_bytes(profile: Riscv32Profile, code: &[u8], max_insns: u64) -> (SimMachine, StopReason) {
    let mut iram = MemorySegment::new("iram", BASE, 0x2000, true, true);
    iram.data[..code.len()].copy_from_slice(code);
    let mut space = AddressSpace::new();
    space.add_segment(iram);
    let cpu = InterpRiscv32::new(profile).unwrap();
    let mut clocks = ClockTree::new();
    clocks.set_hz("cpu", 160_000_000);
    let mut machine = SimMachine::new(
        Box::new(cpu),
        space,
        Box::new(OneShotIntc::new(None)),
        clocks,
        "cpu",
        BASE,
    );
    machine.reset().unwrap();
    let report = machine.step_quantum(max_insns).unwrap();
    (machine, report.stop_reason)
}

fn enc_r(funct7: u32, rs2: u32, rs1: u32, funct3: u32, rd: u32, op: u32) -> u32 {
    (funct7 << 25) | (rs2 << 20) | (rs1 << 15) | (funct3 << 12) | (rd << 7) | op
}

fn enc_i(imm: i32, rs1: u32, funct3: u32, rd: u32, op: u32) -> u32 {
    (((imm as u32) & 0xFFF) << 20) | (rs1 << 15) | (funct3 << 12) | (rd << 7) | op
}

fn enc_s(imm: i32, rs2: u32, rs1: u32, funct3: u32) -> u32 {
    let u = (imm as u32) & 0xFFF;
    ((u >> 5) << 25) | (rs2 << 20) | (rs1 << 15) | (funct3 << 12) | ((u & 0x1F) << 7) | 0x23
}

fn enc_amo(funct5: u32, rs2: u32, rs1: u32, rd: u32) -> u32 {
    (funct5 << 27) | (rs2 << 20) | (rs1 << 15) | (0x2 << 12) | (rd << 7) | 0x2F
}

#[test]
fn rv32i_alu_branch_jump_mem() {
    let prog = [
        enc_i(10, 0, 0, 1, 0x13),               // addi x1, x0, 10
        enc_i(-3, 0, 0, 2, 0x13),               // addi x2, x0, -3
        enc_r(0x00, 2, 1, 0, 3, 0x33),          // add  x3, x1, x2 (= 7)
        enc_r(0x20, 2, 1, 0, 4, 0x33),          // sub  x4, x1, x2 (= 13)
        enc_r(0x00, 1, 2, 2, 5, 0x33),          // slt  x5, x2, x1 (= 1)
        enc_r(0x00, 1, 2, 3, 6, 0x33),          // sltu x6, x2, x1 (= 0)
        enc_i(4, 1, 1, 7, 0x13),                // slli x7, x1, 4 (= 160)
        enc_i(1, 2, 5, 8, 0x13),                // srli x8, x2, 1
        enc_i(1, 2, 5, 9, 0x13) | (0x20 << 25), // srai x9, x2, 1 (= -2)
        0x4038_1537,                            // lui  x10, 0x40381
        enc_s(0, 3, 10, 2),                     // sw   x3, 0(x10)
        enc_s(4, 2, 10, 0),                     // sb   x2, 4(x10)
        enc_i(0, 10, 2, 11, 0x03),              // lw   x11, 0(x10) (= 7)
        enc_i(4, 10, 0, 12, 0x03),              // lb   x12, 4(x10) (= -3)
        enc_i(4, 10, 4, 13, 0x03),              // lbu  x13, 4(x10) (= 0xFD)
        0x0000_0717,                            // auipc x14, 0
        WFI,
    ];
    let mut m = make_machine(Riscv32Profile::Rv32Imc, &prog, None);
    let r = m.step_quantum(64).unwrap();
    assert_eq!(r.stop_reason, StopReason::Wfi);
    assert_eq!(m.read_reg(0).unwrap(), 0);
    assert_eq!(m.read_reg(3).unwrap(), 7);
    assert_eq!(m.read_reg(4).unwrap(), 13);
    assert_eq!(m.read_reg(5).unwrap(), 1);
    assert_eq!(m.read_reg(6).unwrap(), 0);
    assert_eq!(m.read_reg(7).unwrap(), 160);
    assert_eq!(m.read_reg(8).unwrap(), u64::from((-3i32 as u32) >> 1));
    assert_eq!(m.read_reg(9).unwrap(), u64::from((-2i32) as u32));
    assert_eq!(m.read_reg(11).unwrap(), 7);
    assert_eq!(m.read_reg(12).unwrap(), u64::from((-3i32) as u32));
    assert_eq!(m.read_reg(13).unwrap(), 0xFD);
    assert_eq!(m.read_reg(14).unwrap(), BASE + 15 * 4);
}

#[test]
fn rv32m_mul_div_rem_edge_cases() {
    let prog = [
        0x8000_00B7,                    // lui x1, 0x80000 (i32::MIN)
        enc_i(-1, 0, 0, 2, 0x13),       // addi x2, x0, -1
        enc_i(0, 0, 0, 3, 0x13),        // addi x3, x0, 0
        enc_i(7, 0, 0, 4, 0x13),        // addi x4, x0, 7
        enc_r(0x01, 2, 1, 4, 5, 0x33),  // div  x5, INT_MIN, -1 -> INT_MIN
        enc_r(0x01, 2, 1, 6, 6, 0x33),  // rem  x6, INT_MIN, -1 -> 0
        enc_r(0x01, 3, 4, 4, 7, 0x33),  // div  x7, 7, 0 -> u32::MAX
        enc_r(0x01, 3, 4, 5, 8, 0x33),  // divu x8, 7, 0 -> u32::MAX
        enc_r(0x01, 3, 4, 6, 9, 0x33),  // rem  x9, 7, 0 -> 7
        enc_r(0x01, 3, 4, 7, 10, 0x33), // remu x10, 7, 0 -> 7
        enc_r(0x01, 4, 2, 0, 11, 0x33), // mul  x11, -1, 7 -> -7
        enc_r(0x01, 4, 2, 1, 12, 0x33), // mulh x12, -1, 7 -> -1
        enc_r(0x01, 4, 2, 2, 13, 0x33), // mulhsu x13, -1, 7 -> -1
        enc_r(0x01, 4, 2, 3, 14, 0x33), // mulhu x14, u32::MAX, 7 -> 6
        WFI,
    ];
    let mut m = make_machine(Riscv32Profile::Rv32Imc, &prog, None);
    let r = m.step_quantum(64).unwrap();
    assert_eq!(r.stop_reason, StopReason::Wfi);
    assert_eq!(m.read_reg(5).unwrap(), 0x8000_0000);
    assert_eq!(m.read_reg(6).unwrap(), 0);
    assert_eq!(m.read_reg(7).unwrap(), 0xFFFF_FFFF);
    assert_eq!(m.read_reg(8).unwrap(), 0xFFFF_FFFF);
    assert_eq!(m.read_reg(9).unwrap(), 7);
    assert_eq!(m.read_reg(10).unwrap(), 7);
    assert_eq!(m.read_reg(11).unwrap(), u64::from((-7i32) as u32));
    assert_eq!(m.read_reg(12).unwrap(), 0xFFFF_FFFF);
    assert_eq!(m.read_reg(13).unwrap(), 0xFFFF_FFFF);
    assert_eq!(m.read_reg(14).unwrap(), 6);
}

#[test]
fn rv32a_lr_sc_and_amo() {
    let prog = [
        0x4038_10B7,              // lui x1, 0x40381 (mem addr)
        enc_i(10, 0, 0, 2, 0x13), // x2 = 10
        enc_i(5, 0, 0, 3, 0x13),  // x3 = 5
        enc_s(0, 2, 1, 2),        // mem[x1] = 10
        enc_amo(0x02, 0, 1, 4),   // lr.w x4, (x1) -> 10
        enc_amo(0x03, 3, 1, 5),   // sc.w x5, x3, (x1) -> 0 (success)
        enc_amo(0x03, 2, 1, 6),   // sc.w x6, x2, (x1) -> 1 (cleared)
        enc_amo(0x00, 2, 1, 7),   // amoadd.w x7, x2, (x1) -> old=5, mem=15
        enc_amo(0x01, 3, 1, 8),   // amoswap.w x8, x3, (x1) -> old=15, mem=5
        enc_amo(0x08, 2, 1, 9),   // amoor.w x9, x2, (x1) -> old=5, mem=15
        enc_amo(0x0C, 3, 1, 10),  // amoand.w x10, x3, (x1) -> old=15, mem=5
        enc_amo(0x04, 2, 1, 11),  // amoxor.w x11, x2, (x1) -> old=5, mem=15
        enc_amo(0x10, 3, 1, 12),  // amomin.w x12, x3, (x1) -> old=15, mem=5
        enc_amo(0x14, 2, 1, 13),  // amomax.w x13, x2, (x1) -> old=5, mem=10
        enc_amo(0x18, 3, 1, 14),  // amominu.w x14, x3, (x1) -> old=10, mem=5
        enc_amo(0x1C, 2, 1, 15),  // amomaxu.w x15, x2, (x1) -> old=5, mem=10
        enc_i(0, 1, 2, 16, 0x03), // lw x16, 0(x1) -> 10
        WFI,
    ];
    let mut m = make_machine(Riscv32Profile::Rv32Imac, &prog, None);
    let r = m.step_quantum(64).unwrap();
    assert_eq!(r.stop_reason, StopReason::Wfi);
    assert_eq!(m.read_reg(4).unwrap(), 10);
    assert_eq!(m.read_reg(5).unwrap(), 0);
    assert_eq!(m.read_reg(6).unwrap(), 1);
    assert_eq!(m.read_reg(7).unwrap(), 5);
    assert_eq!(m.read_reg(8).unwrap(), 15);
    assert_eq!(m.read_reg(9).unwrap(), 5);
    assert_eq!(m.read_reg(10).unwrap(), 15);
    assert_eq!(m.read_reg(11).unwrap(), 5);
    assert_eq!(m.read_reg(12).unwrap(), 15);
    assert_eq!(m.read_reg(13).unwrap(), 5);
    assert_eq!(m.read_reg(14).unwrap(), 10);
    assert_eq!(m.read_reg(15).unwrap(), 5);
    assert_eq!(m.read_reg(16).unwrap(), 10);
}

#[test]
fn rv32c_compressed_families() {
    let mut code = Vec::new();
    let c_nop: u16 = 0x0001;
    let c_li = |rd: u16, imm: i16| -> u16 {
        let u = (imm as u16) & 0x3F;
        (0b010 << 13) | ((u >> 5) << 12) | (rd << 7) | ((u & 0x1F) << 2) | 0b01
    };
    let c_addi = |rd: u16, imm: i16| -> u16 {
        let u = (imm as u16) & 0x3F;
        ((u >> 5) << 12) | (rd << 7) | ((u & 0x1F) << 2) | 0b01
    };
    let c_slli = |rd: u16, sh: u16| -> u16 { (rd << 7) | ((sh & 0x1F) << 2) | 0b10 };
    let c_srli = |rdp: u16, sh: u16| -> u16 { (0b100 << 13) | (rdp << 7) | (sh << 2) | 0b01 };
    let c_srai =
        |rdp: u16, sh: u16| -> u16 { (0b100 << 13) | (1 << 10) | (rdp << 7) | (sh << 2) | 0b01 };
    let c_andi = |rdp: u16, imm: i16| -> u16 {
        let u = (imm as u16) & 0x3F;
        (0b100 << 13) | ((u >> 5) << 12) | (2 << 10) | (rdp << 7) | ((u & 0x1F) << 2) | 0b01
    };
    let c_sub =
        |rdp: u16, r2p: u16| -> u16 { (0b100 << 13) | (3 << 10) | (rdp << 7) | (r2p << 2) | 0b01 };
    let c_swsp = |rs2: u16, off: u16| -> u16 {
        (0b110 << 13) | (((off >> 2) & 0xF) << 9) | (((off >> 6) & 0x3) << 7) | (rs2 << 2) | 0b10
    };
    let c_lwsp = |rd: u16, off: u16| -> u16 {
        (0b010 << 13)
            | (((off >> 5) & 1) << 12)
            | (rd << 7)
            | (((off >> 2) & 7) << 4)
            | (((off >> 6) & 3) << 2)
            | 0b10
    };
    let c_addi4spn = |rdp: u16, nzuimm: u16| -> u16 {
        (((nzuimm >> 4) & 3) << 11)
            | (((nzuimm >> 6) & 0xF) << 7)
            | (((nzuimm >> 2) & 1) << 6)
            | (((nzuimm >> 3) & 1) << 5)
            | (rdp << 2)
    };
    let c_sw = |r1p: u16, r2p: u16, off: u16| -> u16 {
        (0b110 << 13)
            | (((off >> 3) & 7) << 10)
            | (r1p << 7)
            | (((off >> 2) & 1) << 6)
            | (((off >> 6) & 1) << 5)
            | (r2p << 2)
    };
    let c_lw = |rdp: u16, r1p: u16, off: u16| -> u16 {
        (0b010 << 13)
            | (((off >> 3) & 7) << 10)
            | (r1p << 7)
            | (((off >> 2) & 1) << 6)
            | (((off >> 6) & 1) << 5)
            | (rdp << 2)
    };
    let c_add =
        |rd: u16, rs2: u16| -> u16 { (0b100 << 13) | (1 << 12) | (rd << 7) | (rs2 << 2) | 0b10 };
    let c_mv = |rd: u16, rs2: u16| -> u16 { (0b100 << 13) | (rd << 7) | (rs2 << 2) | 0b10 };
    let c_j4: u16 = 0xA011;
    let c_bnez = |r1p: u16, off: u16| -> u16 {
        (0b111 << 13)
            | (((off >> 8) & 1) << 12)
            | (((off >> 3) & 3) << 10)
            | (r1p << 7)
            | (((off >> 6) & 3) << 5)
            | (((off >> 1) & 3) << 3)
            | (((off >> 5) & 1) << 2)
            | 0b01
    };
    code.extend_from_slice(&0x4038_1137u32.to_le_bytes());
    let ops: &[u16] = &[
        c_nop,
        c_li(10, 5),
        c_addi(10, 3),
        c_slli(10, 2),
        c_srli(2, 1),
        c_andi(2, 0x0F),
        c_li(10, -4),
        c_srai(2, 1),
        c_li(11, 10),
        c_sub(2, 3),
        c_add(10, 11),
        c_mv(8, 11),
        c_swsp(8, 12),
        c_lwsp(9, 12),
        c_addi4spn(0, 16),
        c_sw(0, 1, 8),
        c_lw(3, 0, 8),
        c_j4,
        c_li(11, 99),
        c_bnez(3, 4),
        c_li(11, 88),
    ];
    for &h in ops {
        code.extend_from_slice(&h.to_le_bytes());
    }
    code.extend_from_slice(&WFI.to_le_bytes());
    let (m, reason) = run_bytes(Riscv32Profile::Rv32Imc, &code, 64);
    assert_eq!(reason, StopReason::Wfi);
    assert_eq!(m.read_reg(9).unwrap(), 10);
    assert_eq!(m.read_reg(10).unwrap(), u64::from((-2i32) as u32));
    assert_eq!(m.read_reg(11).unwrap(), 10);
}

#[test]
fn rv32_self_modifying_code_invalidates_cache() {
    let prog = [
        0x4038_00B7,                 // 0: lui  x1, 0x40380 (base)
        0x0630_0137,                 // 1: lui  x2, 0x06300
        enc_i(0x513, 2, 0, 2, 0x13), // 2: x2 = 0x06300513 (addi a0, x0, 99)
        enc_s(16, 2, 1, 2),          // 3: sw   x2, 16(x1) -> patches slot 4
        enc_i(1, 0, 0, 10, 0x13),    // 4: initially addi a0, x0, 1
        WFI,
    ];
    let mut m = make_machine(Riscv32Profile::Rv32Imc, &prog, None);
    let r = m.step_quantum(32).unwrap();
    assert_eq!(r.stop_reason, StopReason::Wfi);
    assert_eq!(m.read_reg(10).unwrap(), 99);
}
