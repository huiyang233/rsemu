//! End-to-end SoC integration tests for:
//! 1. ESP32-S3 (Xtensa LX7) assembly, Windowed ABI execution, UART0 output, and GPIO toggle.
//! 2. ESP32-C3 (RISC-V) Wi-Fi MAC TX/RX DMA handshake with `rsemu_net::VirtualWifiMedium`.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use rsemu_core::{FirmwareLoader, GpioListener, UartDevice, WifiMedium, WifiRxFrame, ms_to_ps};
use rsemu_ip_esp32::{
    DESC_EOF, DESC_LEN_SHIFT, DESC_OWNER, INT_RX_COMPLETE, INT_TX_COMPLETE, REG_CHANNEL,
    REG_INT_CLR, REG_INT_ENA, REG_INT_STATUS, REG_MAC_ADDR0_HIGH, REG_MAC_ADDR0_LOW, REG_RX_BASE,
    REG_RX_CTRL, REG_TX_DMA_COMPLETE, REG_TX_SLOT0_PLCP0, REG_TX_SLOT0_START, RX_CTRL_ENABLE,
    RX_PKT_CTRL_LEN, TX_START_TRIGGER, encode_xtensa_rom_stub,
};
use rsemu_net::{PortForward, VirtualWifiMedium, WifiConfig};
use rsemu_soc::{BoardDevices, CpuEngine, SocBuilder};

struct SharedWifi(Arc<Mutex<VirtualWifiMedium>>);

impl WifiMedium for SharedWifi {
    fn tx_frame(&mut self, channel: u8, frame: &[u8]) {
        if let Ok(mut m) = self.0.lock() {
            m.tx_frame(channel, frame);
        }
    }
    fn poll_rx(&mut self, now_ps: u64) -> Option<WifiRxFrame> {
        self.0.lock().ok()?.poll_rx(now_ps)
    }
    fn set_channel(&mut self, channel: u8) {
        if let Ok(mut m) = self.0.lock() {
            m.set_channel(channel);
        }
    }
    fn set_mac(&mut self, mac: [u8; 6]) {
        if let Ok(mut m) = self.0.lock() {
            m.set_mac(mac);
        }
    }
    fn reset(&mut self) {
        if let Ok(mut m) = self.0.lock() {
            m.reset();
        }
    }
}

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

struct CaptureGpio(Arc<Mutex<Vec<(char, u8, bool)>>>);
impl GpioListener for CaptureGpio {
    fn pin_changed(&mut self, port: char, pin: u8, high: bool) {
        if let Ok(mut log) = self.0.lock() {
            log.push((port, pin, high));
        }
    }
}

