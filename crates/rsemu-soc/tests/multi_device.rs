//! Multi-chip / multi-board linkage integration tests (`MultiMachine` + `TopologyBuilder`).

use std::path::PathBuf;

use rsemu_core::{MultiMachine, ms_to_ps, us_to_ps};
use rsemu_peripherals::{
    RfMedium, RfMediumConfig, TransparentRadio, TransparentRadioConfig, UartCrossLink,
    UartLinkConfig,
};
use rsemu_soc::{BoardDevices, CpuEngine, SocBuilder, TopologyBuilder};

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Assembles a tiny Thumb-2 STM32F407 program in Flash that enables RCC APB2 USART1,
/// enables USART1 TX/RX, sends `tx_byte`, polls RXNE until it receives a byte, and stores
/// the received byte at SRAM `0x2000_0100`, then spins in `WFI`.
fn make_stm32f4_usart1_peer_image(tx_byte: u8) -> Vec<u8> {
    // Vector table: initial SP = 0x2000_4000, Reset_Handler = 0x0800_0009 (Thumb).
    let mut img = Vec::new();
    img.extend_from_slice(&0x2000_4000u32.to_le_bytes());
    img.extend_from_slice(&0x0800_0009u32.to_le_bytes());

    let push_h = |buf: &mut Vec<u8>, hw: u16| buf.extend_from_slice(&hw.to_le_bytes());
    let push_w = |buf: &mut Vec<u8>, hw1: u16, hw2: u16| {
        buf.extend_from_slice(&hw1.to_le_bytes());
        buf.extend_from_slice(&hw2.to_le_bytes());
    };

    // Helper: MOVW Rd, imm16; MOVT Rd, imm16 (Thumb-2 encoding)
    let emit_mov32 = |buf: &mut Vec<u8>, rd: u16, val: u32| {
        let lo = (val & 0xFFFF) as u16;
        let hi = (val >> 16) as u16;
        for (is_top, imm) in [(false, lo), (true, hi)] {
            let imm4 = (imm >> 12) & 0xF;
            let i = (imm >> 11) & 1;
            let imm3 = (imm >> 8) & 0x7;
            let imm8 = imm & 0xFF;
            let op = if is_top { 0xF2C0 } else { 0xF240 };
            let hw1 = op | (i << 10) | imm4;
            let hw2 = (imm3 << 12) | (rd << 8) | imm8;
            push_w(buf, hw1, hw2);
        }
    };

    // 1. RCC->APB2ENR (0x4002_3844) |= (1 << 4) (USART1EN)
    emit_mov32(&mut img, 0, 0x4002_3844);
    push_h(&mut img, 0x2110); // MOVS r1, #0x10
    push_h(&mut img, 0x6001); // STR r1, [r0, #0]

    // 2. r0 = USART1 base (0x4001_1000)
    emit_mov32(&mut img, 0, 0x4001_1000);

    // 3. USART1->BRR ([r0, #8]) = 0x8B (115200 @ 16MHz)
    push_h(&mut img, 0x218B); // MOVS r1, #0x8B
    push_h(&mut img, 0x6081); // STR r1, [r0, #8]

    // 4. USART1->CR1 ([r0, #12]) = 0x200C (UE | TE | RE)
    emit_mov32(&mut img, 1, 0x0000_200C);
    push_h(&mut img, 0x60C1); // STR r1, [r0, #12]

    // 5. USART1->DR ([r0, #4]) = tx_byte
    push_h(&mut img, 0x2100 | u16::from(tx_byte)); // MOVS r1, #tx_byte
    push_h(&mut img, 0x6041); // STR r1, [r0, #4]

    // 6. Poll USART1->SR ([r0, #0]) bit 5 (RXNE = 0x20):
    //    loop:
    //      LDR r2, [r0, #0]   ; 0x6802
    //      LSLS r2, r2, #26   ; 0x0692 (bit 5 -> bit 31 / N flag)
    //      BPL loop           ; 0xD5FC (-4 bytes => back 2 halfwords)
    push_h(&mut img, 0x6802);
    push_h(&mut img, 0x0692);
    push_h(&mut img, 0xD5FC);

    // 7. Read USART1->DR ([r0, #4]) into r3 and store to 0x2000_0100
    push_h(&mut img, 0x6843); // LDR r3, [r0, #4]
    emit_mov32(&mut img, 4, 0x2000_0100);
    push_h(&mut img, 0x6023); // STR r3, [r4, #0]

    // 8. Sleep forever: WFI; B .
    push_h(&mut img, 0xBF30); // WFI
    push_h(&mut img, 0xE7FD); // B -2 (back to WFI)

    img
}

#[test]
fn dual_stm32f407_uart_cross_link_handshake() {
    let soc_path = workspace_root().join("configs/soc/stm32f4/stm32f407vg.json");
    let soc_cfg = SocBuilder::load_config(&soc_path).expect("load stm32f407vg soc config");

    let link = UartCrossLink::new(UartLinkConfig::from_baud(115_200));

    let mut dev_a = BoardDevices::default();
    dev_a
        .uarts
        .insert("USART1".to_string(), Box::new(link.endpoint_a()));
    let (mut m_a, _) = SocBuilder::build_with_engine(&soc_cfg, None, dev_a, CpuEngine::Interp)
        .expect("build node A");
    m_a.address_space_mut()
        .load_bytes(0x0800_0000, &make_stm32f4_usart1_peer_image(0x5A))
        .expect("load image A");

    let mut dev_b = BoardDevices::default();
    dev_b
        .uarts
        .insert("USART1".to_string(), Box::new(link.endpoint_b()));
    let (mut m_b, _) = SocBuilder::build_with_engine(&soc_cfg, None, dev_b, CpuEngine::Interp)
        .expect("build node B");
    m_b.address_space_mut()
        .load_bytes(0x0800_0000, &make_stm32f4_usart1_peer_image(0xA5))
        .expect("load image B");

    let mut multi = MultiMachine::new(us_to_ps(50));
    multi.add_medium(Box::new(link.clone()));
    multi.add_node("board_a", m_a).expect("add board_a");
    multi.add_node("board_b", m_b).expect("add board_b");
    multi.reset().expect("reset multi");

    let report = multi.run_for_ps(ms_to_ps(5)).expect("run multi");
    assert_eq!(report.fault, None);

    // Verify board_a received 0xA5 from board_b and board_b received 0x5A from board_a.
    let mut rx_a = [0u8; 4];
    let mut rx_b = [0u8; 4];
    multi
        .node("board_a")
        .expect("board_a")
        .read_mem(0x2000_0100, &mut rx_a)
        .expect("read board_a SRAM");
    multi
        .node("board_b")
        .expect("board_b")
        .read_mem(0x2000_0100, &mut rx_b)
        .expect("read board_b SRAM");

    assert_eq!(u32::from_le_bytes(rx_a), 0xA5);
    assert_eq!(u32::from_le_bytes(rx_b), 0x5A);

    let stats = link.stats();
    assert_eq!(stats.a_to_b_delivered, 1);
    assert_eq!(stats.b_to_a_delivered, 1);
}

#[test]
fn topology_builder_links_untouched_board_configs_cross_arch() {
    let root = workspace_root();
    let board_stm32 = root.join("configs/boards/stm32f407-devkit.json");
    let board_esp32 = root.join("configs/boards/esp32c3-devkit.json");
    let elf_stm32 = root.join("firmware-tests/prebuilt/stm32/stm32f407vg/cube_stm32f407.elf");
    let elf_esp32 = root.join("firmware-tests/prebuilt/esp32/esp32c3/hal-esp32c3.elf");
    let soc_stm32 = root.join("configs/soc/stm32f4/stm32f407vg.json");
    let soc_esp32 = root.join("configs/soc/esp32/esp32c3.json");

    let topo_json = serde_json::json!({
        "name": "stm32f407-esp32c3-linked",
        "sync_quantum_us": 200,
        "max_sim_ms": 20,
        "nodes": [
            {
                "id": "fc",
                "board": board_stm32.to_string_lossy(),
                "soc": soc_stm32.to_string_lossy(),
                "elf": elf_stm32.to_string_lossy()
            },
            {
                "id": "comm",
                "board": board_esp32.to_string_lossy(),
                "soc": soc_esp32.to_string_lossy(),
                "elf": elf_esp32.to_string_lossy()
            }
        ],
        "links": [
            {
                "type": "uart",
                "a": { "node": "fc", "uart": "USART2" },
                "b": { "node": "comm", "uart": "UART1" },
                "baud": 115200
            },
            {
                "type": "gpio",
                "from": { "node": "fc", "port": "GPIOA", "pin": 1 },
                "to": { "node": "comm", "port": "GPIO", "pin": 3 }
            }
        ]
    });

    let cfg = TopologyBuilder::load_str(&topo_json.to_string()).expect("parse topology json");
    let mut assembled = TopologyBuilder::build(cfg, CpuEngine::Interp).expect("build topology");

    let report = assembled
        .multi
        .run_for_ps(ms_to_ps(20))
        .expect("run cross-arch topology");
    assert_eq!(report.fault, None);
    assert!(report.total_insns > 10_000);
    assert_eq!(assembled.uart_links.len(), 1);
    assert_eq!(assembled.gpio_wires.len(), 1);
    // Both standalone boards kept their own uart_console automatically.
    assert!(assembled.consoles.contains_key("fc"));
    assert!(assembled.consoles.contains_key("comm"));
}