// Minimal Xtensa instruction encoders for test programs.
fn xt_entry(a1_sp: u8, frame_bytes: u16) -> [u8; 3] {
    // BRI12: op0=6, n=3, m=0, s=a1_sp, imm12=frame_bytes>>3
    let imm12 = frame_bytes >> 3;
    let w = ((imm12 as u32) << 12) | ((a1_sp as u32) << 8) | (3 << 4) | 0x06;
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

fn xt_l32r(t: u8, pc: u32, lit_addr: u32) -> [u8; 3] {
    let base = (pc.wrapping_add(3)) & !3;
    let imm16 = ((lit_addr.wrapping_sub(base)) >> 2) as u16;
    let w = ((imm16 as u32) << 8) | ((t as u32) << 4) | 0x01;
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

fn xt_l8ui(t: u8, s: u8, imm8: u8) -> [u8; 3] {
    // RRI8: op0=2, r=0, s, t, imm8
    let w = ((imm8 as u32) << 16) | ((s as u32) << 8) | ((t as u32) << 4) | 0x02;
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

fn xt_s32i(t: u8, s: u8, imm8_words: u8) -> [u8; 3] {
    // RRI8: op0=2, r=6, s, t, imm8
    let w = ((imm8_words as u32) << 16) | (6 << 12) | ((s as u32) << 8) | ((t as u32) << 4) | 0x02;
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

fn xt_addi_n(r: u8, s: u8, imm: u8) -> [u8; 2] {
    // RRRN: op0=0xB (ADDI.N), t=imm (1..15, or 0 for -1), s, r
    let w = ((r as u16) << 12) | ((s as u16) << 8) | ((imm as u16) << 4) | 0x0B;
    w.to_le_bytes()
}

fn xt_beqz_n(s: u8, offset: u8) -> [u8; 2] {
    // RI6: [15:12]=imm[3:0], [11:8]=s, [7:6]=t[1:0] (10=BEQZ.N, 11=BNEZ.N), [5:4]=imm[5:4], [3:0]=0xC
    let imm6 = offset - 4;
    let hi2 = (imm6 >> 4) & 0x3;
    let lo4 = imm6 & 0xF;
    let w = ((lo4 as u16) << 12) | ((s as u16) << 8) | (0b10 << 6) | ((hi2 as u16) << 4) | 0x0C;
    w.to_le_bytes()
}

fn xt_callx8(s: u8) -> [u8; 3] {
    // RRR: op0=0, op1=0, op2=0, r=0, s, t=0xE (CALLX8: m=3, n=2 -> r=0, t=0b1110 = 14)
    let w = ((s as u32) << 8) | (0x0Eu32 << 4);
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

fn xt_j(offset: i32) -> [u8; 3] {
    let imm18 = ((offset - 4) & 0x3_FFFF) as u32;
    let w = (imm18 << 6) | 0x06;
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

fn xt_waiti(level: u8) -> [u8; 3] {
    // ST0: op0=0, op1=0, op2=0, r=7, s=level, t=0
    let w = (7u32 << 12) | ((level as u32 & 0xF) << 8);
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

fn xt_call8(pc: u32, target: u32) -> [u8; 3] {
    let pc_aligned = pc & !3;
    let imm18 = (target.wrapping_sub(pc_aligned).wrapping_sub(4) >> 2) & 0x3_FFFF;
    let w = (imm18 << 6) | (2 << 4) | 0x05;
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

#[test]
fn esp32s3_xtensa_uart_gpio_and_rom_stub() {
    let manifest =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configs/soc/esp32/esp32s3.json");
    let config = SocBuilder::load_config(&manifest).expect("load esp32s3.json");

    let uart_out = Arc::new(Mutex::new(Vec::new()));
    let gpio_log = Arc::new(Mutex::new(Vec::new()));
    let mut devices = BoardDevices::default();
    devices
        .uarts
        .insert("UART0".into(), Box::new(CaptureUart(uart_out.clone())));
    devices
        .gpio_listeners
        .entry("GPIO".into())
        .or_default()
        .push((None, Box::new(CaptureGpio(gpio_log.clone()))));

    let (mut machine, _handles) =
        SocBuilder::build_with_engine(&config, None, devices, CpuEngine::Interp)
            .expect("build esp32s3");

    // Place a verified Xtensa `ret_one` ROM stub at 0x4000_0100.
    let stub_addr = 0x4000_0100u32;
    let stub_bytes = encode_xtensa_rom_stub("ret_one").expect("ret_one stub");
    machine
        .address_space_mut()
        .load_bytes(u64::from(stub_addr), &stub_bytes)
        .expect("load rom stub");

    // Program at 0x4037_8000 (IRAM):
    //   call8  stub (returns a10 = 1)
    //   l32r   a2, =0x60000000 (UART0 FIFO)
    //   l32r   a3, =msg_addr
    // loop:
    //   l8ui   a4, a3, 0
    //   beqz.n a4, done
    //   s32i   a4, a2, 0
    //   addi.n a3, a3, 1
    //   j      loop
    // done:
    //   l32r   a5, =0x60004000 (GPIO base)
    //   s32i   a10, a5, 8   (ENABLE = 1 -> GPIO0 output? Wait: ENABLE=0x20/4=8)
    //   s32i   a10, a5, 1   (OUT = 1 -> 0x04/4=1)
    //   waiti  0
    let entry = 0x4037_8000u32;
    // Xtensa PC-relative L32R only addresses literals before PC (up to -256 KiB).
    let lit_base = 0x4037_7F00u32;
    let msg_addr = 0x4037_8140u32;

    let mut code = Vec::new();
    // 0: l32r a8, stub_addr
    code.extend_from_slice(&xt_l32r(8, entry, lit_base + 12));
    // 3: callx8 a8 (calls IROM_MASK stub at 0x4000_0100; returns a10 = 1)
    code.extend_from_slice(&xt_callx8(8));
    // 6: l32r a2, uart0
    code.extend_from_slice(&xt_l32r(2, entry + code.len() as u32, lit_base));
    // 9: l32r a3, msg_addr
    code.extend_from_slice(&xt_l32r(3, entry + code.len() as u32, lit_base + 4));
    // 12: loop: l8ui a4, a3, 0
    let loop_pc = entry + code.len() as u32;
    code.extend_from_slice(&xt_l8ui(4, 3, 0));
    // 15: beqz.n a4, +10 (to done at 25)
    code.extend_from_slice(&xt_beqz_n(4, 10));
    // 17: s32i a4, a2, 0
    code.extend_from_slice(&xt_s32i(4, 2, 0));
    // 20: addi.n a3, a3, 1
    code.extend_from_slice(&xt_addi_n(3, 3, 1));
    // 22: j loop
    let j_pc = entry + code.len() as u32;
    code.extend_from_slice(&xt_j(loop_pc as i32 - j_pc as i32));
    // 25: done: l32r a5, gpio_base
    assert_eq!(entry + code.len() as u32, entry + 25);
    code.extend_from_slice(&xt_l32r(5, entry + code.len() as u32, lit_base + 8));
    // 28: s32i a10, a5, 8 (GPIO ENABLE at +0x20)
    code.extend_from_slice(&xt_s32i(10, 5, 8));
    // 31: s32i a10, a5, 1 (GPIO OUT at +0x04)
    code.extend_from_slice(&xt_s32i(10, 5, 1));
    // 34: waiti 0
    code.extend_from_slice(&xt_waiti(0));

    machine
        .address_space_mut()
        .load_bytes(u64::from(entry), &code)
        .expect("load xtensa code");
    let mut lits = Vec::new();
    lits.extend_from_slice(&0x6000_0000u32.to_le_bytes());
    lits.extend_from_slice(&msg_addr.to_le_bytes());
    lits.extend_from_slice(&0x6000_4000u32.to_le_bytes());
    lits.extend_from_slice(&stub_addr.to_le_bytes());
    machine
        .address_space_mut()
        .load_bytes(u64::from(lit_base), &lits)
        .expect("load lits");
    machine
        .address_space_mut()
        .load_bytes(u64::from(msg_addr), b"HELLO XTENSA\n\0")
        .expect("load msg");

    machine.reset().expect("reset esp32s3");
    // Initialize SP (a1) to top of DRAM.
    machine.write_reg(1, 0x3FCF_FFF0).expect("set sp");

    let report = machine.step_quantum(10_000).expect("run esp32s3");
    let reason = report.stop_reason;
    let text = String::from_utf8(uart_out.lock().expect("uart lock").clone()).expect("utf8");
    let gpios = gpio_log.lock().expect("gpio lock").clone();
    assert_eq!(
        reason,
        rsemu_core::StopReason::Wfi,
        "pc=0x{:08x} a2=0x{:08x} a3=0x{:08x} a4=0x{:08x} a5=0x{:08x} a10=0x{:08x} gpios={gpios:?} uart={text:?}",
        machine.pc(),
        machine.read_reg(2).unwrap_or(0),
        machine.read_reg(3).unwrap_or(0),
        machine.read_reg(4).unwrap_or(0),
        machine.read_reg(5).unwrap_or(0),
        machine.read_reg(10).unwrap_or(0),
    );
    assert_eq!(text, "HELLO XTENSA\n");
    assert!(
        gpios.iter().any(|&(_, pin, high)| pin == 0 && high),
        "expected GPIO0 driven high from ret_one stub return value, got {gpios:?}"
    );
    // Keep helpers referenced so clippy doesn't complain about dead code.
    let _ = (xt_entry(1, 32), xt_call8(0, 0));
}

// RV32I encoders for the Wi-Fi MAC DMA handshake test.
fn rv_lui(rd: u32, imm20: u32) -> u32 {
    (imm20 << 12) | (rd << 7) | 0x37
}
fn rv_addi(rd: u32, rs1: u32, imm12: i32) -> u32 {
    (((imm12 as u32) & 0xFFF) << 20) | (rs1 << 15) | (rd << 7) | 0x13
}
fn rv_andi(rd: u32, rs1: u32, imm12: u32) -> u32 {
    ((imm12 & 0xFFF) << 20) | (rs1 << 15) | (7 << 12) | (rd << 7) | 0x13
}
fn rv_ori(rd: u32, rs1: u32, imm12: u32) -> u32 {
    ((imm12 & 0xFFF) << 20) | (rs1 << 15) | (6 << 12) | (rd << 7) | 0x13
}
fn rv_sw(rs2: u32, rs1: u32, imm12: i32) -> u32 {
    let u = (imm12 as u32) & 0xFFF;
    ((u >> 5) << 25) | (rs2 << 20) | (rs1 << 15) | (2 << 12) | ((u & 0x1F) << 7) | 0x23
}
fn rv_lw(rd: u32, rs1: u32, imm12: i32) -> u32 {
    (((imm12 as u32) & 0xFFF) << 20) | (rs1 << 15) | (2 << 12) | (rd << 7) | 0x03
}
fn rv_beq(rs1: u32, rs2: u32, off: i32) -> u32 {
    let u = off as u32;
    (((u >> 12) & 1) << 31)
        | (((u >> 5) & 0x3F) << 25)
        | (rs2 << 20)
        | (rs1 << 15)
        | (((u >> 1) & 0xF) << 8)
        | (((u >> 11) & 1) << 7)
        | 0x63
}
fn rv_wfi() -> u32 {
    0x1050_0073
}

#[test]
fn esp32c3_wifi_mac_probe_req_receives_virtual_ap_probe_resp() {
    let manifest =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configs/soc/esp32/esp32c3.json");
    let config = SocBuilder::load_config(&manifest).expect("load esp32c3.json");

    let mut devices = BoardDevices::default();
    let medium = VirtualWifiMedium::new(WifiConfig {
        ap_ssid: Some("rsemu-test-ap".to_string()),
        ap_channel: 1,
        enable_internet_nat: false,
        ..WifiConfig::default()
    })
    .expect("create VirtualWifiMedium");
    devices.wifi.insert("WIFI_MAC".into(), Box::new(medium));

    let (mut machine, _handles) =
        SocBuilder::build_with_engine(&config, None, devices, CpuEngine::Interp)
            .expect("build esp32c3");

    // Memory layout inside ESP32-C3 DRAM (`0x3FC8_0000`).
    let sta_mac = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
    let tx_desc_addr = 0x3FC8_1000u32;
    let tx_buf_addr = 0x3FC8_1100u32;
    let rx_desc_addr = 0x3FC8_2000u32;
    let rx_buf_addr = 0x3FC8_2100u32;

    // Build an 802.11 Probe Request (subtype 4, broadcast DA/BSSID, SA=sta_mac, SSID="rsemu-test-ap").
    let mut probe = Vec::new();
    probe.extend_from_slice(&[0x40, 0x00, 0x00, 0x00]); // FC + Duration
    probe.extend_from_slice(&[0xFF; 6]); // Addr1: broadcast
    probe.extend_from_slice(&sta_mac); // Addr2: SA
    probe.extend_from_slice(&[0xFF; 6]); // Addr3: broadcast BSSID
    probe.extend_from_slice(&[0x00, 0x00]); // Seq
    let ssid = b"rsemu-test-ap";
    probe.push(0); // SSID element ID
    probe.push(ssid.len() as u8);
    probe.extend_from_slice(ssid);

    // TX DMA descriptor (12 bytes: size|len|eof|owner, buf_ptr, next_ptr=0).
    let tx_word0 =
        (probe.len() as u32) | ((probe.len() as u32) << DESC_LEN_SHIFT) | DESC_EOF | DESC_OWNER;
    let mut tx_desc = Vec::new();
    tx_desc.extend_from_slice(&tx_word0.to_le_bytes());
    tx_desc.extend_from_slice(&tx_buf_addr.to_le_bytes());
    tx_desc.extend_from_slice(&0u32.to_le_bytes());

    // RX DMA descriptor pointing to rx_buf_addr (size 512, owner=1).
    let rx_word0 = 512u32 | DESC_OWNER;
    let mut rx_desc = Vec::new();
    rx_desc.extend_from_slice(&rx_word0.to_le_bytes());
    rx_desc.extend_from_slice(&rx_buf_addr.to_le_bytes());
    rx_desc.extend_from_slice(&0u32.to_le_bytes());

    machine
        .address_space_mut()
        .load_bytes(u64::from(tx_desc_addr), &tx_desc)
        .expect("load tx desc");
    machine
        .address_space_mut()
        .load_bytes(u64::from(tx_buf_addr), &probe)
        .expect("load probe frame");
    machine
        .address_space_mut()
        .load_bytes(u64::from(rx_desc_addr), &rx_desc)
        .expect("load rx desc");

    // RV32 program in IRAM (`0x4038_0000`) configuring WIFI_MAC, enabling RX & IRQ, triggering TX,
    // waiting via WFI until RX completes, then clearing IRQ and saving INT_STATUS to a0.
    let insns: [u32; 22] = [
        rv_lui(5, 0x60033), // x5 = WIFI_MAC (0x6003_3000)
        // MAC_ADDR0_LOW/HIGH
        rv_lui(6, 0x33221),
        rv_ori(6, 6, 0x102), // 0x3322_1102
        rv_sw(6, 5, REG_MAC_ADDR0_LOW as i32),
        rv_lui(6, 0x00005),
        rv_ori(6, 6, 0x544), // 0x0000_5544
        rv_sw(6, 5, REG_MAC_ADDR0_HIGH as i32),
        // Channel = 1
        rv_addi(6, 0, 1),
        rv_sw(6, 5, REG_CHANNEL as i32),
        // Enable TX + RX interrupts
        rv_addi(6, 0, (INT_TX_COMPLETE | INT_RX_COMPLETE) as i32),
        rv_sw(6, 5, REG_INT_ENA as i32),
        // Set RX_BASE and enable RX (schedules 1ms periodic poll)
        rv_lui(6, rx_desc_addr >> 12),
        rv_sw(6, 5, REG_RX_BASE as i32),
        rv_addi(6, 0, RX_CTRL_ENABLE as i32),
        rv_sw(6, 5, REG_RX_CTRL as i32),
        // Set TX_SLOT0_PLCP0 and trigger TX
        rv_lui(6, tx_desc_addr >> 12),
        rv_sw(6, 5, REG_TX_SLOT0_PLCP0 as i32),
        rv_addi(6, 0, TX_START_TRIGGER as i32),
        rv_sw(6, 5, REG_TX_SLOT0_START as i32),
        // Poll INT_STATUS until INT_RX_COMPLETE arrives.
        rv_lw(10, 5, REG_INT_STATUS as i32), // +76 (loop)
        rv_andi(7, 10, INT_RX_COMPLETE),
        rv_beq(7, 0, -8),
    ];
    let _ = (REG_INT_CLR, REG_TX_DMA_COMPLETE, rv_wfi());
    let mut code = Vec::with_capacity(insns.len() * 4);
    for w in insns {
        code.extend_from_slice(&w.to_le_bytes());
    }
    machine
        .address_space_mut()
        .load_bytes(0x4038_0000, &code)
        .expect("load rv32 code");

    // Advance via `run_for_ps` for 5 ms so the 1 ms RX poll timer fires cleanly.
    machine.reset().expect("reset esp32c3");
    let _ = machine.run_for_ps(ms_to_ps(5)).expect("run 5ms");

    // Check TX descriptor owner bit cleared.
    let mut tx_done_buf = [0u8; 4];
    machine
        .read_mem(u64::from(tx_desc_addr), &mut tx_done_buf)
        .expect("read tx desc");
    let tx_after = u32::from_le_bytes(tx_done_buf);
    assert_eq!(tx_after & DESC_OWNER, 0, "TX owner bit should be cleared");

    // Check RX descriptor received Probe Response (subtype 5 -> FC byte0 == 0x50).
    let mut rx_done_buf = [0u8; 4];
    machine
        .read_mem(u64::from(rx_desc_addr), &mut rx_done_buf)
        .expect("read rx desc");
    let rx_after = u32::from_le_bytes(rx_done_buf);
    assert_eq!(
        rx_after & DESC_OWNER,
        0,
        "RX owner bit should be cleared after receiving Probe Resp"
    );
    let rx_len = ((rx_after >> DESC_LEN_SHIFT) & 0x0FFF) as usize;
    assert!(
        rx_len > RX_PKT_CTRL_LEN + 24,
        "RX length should include 28-byte ctrl header + 802.11 frame, got {rx_len}"
    );
    let mut pkt = vec![0u8; rx_len];
    machine
        .read_mem(u64::from(rx_buf_addr), &mut pkt)
        .expect("read rx buf");
    let frame = &pkt[RX_PKT_CTRL_LEN..];
    assert_eq!(
        frame[0], 0x50,
        "expected 802.11 Probe Response (FC byte0 = 0x50), got 0x{:02x}",
        frame[0]
    );
    assert!(
        frame.windows(ssid.len()).any(|w| w == ssid),
        "expected Probe Response to contain SSID 'rsemu-test-ap'"
    );
    assert!(
        (machine.read_reg(10).expect("read a0") as u32 & (INT_TX_COMPLETE | INT_RX_COMPLETE))
            == (INT_TX_COMPLETE | INT_RX_COMPLETE),
        "expected both TX and RX complete interrupt bits set"
    );
}

fn xt_wsr(t: u8, sr: u8) -> [u8; 3] {
    // RST3 op1=3, op2=1: [op2=1][op1=3][r=0][sr][t][op0=0]
    let w = (1u32 << 20) | (3u32 << 16) | ((sr as u32) << 8) | ((t as u32) << 4);
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

fn xt_movi_n(s: u8, imm7: u8) -> [u8; 2] {
    let hi3 = (imm7 >> 4) & 0x7;
    let lo4 = imm7 & 0xF;
    let w = ((lo4 as u16) << 12) | ((s as u16) << 8) | ((hi3 as u16) << 4) | 0x0C;
    w.to_le_bytes()
}

fn xt_rfe() -> [u8; 3] {
    [0x00, 0x30, 0x00]
}

fn xt_s32c1i(t: u8, s: u8, imm8_words: u8) -> [u8; 3] {
    // op0=2, r=14, s, t, imm8
    let w = ((imm8_words as u32) << 16) | (14u32 << 12) | ((s as u32) << 8) | ((t as u32) << 4) | 2;
    [w as u8, (w >> 8) as u8, (w >> 16) as u8]
}

#[test]
fn esp32c3_real_fw_sta_dhcp_nat_and_port_forward() {
    let fw_path = Path::new(env!("CARGO_MANIFEST_DIR")).join(
        "../../firmware-tests/esp32/esp32c3-wifi-net/target/riscv32imc-unknown-none-elf/release/sta_http",
    );
    if !fw_path.exists() {
        eprintln!(
            "skipping esp32c3_real_fw_sta_dhcp_nat_and_port_forward: {} not built",
            fw_path.display()
        );
        return;
    }

    // Local host HTTP server answering the MCU's outbound NAT GET request.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind host http server");
    let host_http_port = listener.local_addr().expect("local addr").port();
    let host_server = thread::spawn(move || {
        let _ = listener.set_nonblocking(false);
        let (mut stream, _) = listener.accept().expect("accept mcu http client");
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut buf = [0u8; 512];
        let n = stream.read(&mut buf).expect("read http req");
        assert!(
            String::from_utf8_lossy(&buf[..n]).starts_with("GET / "),
            "unexpected req: {:?}",
            String::from_utf8_lossy(&buf[..n])
        );
        stream
            .write_all(b"HTTP/1.0 200 OK\r\nContent-Type: text/plain\r\n\r\nHOST_OK_42")
            .expect("write http resp");
    });

    let manifest =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configs/soc/esp32/esp32c3.json");
    let config = SocBuilder::load_config(&manifest).expect("load esp32c3.json");
    let uart_out = Arc::new(Mutex::new(Vec::new()));
    let medium = Arc::new(Mutex::new(
        VirtualWifiMedium::new(WifiConfig {
            ap_ssid: Some("rsemu-wifi".to_string()),
            ap_channel: 1,
            enable_internet_nat: true,
            port_forwards: vec![PortForward {
                host_port: 0,
                mcu_port: 80,
            }],
            ..WifiConfig::default()
        })
        .expect("create VirtualWifiMedium"),
    ));
    let fwd_port = medium.lock().expect("lock wifi").local_forward_ports()[0];

    let mut devices = BoardDevices::default();
    devices
        .uarts
        .insert("UART0".into(), Box::new(CaptureUart(uart_out.clone())));
    devices
        .wifi
        .insert("WIFI_MAC".into(), Box::new(SharedWifi(medium.clone())));

    let (mut machine, _handles) =
        SocBuilder::build_with_engine(&config, None, devices, CpuEngine::Interp)
            .expect("build esp32c3");
    let image = FirmwareLoader::load_file(&fw_path, 0x4038_0000).expect("load sta_http");
    for seg in image.segments() {
        machine
            .address_space_mut()
            .load_bytes(seg.load_address, &seg.bytes)
            .expect("load segment");
    }
    if let Some(ep) = image.entry_point() {
        machine.set_entry_addr(ep);
    }
    machine.reset().expect("reset");
    // Pass local host HTTP port to firmware via HOST_PORT_MAILBOX (0x3FCD_F800).
    machine
        .write_mem(0x3FCD_F800, &u32::from(host_http_port).to_le_bytes())
        .expect("write host port mailbox");

    let mut host_client: Option<thread::JoinHandle<String>> = None;
    let mut host_spawned = false;
    let mut host_resp = String::new();
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut result_word = 0u32;

    while Instant::now() < deadline {
        let _ = machine.run_for_ps(ms_to_ps(2)).expect("step 2ms");
        if !host_spawned && medium.lock().expect("lock").mcu_ip().is_some() {
            host_spawned = true;
            host_client = Some(thread::spawn(move || {
                let mut s = TcpStream::connect(("127.0.0.1", fwd_port)).expect("connect fwd");
                let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
                s.write_all(b"GET / HTTP/1.0\r\nHost: esp32\r\n\r\n")
                    .expect("write fwd req");
                let mut resp = String::new();
                let _ = s.read_to_string(&mut resp);
                resp
            }));
        }
        if let Some(h) = &host_client
            && h.is_finished()
            && let Some(handle) = host_client.take()
        {
            host_resp = handle.join().expect("join host client");
        }
        let mut rbuf = [0u8; 4];
        if machine.read_mem(0x3FCD_F000, &mut rbuf).is_ok() {
            result_word = u32::from_le_bytes(rbuf);
            if result_word == 0xDEAD_BAD0
                || (result_word == 0xCAFE_57A0 && host_spawned && host_client.is_none())
            {
                break;
            }
        }
    }
    if let Some(handle) = host_client.take() {
        host_resp = handle.join().expect("join host client");
    }
    host_server.join().expect("join host server");

    let uart_text = String::from_utf8_lossy(&uart_out.lock().expect("uart lock")).into_owned();
    assert!(
        uart_text.contains("STA:ASSOC_OK"),
        "missing STA:ASSOC_OK in uart:\n{uart_text}"
    );
    assert!(
        uart_text.contains("STA:DHCP=10.10.0.2"),
        "missing STA:DHCP=10.10.0.2 in uart:\n{uart_text}"
    );
    assert!(
        uart_text.contains("HOST_OK_42"),
        "missing outbound NAT HTTP body HOST_OK_42 in uart:\n{uart_text}"
    );
    assert!(
        uart_text.contains("STA:SERVED_HTTP"),
        "missing STA:SERVED_HTTP in uart:\n{uart_text}"
    );
    assert!(
        host_resp.contains("Hello from ESP32-C3 STA!"),
        "unexpected host forwarded HTTP response: {host_resp:?}\nuart:\n{uart_text}"
    );
    assert_eq!(result_word, 0xCAFE_57A0, "uart:\n{uart_text}");
}

#[test]
fn esp32c3_real_fw_softap_virtual_sta_and_host_http() {
    let fw_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../firmware-tests/esp32/esp32c3-wifi-net/target/riscv32imc-unknown-none-elf/release/softap_http");
    if !fw_path.exists() {
        eprintln!(
            "skipping esp32c3_real_fw_softap_virtual_sta_and_host_http: {} not built",
            fw_path.display()
        );
        return;
    }

    let manifest =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configs/soc/esp32/esp32c3.json");
    let config = SocBuilder::load_config(&manifest).expect("load esp32c3.json");
    let uart_out = Arc::new(Mutex::new(Vec::new()));
    let medium = Arc::new(Mutex::new(
        VirtualWifiMedium::new(WifiConfig {
            ap_ssid: None,
            join_mcu_softap: true,
            enable_internet_nat: false,
            port_forwards: vec![PortForward {
                host_port: 0,
                mcu_port: 80,
            }],
            ..WifiConfig::default()
        })
        .expect("create VirtualWifiMedium"),
    ));
    let fwd_port = medium.lock().expect("lock wifi").local_forward_ports()[0];

    let mut devices = BoardDevices::default();
    devices
        .uarts
        .insert("UART0".into(), Box::new(CaptureUart(uart_out.clone())));
    devices
        .wifi
        .insert("WIFI_MAC".into(), Box::new(SharedWifi(medium.clone())));

    let (mut machine, _handles) =
        SocBuilder::build_with_engine(&config, None, devices, CpuEngine::Interp)
            .expect("build esp32c3");
    let image = FirmwareLoader::load_file(&fw_path, 0x4038_0000).expect("load softap_http");
    for seg in image.segments() {
        machine
            .address_space_mut()
            .load_bytes(seg.load_address, &seg.bytes)
            .expect("load segment");
    }
    if let Some(ep) = image.entry_point() {
        machine.set_entry_addr(ep);
    }
    machine.reset().expect("reset");

    let mut host_client: Option<thread::JoinHandle<String>> = None;
    let mut host_spawned = false;
    let mut host_resp = String::new();
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut result_word = 0u32;

    while Instant::now() < deadline {
        let _ = machine.run_for_ps(ms_to_ps(2)).expect("step 2ms");
        if !host_spawned && medium.lock().expect("lock").mcu_ip().is_some() {
            host_spawned = true;
            host_client = Some(thread::spawn(move || {
                let mut s = TcpStream::connect(("127.0.0.1", fwd_port)).expect("connect fwd");
                let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
                s.write_all(b"GET / HTTP/1.0\r\nHost: softap\r\n\r\n")
                    .expect("write fwd req");
                let mut resp = String::new();
                let _ = s.read_to_string(&mut resp);
                resp
            }));
        }
        if let Some(h) = &host_client
            && h.is_finished()
            && let Some(handle) = host_client.take()
        {
            host_resp = handle.join().expect("join host client");
        }
        let mut rbuf = [0u8; 4];
        if machine.read_mem(0x3FCD_F000, &mut rbuf).is_ok() {
            result_word = u32::from_le_bytes(rbuf);
            if result_word == 0xDEAD_BAD0
                || (result_word == 0xCAFE_A900 && host_spawned && host_client.is_none())
            {
                break;
            }
        }
    }
    if let Some(handle) = host_client.take() {
        host_resp = handle.join().expect("join host client");
    }

    let uart_text = String::from_utf8_lossy(&uart_out.lock().expect("uart lock")).into_owned();
    assert!(
        uart_text.contains("SOFTAP:STA_JOINED"),
        "missing SOFTAP:STA_JOINED in uart:\n{uart_text}"
    );
    assert!(
        uart_text.contains("SOFTAP:SERVED_HTTP"),
        "missing SOFTAP:SERVED_HTTP in uart:\n{uart_text}"
    );
    assert!(
        host_resp.contains("Hello from ESP32-C3 SoftAP!"),
        "unexpected SoftAP HTTP response: {host_resp:?}\nuart:\n{uart_text}"
    );
    assert_eq!(result_word, 0xCAFE_A900, "uart:\n{uart_text}");
}

#[test]
fn esp32s3_xtensa_wifi_mac_and_dual_core_smp() {
    let manifest =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configs/soc/esp32/esp32s3.json");
    let config = SocBuilder::load_config(&manifest).expect("load esp32s3.json");
    assert_eq!(config.cores, 2);

    let mut devices = BoardDevices::default();
    let medium = VirtualWifiMedium::new(WifiConfig {
        ap_ssid: Some("rsemu-s3-ap".to_string()),
        ap_channel: 1,
        enable_internet_nat: false,
        ..WifiConfig::default()
    })
    .expect("create VirtualWifiMedium");
    devices.wifi.insert("WIFI_MAC".into(), Box::new(medium));

    let (mut machine, _handles) =
        SocBuilder::build_with_engine(&config, None, devices, CpuEngine::Interp)
            .expect("build esp32s3 dual-core");
    assert_eq!(machine.core_count(), 2);

    // Part 1: Verify Xtensa Core 0 reuses Esp32WifiMac + VirtualWifiMedium (Probe Req -> Probe Resp).
    let sta_mac = [0x02, 0x33, 0x44, 0x55, 0x66, 0x77];
    let shared_addr = 0x3FC9_0000u32;
    let tx_desc_addr = 0x3FC9_1000u32;
    let tx_buf_addr = 0x3FC9_1100u32;
    let rx_desc_addr = 0x3FC9_2000u32;
    let rx_buf_addr = 0x3FC9_2100u32;

    let mut probe = Vec::new();
    probe.extend_from_slice(&[0x40, 0x00, 0x00, 0x00]);
    probe.extend_from_slice(&[0xFF; 6]);
    probe.extend_from_slice(&sta_mac);
    probe.extend_from_slice(&[0xFF; 6]);
    probe.extend_from_slice(&[0x00, 0x00]);
    let ssid = b"rsemu-s3-ap";
    probe.push(0);
    probe.push(ssid.len() as u8);
    probe.extend_from_slice(ssid);

    let tx_word0 =
        (probe.len() as u32) | ((probe.len() as u32) << DESC_LEN_SHIFT) | DESC_EOF | DESC_OWNER;
    let mut tx_desc = Vec::new();
    tx_desc.extend_from_slice(&tx_word0.to_le_bytes());
    tx_desc.extend_from_slice(&tx_buf_addr.to_le_bytes());
    tx_desc.extend_from_slice(&0u32.to_le_bytes());
    let mut rx_desc = Vec::new();
    rx_desc.extend_from_slice(&(512u32 | DESC_OWNER).to_le_bytes());
    rx_desc.extend_from_slice(&rx_buf_addr.to_le_bytes());
    rx_desc.extend_from_slice(&0u32.to_le_bytes());

    machine
        .address_space_mut()
        .load_bytes(u64::from(tx_desc_addr), &tx_desc)
        .expect("load tx desc");
    machine
        .address_space_mut()
        .load_bytes(u64::from(tx_buf_addr), &probe)
        .expect("load probe");
    machine
        .address_space_mut()
        .load_bytes(u64::from(rx_desc_addr), &rx_desc)
        .expect("load rx desc");

    // Core 0 program (0x4037_8000):
    //   1. Maps SYSTEM FROM_CPU_INTR0 (source 79 -> offset 79*4 = 0x13C) on Core 1 INT_MATRIX (0x600C_2800) to CPU line 0 (L1).
    //   2. Triggers WIFI_MAC TX Probe Req and enables RX.
    //   3. Writes 0x1122_3344 into shared DRAM (0x3FC9_0000).
    //   4. Triggers SYSTEM CPU_INTR_FROM_CPU_0 (0x600C_0030 = 1) to wake Core 1.
    //   5. Loops reading completion flag (0x3FC9_0004) until non-zero, then waiti 0.
    let core0_entry = 0x4037_8000u32;
    let core0_lit = 0x4037_7E00u32;
    let core1_entry = 0x4037_9000u32;
    let core1_lit = 0x4037_8E00u32;
    let core1_vecbase = 0x4037_A000u32;

    let mut c0 = Vec::new();
    c0.extend_from_slice(&xt_l32r(2, core0_entry + c0.len() as u32, core0_lit)); // a2 = WIFI_MAC (0x6003_3000)
    c0.extend_from_slice(&xt_l32r(3, core0_entry + c0.len() as u32, core0_lit + 4)); // a3 = rx_desc_addr
    c0.extend_from_slice(&xt_s32i(3, 2, (REG_RX_BASE / 4) as u8));
    c0.extend_from_slice(&xt_movi_n(4, RX_CTRL_ENABLE as u8));
    c0.extend_from_slice(&xt_s32i(4, 2, (REG_RX_CTRL / 4) as u8));
    c0.extend_from_slice(&xt_l32r(3, core0_entry + c0.len() as u32, core0_lit + 8)); // a3 = tx_desc_addr
    c0.extend_from_slice(&xt_s32i(3, 2, (REG_TX_SLOT0_PLCP0 / 4) as u8));
    c0.extend_from_slice(&xt_s32i(4, 2, (REG_TX_SLOT0_START / 4) as u8));
    // Map source 79 on Core 1 matrix (0x600C_2800 + 79*4 = 0x600C_293C) to line 0.
    c0.extend_from_slice(&xt_l32r(5, core0_entry + c0.len() as u32, core0_lit + 12)); // a5 = 0x600C_293C
    c0.extend_from_slice(&xt_movi_n(6, 0));
    c0.extend_from_slice(&xt_s32i(6, 5, 0));
    // Write 0x1122_3344 into shared DRAM 0x3FC9_0000.
    c0.extend_from_slice(&xt_l32r(7, core0_entry + c0.len() as u32, core0_lit + 16)); // a7 = 0x3FC9_0000
    c0.extend_from_slice(&xt_l32r(8, core0_entry + c0.len() as u32, core0_lit + 20)); // a8 = 0x1122_3344
    c0.extend_from_slice(&xt_s32i(8, 7, 0));
    // Trigger SYSTEM CPU_INTR_FROM_CPU_0 (0x600C_0030 = 1).
    c0.extend_from_slice(&xt_l32r(9, core0_entry + c0.len() as u32, core0_lit + 24)); // a9 = 0x600C_0030
    c0.extend_from_slice(&xt_movi_n(6, 1));
    c0.extend_from_slice(&xt_s32i(6, 9, 0));
    // Wait for Core 1 wake-up and WIFI_MAC RX poll.
    c0.extend_from_slice(&xt_waiti(0));

    let mut c0_lits = Vec::new();
    for v in [
        0x6003_3000u32,
        rx_desc_addr,
        tx_desc_addr,
        0x600C_293Cu32,
        shared_addr,
        0x1122_3344u32,
        0x600C_0030u32,
    ] {
        c0_lits.extend_from_slice(&v.to_le_bytes());
    }

    // Core 1 program (0x4037_9000): set VECBASE=0x4037_A000, enable IRQ line 0 (INTENABLE=1), waiti 0.
    // On wakeup ISR (VECBASE+0x340): atomic S32C1I 0x1122_3344 -> 0x5566_7788 at 0x3FC9_0000,
    // write 1 to 0x3FC9_0004, clear SYSTEM+0x28, RFE.
    let mut c1 = Vec::new();
    c1.extend_from_slice(&xt_l32r(2, core1_entry + c1.len() as u32, core1_lit)); // vecbase
    c1.extend_from_slice(&xt_wsr(2, 231)); // WSR VECBASE
    c1.extend_from_slice(&xt_movi_n(3, 1));
    c1.extend_from_slice(&xt_wsr(3, 228)); // WSR INTENABLE = 1
    c1.extend_from_slice(&xt_waiti(0));
    c1.extend_from_slice(&xt_waiti(0));

    let mut isr = Vec::new();
    let isr_addr = core1_vecbase + 0x340;
    let isr_lit = core1_vecbase + 0x200;
    isr.extend_from_slice(&xt_l32r(4, isr_addr + isr.len() as u32, isr_lit)); // 0x3FC9_0000
    isr.extend_from_slice(&xt_l32r(5, isr_addr + isr.len() as u32, isr_lit + 4)); // 0x1122_3344
    isr.extend_from_slice(&xt_wsr(5, 12)); // WSR SCOMPARE1 = 0x1122_3344
    isr.extend_from_slice(&xt_l32r(6, isr_addr + isr.len() as u32, isr_lit + 8)); // 0x5566_7788
    isr.extend_from_slice(&xt_s32c1i(6, 4, 0)); // atomic CAS -> 0x5566_7788
    isr.extend_from_slice(&xt_movi_n(7, 1));
    isr.extend_from_slice(&xt_s32i(7, 4, 1)); // done flag = 1 at 0x3FC9_0004
    isr.extend_from_slice(&xt_l32r(8, isr_addr + isr.len() as u32, isr_lit + 12)); // 0x600C_0030
    isr.extend_from_slice(&xt_movi_n(7, 0));
    isr.extend_from_slice(&xt_s32i(7, 8, 0)); // clear FROM_CPU_INTR0
    isr.extend_from_slice(&xt_rfe());

    let mut c1_lits = Vec::new();
    c1_lits.extend_from_slice(&core1_vecbase.to_le_bytes());
    let mut isr_lits = Vec::new();
    for v in [shared_addr, 0x1122_3344u32, 0x5566_7788u32, 0x600C_0030u32] {
        isr_lits.extend_from_slice(&v.to_le_bytes());
    }

    machine
        .address_space_mut()
        .load_bytes(u64::from(core0_lit), &c0_lits)
        .expect("c0 lits");
    machine
        .address_space_mut()
        .load_bytes(u64::from(core0_entry), &c0)
        .expect("c0 code");
    machine
        .address_space_mut()
        .load_bytes(u64::from(core1_lit), &c1_lits)
        .expect("c1 lits");
    machine
        .address_space_mut()
        .load_bytes(u64::from(core1_entry), &c1)
        .expect("c1 code");
    machine
        .address_space_mut()
        .load_bytes(u64::from(isr_lit), &isr_lits)
        .expect("isr lits");
    machine
        .address_space_mut()
        .load_bytes(u64::from(isr_addr), &isr)
        .expect("isr code");

    machine.reset().expect("reset esp32s3");
    // Enable CPU line 0 on Core 1 matrix (offset 0x1A0 on Core 1 MMIO) via direct MMIO write.
    machine
        .write_mmio(0x600C_29A0, rsemu_core::AccessWidth::Word, 1)
        .expect("enable core1 int line 0");
    // Start Core 1 before stepping!
    machine
        .start_core(1, Some(u64::from(core1_entry)))
        .expect("start core 1");

    let _ = machine.run_for_ps(ms_to_ps(5)).expect("run 5ms");

    // Verify Core 1 woke via FROM_CPU_INTR0 and atomically swapped 0x1122_3344 -> 0x5566_7788.
    let mut val_buf = [0u8; 4];
    machine
        .read_mem(u64::from(shared_addr), &mut val_buf)
        .expect("read shared word");
    assert_eq!(
        u32::from_le_bytes(val_buf),
        0x5566_7788,
        "expected Core 1 S32C1I atomic swap result in shared DRAM"
    );
    let mut done_buf = [0u8; 4];
    machine
        .read_mem(u64::from(shared_addr + 4), &mut done_buf)
        .expect("read done flag");
    assert_eq!(u32::from_le_bytes(done_buf), 1, "expected Core 1 done flag");

    // Verify Xtensa Core 0 received the Virtual AP Probe Response over WIFI_MAC RX DMA.
    let mut rx_after = [0u8; 4];
    machine
        .read_mem(u64::from(rx_desc_addr), &mut rx_after)
        .expect("read rx desc");
    let rx_w0 = u32::from_le_bytes(rx_after);
    assert_eq!(rx_w0 & DESC_OWNER, 0, "ESP32-S3 RX owner should clear");
    let rx_len = ((rx_w0 >> DESC_LEN_SHIFT) & 0x0FFF) as usize;
    let mut pkt = vec![0u8; rx_len];
    machine
        .read_mem(u64::from(rx_buf_addr), &mut pkt)
        .expect("read rx buf");
    assert_eq!(pkt[RX_PKT_CTRL_LEN], 0x50, "expected 802.11 Probe Response");
    assert!(
        pkt[RX_PKT_CTRL_LEN..]
            .windows(ssid.len())
            .any(|w| w == ssid),
        "expected Probe Response SSID 'rsemu-s3-ap'"
    );
}

#[test]
fn esp32c3_real_fw_sta_wpa2_psk_dhcp_and_http() {
    let fw_path = Path::new(env!("CARGO_MANIFEST_DIR")).join(
        "../../firmware-tests/esp32/esp32c3-wifi-net/target/riscv32imc-unknown-none-elf/release/sta_wpa2",
    );
    if !fw_path.exists() {
        eprintln!(
            "skipping esp32c3_real_fw_sta_wpa2_psk_dhcp_and_http: {} not built",
            fw_path.display()
        );
        return;
    }

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind host http server");
    let host_http_port = listener.local_addr().expect("local addr").port();
    let host_server = thread::spawn(move || {
        let _ = listener.set_nonblocking(false);
        let (mut stream, _) = listener.accept().expect("accept mcu http client");
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut buf = [0u8; 512];
        let n = stream.read(&mut buf).expect("read http req");
        assert!(
            String::from_utf8_lossy(&buf[..n]).starts_with("GET / "),
            "unexpected req: {:?}",
            String::from_utf8_lossy(&buf[..n])
        );
        stream
            .write_all(b"HTTP/1.0 200 OK\r\nContent-Type: text/plain\r\n\r\nHOST_WPA2_OK")
            .expect("write http resp");
    });

    let manifest =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configs/soc/esp32/esp32c3.json");
    let config = SocBuilder::load_config(&manifest).expect("load esp32c3.json");
    let uart_out = Arc::new(Mutex::new(Vec::new()));
    let medium = Arc::new(Mutex::new(
        VirtualWifiMedium::new(WifiConfig {
            ap_ssid: Some("rsemu-wpa2".to_string()),
            ap_password: Some("secret123".to_string()),
            gateway_ip: Ipv4Addr::new(192, 168, 77, 1),
            subnet_prefix: 24,
            lease_ip: Ipv4Addr::new(192, 168, 77, 50),
            enable_internet_nat: true,
            port_forwards: vec![PortForward {
                host_port: 0,
                mcu_port: 80,
            }],
            ..WifiConfig::default()
        })
        .expect("create VirtualWifiMedium"),
    ));
    let fwd_port = medium.lock().expect("lock wifi").local_forward_ports()[0];

    let mut devices = BoardDevices::default();
    devices
        .uarts
        .insert("UART0".into(), Box::new(CaptureUart(uart_out.clone())));
    devices
        .wifi
        .insert("WIFI_MAC".into(), Box::new(SharedWifi(medium.clone())));

    let (mut machine, _handles) =
        SocBuilder::build_with_engine(&config, None, devices, CpuEngine::Interp)
            .expect("build esp32c3");
    let image = FirmwareLoader::load_file(&fw_path, 0x4038_0000).expect("load sta_wpa2");
    for seg in image.segments() {
        machine
            .address_space_mut()
            .load_bytes(seg.load_address, &seg.bytes)
            .expect("load segment");
    }
    if let Some(ep) = image.entry_point() {
        machine.set_entry_addr(ep);
    }
    machine.reset().expect("reset");
    machine
        .write_mem(0x3FCD_F800, &u32::from(host_http_port).to_le_bytes())
        .expect("write host port mailbox");

    let mut host_client: Option<thread::JoinHandle<String>> = None;
    let mut host_spawned = false;
    let mut host_resp = String::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut result_word = 0u32;

    while Instant::now() < deadline {
        let _ = machine.run_for_ps(ms_to_ps(2)).expect("step 2ms");
        if !host_spawned && medium.lock().expect("lock").mcu_ip().is_some() {
            host_spawned = true;
            host_client = Some(thread::spawn(move || {
                let mut s = TcpStream::connect(("127.0.0.1", fwd_port)).expect("connect fwd");
                let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
                s.write_all(b"GET / HTTP/1.0\r\nHost: esp32-wpa2\r\n\r\n")
                    .expect("write fwd req");
                let mut resp = String::new();
                let _ = s.read_to_string(&mut resp);
                resp
            }));
        }
        if let Some(h) = &host_client
            && h.is_finished()
            && let Some(handle) = host_client.take()
        {
            host_resp = handle.join().expect("join host client");
        }
        let mut rbuf = [0u8; 4];
        if machine.read_mem(0x3FCD_F000, &mut rbuf).is_ok() {
            result_word = u32::from_le_bytes(rbuf);
            if result_word == 0xDEAD_BAD0
                || result_word == 0xDEAD_24A2
                || (result_word == 0xCAFE_24A2 && host_spawned && host_client.is_none())
            {
                break;
            }
        }
    }
    if let Some(handle) = host_client.take() {
        host_resp = handle.join().expect("join host client");
    }
    host_server.join().expect("join host server");

    let uart_text = String::from_utf8_lossy(&uart_out.lock().expect("uart lock")).into_owned();
    assert!(
        uart_text.contains("WPA2:4WAY_OK"),
        "missing WPA2:4WAY_OK in uart:\n{uart_text}"
    );
    assert!(
        uart_text.contains("WPA2:DHCP=192.168.77.50"),
        "missing WPA2:DHCP=192.168.77.50 in uart:\n{uart_text}"
    );
    assert!(
        uart_text.contains("HOST_WPA2_OK"),
        "missing outbound NAT HTTP body HOST_WPA2_OK in uart:\n{uart_text}"
    );
    assert!(
        uart_text.contains("WPA2:SERVED_HTTP"),
        "missing WPA2:SERVED_HTTP in uart:\n{uart_text}"
    );
    assert!(
        host_resp.contains("Hello from ESP32-C3 WPA2!"),
        "unexpected host forwarded HTTP response: {host_resp:?}\nuart:\n{uart_text}"
    );
    assert!(
        medium.lock().expect("lock").wpa2_authenticated(),
        "expected wpa2_authenticated() == true"
    );
    assert_eq!(result_word, 0xCAFE_24A2, "uart:\n{uart_text}");
}

#[test]
fn esp32c3_real_fw_sta_wpa2_wrong_password_rejected() {
    let fw_path = Path::new(env!("CARGO_MANIFEST_DIR")).join(
        "../../firmware-tests/esp32/esp32c3-wifi-net/target/riscv32imc-unknown-none-elf/release/sta_wpa2",
    );
    if !fw_path.exists() {
        eprintln!(
            "skipping esp32c3_real_fw_sta_wpa2_wrong_password_rejected: {} not built",
            fw_path.display()
        );
        return;
    }

    let manifest =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configs/soc/esp32/esp32c3.json");
    let config = SocBuilder::load_config(&manifest).expect("load esp32c3.json");
    let uart_out = Arc::new(Mutex::new(Vec::new()));
    let medium = Arc::new(Mutex::new(
        VirtualWifiMedium::new(WifiConfig {
            ap_ssid: Some("rsemu-wpa2".to_string()),
            ap_password: Some("wrongpass".to_string()),
            gateway_ip: Ipv4Addr::new(192, 168, 77, 1),
            subnet_prefix: 24,
            lease_ip: Ipv4Addr::new(192, 168, 77, 50),
            enable_internet_nat: false,
            ..WifiConfig::default()
        })
        .expect("create VirtualWifiMedium"),
    ));

    let mut devices = BoardDevices::default();
    devices
        .uarts
        .insert("UART0".into(), Box::new(CaptureUart(uart_out.clone())));
    devices
        .wifi
        .insert("WIFI_MAC".into(), Box::new(SharedWifi(medium.clone())));

    let (mut machine, _handles) =
        SocBuilder::build_with_engine(&config, None, devices, CpuEngine::Interp)
            .expect("build esp32c3");
    let image = FirmwareLoader::load_file(&fw_path, 0x4038_0000).expect("load sta_wpa2");
    for seg in image.segments() {
        machine
            .address_space_mut()
            .load_bytes(seg.load_address, &seg.bytes)
            .expect("load segment");
    }
    if let Some(ep) = image.entry_point() {
        machine.set_entry_addr(ep);
    }
    machine.reset().expect("reset");

    let deadline = Instant::now() + Duration::from_secs(15);
    let mut result_word = 0u32;
    while Instant::now() < deadline {
        let _ = machine.run_for_ps(ms_to_ps(2)).expect("step 2ms");
        let mut rbuf = [0u8; 4];
        if machine.read_mem(0x3FCD_F000, &mut rbuf).is_ok() {
            result_word = u32::from_le_bytes(rbuf);
            if result_word == 0xDEAD_BAD0
                || result_word == 0xDEAD_24A2
                || result_word == 0xCAFE_24A2
            {
                break;
            }
        }
    }

    let uart_text = String::from_utf8_lossy(&uart_out.lock().expect("uart lock")).into_owned();
    assert!(
        uart_text.contains("WPA2:DEAUTH"),
        "missing WPA2:DEAUTH in uart:\n{uart_text}"
    );
    assert_eq!(result_word, 0xDEAD_24A2, "uart:\n{uart_text}");
    assert!(
        !medium.lock().expect("lock").sta_associated(),
        "expected sta_associated() == false"
    );
    assert!(
        !medium.lock().expect("lock").wpa2_authenticated(),
        "expected wpa2_authenticated() == false"
    );
}

#[test]
fn esp32s3_demo_bin_runs_uart_gpio_and_wifi_probe() {
    let manifest =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configs/soc/esp32/esp32s3.json");
    let fw_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../firmware-tests/esp32/esp32s3/build/esp32s3_demo.bin");
    assert!(
        fw_path.exists(),
        "missing ESP32-S3 demo firmware at {}",
        fw_path.display()
    );
    let config = SocBuilder::load_config(&manifest).expect("load esp32s3.json");

    let uart_out = Arc::new(Mutex::new(Vec::new()));
    let gpio_log = Arc::new(Mutex::new(Vec::new()));
    let medium = Arc::new(Mutex::new(
        VirtualWifiMedium::new(WifiConfig {
            ap_ssid: Some("rsemu-wifi".to_string()),
            ap_channel: 1,
            enable_internet_nat: false,
            ..WifiConfig::default()
        })
        .expect("create VirtualWifiMedium"),
    ));

    let mut devices = BoardDevices::default();
    devices
        .uarts
        .insert("UART0".into(), Box::new(CaptureUart(uart_out.clone())));
    devices
        .gpio_listeners
        .entry("GPIO".into())
        .or_default()
        .push((None, Box::new(CaptureGpio(gpio_log.clone()))));
    devices
        .wifi
        .insert("WIFI_MAC".into(), Box::new(SharedWifi(medium.clone())));

    let (mut machine, _handles) =
        SocBuilder::build_with_engine(&config, None, devices, CpuEngine::Interp)
            .expect("build esp32s3");
    let image = FirmwareLoader::load_file(&fw_path, 0x4037_8000).expect("load esp32s3_demo.bin");
    for seg in image.segments() {
        machine
            .address_space_mut()
            .load_bytes(seg.load_address, &seg.bytes)
            .expect("load demo segment");
    }
    machine.reset().expect("reset esp32s3");

    let _ = machine.run_for_ps(ms_to_ps(5)).expect("run esp32s3 demo");

    let uart_text = String::from_utf8_lossy(&uart_out.lock().expect("uart lock")).into_owned();
    let gpios = gpio_log.lock().expect("gpio lock").clone();
    assert!(
        uart_text.contains("ESP32S3_DEMO:PASS"),
        "expected ESP32S3_DEMO:PASS in UART output:\n{uart_text}"
    );
    assert!(
        gpios.iter().any(|&(_, pin, high)| pin == 0 && high),
        "expected GPIO0 driven HIGH, got {gpios:?}"
    );

    let snap = medium.lock().expect("wifi lock").telemetry_snapshot();
    assert!(
        snap.tx_frames > 0 && snap.rx_frames > 0,
        "expected both Wi-Fi TX Probe Req and RX Probe Resp, got tx={} rx={}",
        snap.tx_frames,
        snap.rx_frames
    );
}

#[test]
fn esp32c3_web_server_serves_multiple_browser_requests_and_toggles_led() {
    let manifest =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configs/soc/esp32/esp32c3.json");
    let fw_path = Path::new(env!("CARGO_MANIFEST_DIR")).join(
        "../../firmware-tests/esp32/esp32c3-wifi-net/target/riscv32imc-unknown-none-elf/release/web_server",
    );
    if !fw_path.exists() {
        eprintln!("skipping: build firmware-tests/esp32/esp32c3-wifi-net first");
        return;
    }
    let config = SocBuilder::load_config(&manifest).expect("load esp32c3.json");

    let uart_out = Arc::new(Mutex::new(Vec::new()));
    let gpio_log = Arc::new(Mutex::new(Vec::new()));
    let medium = Arc::new(Mutex::new(
        VirtualWifiMedium::new(WifiConfig {
            ap_ssid: Some("rsemu-wifi".to_string()),
            ap_channel: 1,
            enable_internet_nat: false,
            port_forwards: vec![PortForward {
                host_port: 0,
                mcu_port: 80,
            }],
            ..WifiConfig::default()
        })
        .expect("create VirtualWifiMedium"),
    ));
    let fwd_port = medium
        .lock()
        .expect("lock")
        .local_forward_ports()
        .into_iter()
        .next()
        .expect("forward port bound");

    let mut devices = BoardDevices::default();
    devices
        .uarts
        .insert("UART0".into(), Box::new(CaptureUart(uart_out.clone())));
    devices
        .gpio_listeners
        .entry("GPIO".into())
        .or_default()
        .push((None, Box::new(CaptureGpio(gpio_log.clone()))));
    devices
        .wifi
        .insert("WIFI_MAC".into(), Box::new(SharedWifi(medium.clone())));

    let (mut machine, _handles) =
        SocBuilder::build_with_engine(&config, None, devices, CpuEngine::Interp)
            .expect("build esp32c3");
    let image = FirmwareLoader::load_file(&fw_path, 0x4038_0000).expect("load web_server");
    for seg in image.segments() {
        machine
            .address_space_mut()
            .load_bytes(seg.load_address, &seg.bytes)
            .expect("load segment");
    }
    if let Some(ep) = image.entry_point() {
        machine.set_entry_addr(ep);
    }
    machine.reset().expect("reset");

    let http_get = move |path: &str| -> String {
        let mut s = TcpStream::connect(("127.0.0.1", fwd_port)).expect("connect forward");
        s.set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        let req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        s.write_all(req.as_bytes()).expect("write req");
        let mut resp = Vec::new();
        let _ = s.read_to_end(&mut resp);
        String::from_utf8_lossy(&resp).into_owned()
    };

    let deadline = Instant::now() + Duration::from_secs(15);
    let mut client_handle: Option<thread::JoinHandle<(String, String, String)>> = None;
    let mut result = None;

    while Instant::now() < deadline {
        let _ = machine.run_for_ps(ms_to_ps(2)).expect("step 2ms");
        if client_handle.is_none() {
            let uart = String::from_utf8_lossy(&uart_out.lock().expect("uart")).into_owned();
            if uart.contains("WEB:HTTP_READY") {
                client_handle = Some(thread::spawn(move || {
                    let r1 = http_get("/");
                    let r2 = http_get("/toggle");
                    let r3 = http_get("/api/status");
                    (r1, r2, r3)
                }));
            }
        } else if client_handle.as_ref().is_some_and(|h| h.is_finished()) {
            result = Some(client_handle.take().unwrap().join().expect("client join"));
            break;
        }
    }

    let (home, toggle, status) = result.unwrap_or_else(|| {
        let uart = String::from_utf8_lossy(&uart_out.lock().expect("uart")).into_owned();
        panic!("timed out waiting for web_server HTTP responses; uart:\n{uart}");
    });
    assert!(home.contains("200 OK"), "home resp:\n{home}");
    assert!(home.contains("ESP32-C3"), "home resp:\n{home}");
    assert!(toggle.contains("302 Found"), "toggle resp:\n{toggle}");
    assert!(status.contains("200 OK"), "status resp:\n{status}");
    assert!(status.contains("\"led\":true"), "status resp:\n{status}");

    let gpios = gpio_log.lock().expect("gpio lock").clone();
    assert!(
        gpios.iter().any(|&(_, pin, high)| pin == 8 && high),
        "expected GPIO8 toggled HIGH, got {gpios:?}"
    );
}