#[test]
fn topology_builder_wires_wifi_lan_and_rf_nrf24_links() {
    let root = workspace_root();
    let board_stm32 = root.join("configs/boards/stm32f407-devkit.json");
    let board_esp32 = root.join("configs/boards/esp32c3-devkit.json");
    let elf_stm32 = root.join("firmware-tests/prebuilt/stm32/stm32f407vg/cube_stm32f407.elf");
    let elf_esp32 = root.join("firmware-tests/prebuilt/esp32/esp32c3/hal-esp32c3.elf");
    let soc_stm32 = root.join("configs/soc/stm32f4/stm32f407vg.json");
    let soc_esp32 = root.join("configs/soc/esp32/esp32c3.json");

    let topo_json = serde_json::json!({
        "name": "mixed-wifi-lan-and-rf-nrf24",
        "sync_quantum_us": 200,
        "max_sim_ms": 10,
        "nodes": [
            {
                "id": "fc",
                "board": board_stm32.to_string_lossy(),
                "soc": soc_stm32.to_string_lossy(),
                "elf": elf_stm32.to_string_lossy()
            },
            {
                "id": "esp_a",
                "board": board_esp32.to_string_lossy(),
                "soc": soc_esp32.to_string_lossy(),
                "elf": elf_esp32.to_string_lossy()
            },
            {
                "id": "esp_b",
                "board": board_esp32.to_string_lossy(),
                "soc": soc_esp32.to_string_lossy(),
                "elf": elf_esp32.to_string_lossy()
            }
        ],
        "links": [
            {
                "type": "wifi_lan",
                "ssid": "rsemu-fleet",
                "channel": 1,
                "nodes": ["esp_a", "esp_b"]
            },
            {
                "type": "rf",
                "loss_rate": 0.0,
                "endpoints": [
                    {
                        "node": "fc",
                        "kind": "nrf24l01",
                        "spi": "SPI1",
                        "ce": { "port": "GPIOA", "pin": 4 },
                        "csn": { "port": "GPIOA", "pin": 3 },
                        "irq": { "port": "GPIOB", "pin": 0 }
                    },
                    {
                        "node": "esp_a",
                        "kind": "nrf24l01",
                        "spi": "SPI2",
                        "ce": { "port": "GPIO", "pin": 4 },
                        "csn": { "port": "GPIO", "pin": 10 },
                        "irq": { "port": "GPIO", "pin": 5 }
                    }
                ]
            }
        ]
    });

    let cfg = TopologyBuilder::load_str(&topo_json.to_string()).expect("parse mixed topology");
    let mut assembled =
        TopologyBuilder::build(cfg, CpuEngine::Interp).expect("build mixed topology");

    let report = assembled
        .multi
        .run_for_ps(ms_to_ps(10))
        .expect("run 3-node mixed topology");
    assert_eq!(report.fault, None);
    assert_eq!(assembled.wifi_lans.len(), 1);
    assert_eq!(assembled.rf_media.len(), 1);
    assert_eq!(assembled.nrf24_handles.len(), 2);
}

#[test]
fn dual_stm32f407_transparent_telemetry_radio_over_rf_medium() {
    let soc_path = workspace_root().join("configs/soc/stm32f4/stm32f407vg.json");
    let soc_cfg = SocBuilder::load_config(&soc_path).expect("load stm32f407vg");

    let medium = RfMedium::new(RfMediumConfig::default());
    let radio_fc = TransparentRadio::new(medium.clone(), TransparentRadioConfig::default());
    let radio_gcs = TransparentRadio::new(medium.clone(), TransparentRadioConfig::default());

    let mut dev_fc = BoardDevices::default();
    dev_fc
        .uarts
        .insert("USART1".to_string(), Box::new(radio_fc));
    let (mut m_fc, _) =
        SocBuilder::build_with_engine(&soc_cfg, None, dev_fc, CpuEngine::Interp).expect("build fc");
    m_fc.address_space_mut()
        .load_bytes(0x0800_0000, &make_stm32f4_usart1_peer_image(0x3C))
        .expect("load fc image");

    let mut dev_gcs = BoardDevices::default();
    dev_gcs
        .uarts
        .insert("USART1".to_string(), Box::new(radio_gcs));
    let (mut m_gcs, _) = SocBuilder::build_with_engine(&soc_cfg, None, dev_gcs, CpuEngine::Interp)
        .expect("build gcs");
    m_gcs
        .address_space_mut()
        .load_bytes(0x0800_0000, &make_stm32f4_usart1_peer_image(0xC3))
        .expect("load gcs image");

    let mut multi = MultiMachine::new(us_to_ps(50));
    multi.add_medium(Box::new(medium.clone()));
    multi.add_node("fc", m_fc).expect("add fc");
    multi.add_node("gcs", m_gcs).expect("add gcs");
    multi.reset().expect("reset");

    let report = multi.run_for_ps(ms_to_ps(5)).expect("run");
    assert_eq!(report.fault, None);

    let mut rx_fc = [0u8; 4];
    let mut rx_gcs = [0u8; 4];
    multi
        .node("fc")
        .expect("fc")
        .read_mem(0x2000_0100, &mut rx_fc)
        .expect("read fc SRAM");
    multi
        .node("gcs")
        .expect("gcs")
        .read_mem(0x2000_0100, &mut rx_gcs)
        .expect("read gcs SRAM");

    assert_eq!(u32::from_le_bytes(rx_fc), 0xC3);
    assert_eq!(u32::from_le_bytes(rx_gcs), 0x3C);
    assert_eq!(medium.stats().packets_delivered, 2);
}

#[test]
fn topology_builder_wires_sx1262_sx1280_and_transparent_uart() {
    let root = workspace_root();
    let board_stm32 = root.join("configs/boards/stm32f407-devkit.json");
    let board_esp32 = root.join("configs/boards/esp32c3-devkit.json");
    let elf_stm32 = root.join("firmware-tests/prebuilt/stm32/stm32f407vg/cube_stm32f407.elf");
    let elf_esp32 = root.join("firmware-tests/prebuilt/esp32/esp32c3/hal-esp32c3.elf");
    let soc_stm32 = root.join("configs/soc/stm32f4/stm32f407vg.json");
    let soc_esp32 = root.join("configs/soc/esp32/esp32c3.json");

    let topo_json = serde_json::json!({
        "name": "fc-elrs-lora-telemetry",
        "sync_quantum_us": 200,
        "max_sim_ms": 10,
        "nodes": [
            {
                "id": "fc",
                "board": board_stm32.to_string_lossy(),
                "soc": soc_stm32.to_string_lossy(),
                "elf": elf_stm32.to_string_lossy()
            },
            {
                "id": "gcs",
                "board": board_esp32.to_string_lossy(),
                "soc": soc_esp32.to_string_lossy(),
                "elf": elf_esp32.to_string_lossy()
            }
        ],
        "links": [
            {
                "type": "rf",
                "endpoints": [
                    {
                        "node": "fc",
                        "kind": "sx1280",
                        "spi": "SPI1",
                        "csn": { "port": "GPIOA", "pin": 4 },
                        "irq": { "port": "GPIOB", "pin": 0 }
                    },
                    {
                        "node": "gcs",
                        "kind": "sx1280",
                        "spi": "SPI2",
                        "csn": { "port": "GPIO", "pin": 10 },
                        "irq": { "port": "GPIO", "pin": 5 }
                    }
                ]
            },
            {
                "type": "rf",
                "endpoints": [
                    {
                        "node": "fc",
                        "kind": "transparent_uart",
                        "uart": "USART2",
                        "freq_hz": 915000000,
                        "net_id": 25,
                        "baud": 57600
                    },
                    {
                        "node": "gcs",
                        "kind": "transparent_uart",
                        "uart": "UART1",
                        "freq_hz": 915000000,
                        "net_id": 25,
                        "baud": 57600
                    }
                ]
            }
        ]
    });

    let cfg = TopologyBuilder::load_str(&topo_json.to_string()).expect("parse phase4 topology");
    let mut assembled = TopologyBuilder::build(cfg, CpuEngine::Interp).expect("build phase4");
    let report = assembled
        .multi
        .run_for_ps(ms_to_ps(10))
        .expect("run phase4 topology");
    assert_eq!(report.fault, None);
    assert_eq!(assembled.rf_media.len(), 2);
    assert_eq!(assembled.sx1280_handles.len(), 2);
}
