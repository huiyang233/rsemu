use rsemu_core::{
    AccessWidth, ClockTree, DispatchEnv, EventScheduler, NullInterruptController, StopReason,
};
use rsemu_ip_esp32::{encode_rom_stub, encode_xtensa_rom_stub, rom_xtensa_md5};
use rsemu_soc::{BoardDevices, CpuEngine, SocBuilder};

fn load_esp_cfg(sub: &str) -> rsemu_soc::SocConfig {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../configs/soc")
        .join(sub);
    SocBuilder::load_config(&path).unwrap()
}

#[test]
fn xtensa_rom_stubs_and_md5_execute_correctly() {
    let cfg = load_esp_cfg("esp32/esp32s3.json");
    let (mut machine, _handles) =
        SocBuilder::build_with_engine(&cfg, None, BoardDevices::default(), CpuEngine::Interp)
            .unwrap();
    let entry = 0x4037_8000u64;
    let buf_dst = 0x3FC9_0000u64;
    let buf_src = 0x3FC9_0100u64;
    let buf_out = 0x3FC9_0200u64;
    let stub_base = 0x4037_9000u64;
    let lit_addr = 0x4037_7F00u64;
    // offset from 0x4037_8000: ((0x4037_7F00) - ((0x4037_8000 + 3) & !3)) / 4 = -64
    let imm16 = ((-64i16) as u16).to_le_bytes();
    let tramp = vec![
        0x81, imm16[0], imm16[1], // 0: l32r a8, 0x4037_7F00
        0xE0, 0x08, 0x00, //       3: callx8 a8
        0x00, 0x70, 0x00, //       6: waiti 0
    ];
    machine
        .address_space_mut()
        .load_bytes(entry, &tramp)
        .unwrap();
    let load_stub = |m: &mut rsemu_core::SimMachine, slot: u64, code: &[u8]| {
        let addr = stub_base + slot * 0x200;
        let sp = m.address_space_mut();
        sp.load_bytes(addr, code).unwrap();
        sp.load_bytes(lit_addr, &(addr as u32).to_le_bytes())
            .unwrap();
    };

    // 1. Test ashldi3((1u64 << 30) | 1, 4) -> 0x4_0000_0010
    load_stub(&mut machine, 0, &encode_xtensa_rom_stub("ashldi3").unwrap());

    // Run ashldi3(0x0000_0000_4000_0001, 4) -> 0x0000_0004_0000_0010 (a10=lo, a11=hi after call8)
    machine.set_entry_addr(entry);
    machine.reset().unwrap();
    machine.write_reg(10, 0x4000_0001).unwrap();
    machine.write_reg(11, 0).unwrap();
    machine.write_reg(12, 4).unwrap();
    let r = machine.step_quantum(64).unwrap();
    assert_eq!(r.stop_reason, StopReason::Wfi);
    assert_eq!(machine.read_reg(10).unwrap(), 0x0000_0010);
    assert_eq!(machine.read_reg(11).unwrap(), 0x0000_0004);

    // 2. Test lshrdi3(0x0000_0004_0000_0010, 4) -> 0x0000_0000_4000_0001
    load_stub(&mut machine, 1, &encode_xtensa_rom_stub("lshrdi3").unwrap());
    machine.reset().unwrap();
    machine.write_reg(10, 0x0000_0010).unwrap();
    machine.write_reg(11, 0x0000_0004).unwrap();
    machine.write_reg(12, 4).unwrap();
    let r = machine.step_quantum(64).unwrap();
    assert_eq!(r.stop_reason, StopReason::Wfi);
    assert_eq!(machine.read_reg(10).unwrap(), 0x4000_0001);
    assert_eq!(machine.read_reg(11).unwrap(), 0);

    // 2b. Test ashrdi3(0x8000_0000_0000_0000, 4) -> 0xF800_0000_0000_0000
    load_stub(&mut machine, 2, &encode_xtensa_rom_stub("ashrdi3").unwrap());
    machine.reset().unwrap();
    machine.write_reg(10, 0).unwrap();
    machine.write_reg(11, 0x8000_0000).unwrap();
    machine.write_reg(12, 4).unwrap();
    let r = machine.step_quantum(64).unwrap();
    assert_eq!(r.stop_reason, StopReason::Wfi);
    assert_eq!(machine.read_reg(10).unwrap(), 0);
    assert_eq!(machine.read_reg(11).unwrap(), 0xF800_0000);

    // 2c. Test bswapdi2(0x5566_7788_1122_3344) -> 0x4433_2211_8877_6655
    load_stub(
        &mut machine,
        3,
        &encode_xtensa_rom_stub("bswapdi2").unwrap(),
    );
    machine.reset().unwrap();
    machine.write_reg(10, 0x1122_3344).unwrap();
    machine.write_reg(11, 0x5566_7788).unwrap();
    let r = machine.step_quantum(128).unwrap();
    assert_eq!(r.stop_reason, StopReason::Wfi);
    assert_eq!(machine.read_reg(10).unwrap(), 0x8877_6655);
    assert_eq!(machine.read_reg(11).unwrap(), 0x4433_2211);

    // 2d. Test empty_str returns a valid pointer to '\0'
    load_stub(
        &mut machine,
        4,
        &encode_xtensa_rom_stub("empty_str").unwrap(),
    );
    machine.reset().unwrap();
    let r = machine.step_quantum(64).unwrap();
    assert_eq!(r.stop_reason, StopReason::Wfi);
    let ptr = machine.read_reg(10).unwrap();
    let mut nul = [0xFFu8; 1];
    machine
        .address_space_mut()
        .read_mem_bytes(ptr, &mut nul)
        .unwrap();
    assert_eq!(nul[0], 0);

    // 3. Test memchr("abc\x80z", 0xFFFF_FF80, 5) -> ptr to byte 3 (must truncate c to u8!)
    load_stub(&mut machine, 5, &encode_xtensa_rom_stub("memchr").unwrap());
    machine
        .address_space_mut()
        .load_bytes(buf_src, b"abc\x80z")
        .unwrap();
    machine.reset().unwrap();
    machine.write_reg(10, buf_src).unwrap();
    machine.write_reg(11, 0xFFFF_FF80).unwrap();
    machine.write_reg(12, 5).unwrap();
    let r = machine.step_quantum(128).unwrap();
    assert_eq!(r.stop_reason, StopReason::Wfi);
    assert_eq!(machine.read_reg(10).unwrap(), buf_src + 3);

    // 4. Test strcat("hi ", "s3") -> "hi s3\0"
    load_stub(&mut machine, 6, &encode_xtensa_rom_stub("strcat").unwrap());
    {
        let space = machine.address_space_mut();
        space.load_bytes(buf_dst, b"hi \0\0\0\0").unwrap();
        space.load_bytes(buf_src, b"s3\0").unwrap();
    }
    machine.reset().unwrap();
    machine.write_reg(10, buf_dst).unwrap();
    machine.write_reg(11, buf_src).unwrap();
    let r = machine.step_quantum(128).unwrap();
    assert_eq!(r.stop_reason, StopReason::Wfi);
    let mut got = [0u8; 6];
    machine.read_mem(buf_dst, &mut got).unwrap();
    assert_eq!(&got, b"hi s3\0");

    // 5. Test itoa(-42, buf_out, 10) -> "-42\0"
    load_stub(&mut machine, 7, &encode_xtensa_rom_stub("itoa").unwrap());
    machine.reset().unwrap();
    machine.write_reg(10, (-42i32) as u32 as u64).unwrap();
    machine.write_reg(11, buf_out).unwrap();
    machine.write_reg(12, 10).unwrap();
    let r = machine.step_quantum(256).unwrap();
    assert_eq!(r.stop_reason, StopReason::Wfi);
    let mut got = [0u8; 4];
    machine.read_mem(buf_out, &mut got).unwrap();
    assert_eq!(&got, b"-42\0");

    // 6. Test RFC 1321 MD5("abc") == 900150983cd24fb0d6963f7d28e17f72
    let ctx_addr = 0x3FC9_0300u64;
    let msg_addr = 0x3FC9_0400u64;
    let dig_addr = 0x3FC9_0500u64;
    {
        let space = machine.address_space_mut();
        space.load_bytes(msg_addr, b"abc").unwrap();
        // Verify MD5 blob was already loaded into IROM_MASK by SocBuilder!
        let mut first4 = [0u8; 4];
        space
            .read_mem_bytes(rom_xtensa_md5::XTENSA_MD5_BASE, &mut first4)
            .unwrap();
        assert_eq!(first4, rom_xtensa_md5::XTENSA_MD5_BLOB[..4]);
    }
    for (target, a10, a11, a12) in [
        (rom_xtensa_md5::XTENSA_MD5_INIT_ADDR, ctx_addr, 0u64, 0u64),
        (
            rom_xtensa_md5::XTENSA_MD5_UPDATE_ADDR,
            ctx_addr,
            msg_addr,
            3u64,
        ),
        (
            rom_xtensa_md5::XTENSA_MD5_FINAL_ADDR,
            dig_addr,
            ctx_addr,
            0u64,
        ),
    ] {
        let mut ctx_buf = [0u8; 88];
        machine.read_mem(ctx_addr, &mut ctx_buf).unwrap();
        {
            let space = machine.address_space_mut();
            space.load_bytes(ctx_addr, &ctx_buf).unwrap();
            space
                .load_bytes(lit_addr, &(target as u32).to_le_bytes())
                .unwrap();
        }
        machine.reset().unwrap();
        machine.write_reg(10, a10).unwrap();
        machine.write_reg(11, a11).unwrap();
        machine.write_reg(12, a12).unwrap();
        let (_insns, stop_reason) = machine.run_insns_with_reason(32_768).unwrap();
        assert_eq!(stop_reason, StopReason::Wfi, "target {target:#x}");
    }
    let mut digest = [0u8; 16];
    machine.read_mem(dig_addr, &mut digest).unwrap();
    assert_eq!(
        digest,
        [
            0x90, 0x01, 0x50, 0x98, 0x3c, 0xd2, 0x4f, 0xb0, 0xd6, 0x96, 0x3f, 0x7d, 0x28, 0xe1,
            0x7f, 0x72
        ]
    );
}

#[test]
fn rv32_rom_stubs_shift_and_printf_uart0_work() {
    let cfg = load_esp_cfg("esp32/esp32c3.json");
    let uart = rsemu_peripherals::VirtualUart::new();
    let uart_h = uart.handle();
    let mut devs = BoardDevices::default();
    devs.uarts.insert("UART0".to_string(), Box::new(uart));
    let (mut machine, _handles) =
        SocBuilder::build_with_engine(&cfg, None, devs, CpuEngine::Interp).unwrap();

    let entry = 0x4038_0000u64;
    let stub_addr = 0x4038_1000u64;
    let fmt_addr = 0x3FC9_0000u64;
    let str_addr = 0x3FC9_0100u64;

    // Trampoline: jalr ra, t0, 0 (t0 = stub_addr); wfi
    {
        let space = machine.address_space_mut();
        space
            .load_bytes(entry, &0x0002_80E7u32.to_le_bytes())
            .unwrap(); // jalr ra, t0, 0
        space
            .load_bytes(entry + 4, &0x1050_0073u32.to_le_bytes())
            .unwrap(); // wfi
    }

    // 1. Test ashldi3 + lshrdi3 + ashrdi3 + bswapdi2 (distinct addresses avoid decode-cache aliasing)
    for (idx, (kind, a0, a1, a2, exp0, exp1)) in [
        ("ashldi3", 0x4000_0001u32, 0u32, 4u32, 0x0000_0010u32, 4u32),
        ("lshrdi3", 0x0000_0010u32, 4u32, 4u32, 0x4000_0001u32, 0u32),
        (
            "ashrdi3",
            0x0000_0000u32,
            0x8000_0000u32,
            4u32,
            0u32,
            0xF800_0000u32,
        ),
        (
            "bswapdi2",
            0x1122_3344u32,
            0x5566_7788u32,
            0u32,
            0x8877_6655u32,
            0x4433_2211u32,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let addr = stub_addr + (idx as u64) * 0x200;
        let code = encode_rom_stub(kind).unwrap();
        machine.address_space_mut().load_bytes(addr, &code).unwrap();
        machine.set_entry_addr(entry);
        machine.reset().unwrap();
        machine.write_reg(5, addr).unwrap(); // t0
        machine.write_reg(10, a0 as u64).unwrap();
        machine.write_reg(11, a1 as u64).unwrap();
        machine.write_reg(12, a2 as u64).unwrap();
        let r = machine.step_quantum(128).unwrap();
        assert_eq!(r.stop_reason, StopReason::Wfi, "{kind}");
        assert_eq!(machine.read_reg(10).unwrap() as u32, exp0, "{kind} a0");
        assert_eq!(machine.read_reg(11).unwrap() as u32, exp1, "{kind} a1");
    }

    // 2. Test printf_uart0 with %-s, %X, %p, %i, and %lld
    let printf_addr = stub_addr + 0x1000;
    let printf_code = encode_rom_stub("printf_uart0").unwrap();
    {
        let space = machine.address_space_mut();
        space.load_bytes(printf_addr, &printf_code).unwrap();
        space.load_bytes(fmt_addr, b"%-s %X %p %i %lld\0").unwrap();
        space.load_bytes(str_addr, b"ok\0").unwrap();
    }
    machine.reset().unwrap();
    machine.write_reg(5, printf_addr).unwrap(); // t0
    machine.write_reg(10, fmt_addr).unwrap(); // a0 = fmt
    machine.write_reg(11, str_addr).unwrap(); // a1 = "ok"
    machine.write_reg(12, 0xABu64).unwrap(); // a2 = 0xAB -> "AB"
    machine.write_reg(13, 0x1234u64).unwrap(); // a3 = ptr -> "0x1234"
    machine.write_reg(14, (-7i32) as u32 as u64).unwrap(); // a4 = -7 -> "-7"
    // a5 skipped by ILP32 8-byte alignment for %lld; a6:a7 = 0x0000_0001_0000_0000 (4294967296)
    machine.write_reg(16, 0u64).unwrap();
    machine.write_reg(17, 1u64).unwrap();
    let r = machine.step_quantum(32768).unwrap();
    assert_eq!(r.stop_reason, StopReason::Wfi);
    assert_eq!(uart_h.tx_string(), "ok AB 0x1234 -7 4294967296");

    // 3. Test systimer_hal_set_alarm_period masks to 26 bits (does not clobber bits 31:30).
    let st_addr = stub_addr + 0x2000;
    let st_code = encode_rom_stub("systimer_hal_set_alarm_period").unwrap();
    let hal_addr = 0x3FC9_0200u64;
    let fake_st = 0x3FC9_0300u64;
    {
        let space = machine.address_space_mut();
        space.load_bytes(st_addr, &st_code).unwrap();
        space
            .load_bytes(hal_addr, &(fake_st as u32).to_le_bytes())
            .unwrap();
        // Pre-set TARGET0_CONF (offset 0x34) with PERIOD_MODE (bit 30) | TIMER_UNIT_SEL (bit 31).
        space
            .load_bytes(fake_st + 0x34, &0xC000_0000u32.to_le_bytes())
            .unwrap();
    }
    machine.reset().unwrap();
    machine.write_reg(5, st_addr).unwrap();
    machine.write_reg(10, hal_addr).unwrap();
    machine.write_reg(11, 0).unwrap();
    // 0x0040_0005 << 4 = 0x0400_0050 -> masked to 26 bits must be 0x0000_0050.
    machine.write_reg(12, 0x0040_0005).unwrap();
    let r = machine.step_quantum(128).unwrap();
    assert_eq!(r.stop_reason, StopReason::Wfi);
    let mut conf = [0u8; 4];
    machine.read_mem(fake_st + 0x34, &mut conf).unwrap();
    assert_eq!(u32::from_le_bytes(conf), 0xC000_0050);

    // Silence unused import warning cleanly
    let _ = (
        AccessWidth::Word,
        ClockTree::new,
        EventScheduler::new,
        NullInterruptController,
        std::mem::size_of::<DispatchEnv>,
    );
}

#[test]
fn xtensa_utoa_and_isatty_rom_stubs() {
    let cfg = load_esp_cfg("esp32/esp32s3.json");
    let (mut machine, _handles) =
        SocBuilder::build_with_engine(&cfg, None, BoardDevices::default(), CpuEngine::Interp)
            .unwrap();
    let entry = 0x4037_8000u64;
    let buf_out = 0x3FC9_0200u64;
    let lit_addr = 0x4037_7F00u64;
    let imm16 = ((-64i16) as u16).to_le_bytes();
    let tramp = vec![
        0x81, imm16[0], imm16[1], // l32r a8, 0x4037_7F00
        0xE0, 0x08, 0x00, //       callx8 a8
        0x00, 0x70, 0x00, //       waiti 0
    ];
    machine
        .address_space_mut()
        .load_bytes(entry, &tramp)
        .unwrap();
    machine.set_entry_addr(entry);

    // 1. Test utoa(0xFFFF_FFFF, buf_out, 10) at ROM 0x4000_14B8 -> "4294967295" (unsigned!)
    machine
        .address_space_mut()
        .load_bytes(lit_addr, &0x4000_14B8u32.to_le_bytes())
        .unwrap();
    machine.reset().unwrap();
    machine.write_reg(10, 0xFFFF_FFFF).unwrap();
    machine.write_reg(11, buf_out).unwrap();
    machine.write_reg(12, 10).unwrap();
    let r = machine.step_quantum(512).unwrap();
    assert_eq!(r.stop_reason, StopReason::Wfi);
    assert_eq!(machine.read_reg(10).unwrap(), buf_out);
    let mut out = [0u8; 11];
    machine.read_mem(buf_out, &mut out).unwrap();
    assert_eq!(&out, b"4294967295\0");

    // 2. Test utoa(0xDEAD_BEEF, buf_out, 16) -> "deadbeef"
    machine.reset().unwrap();
    machine.write_reg(10, 0xDEAD_BEEF).unwrap();
    machine.write_reg(11, buf_out).unwrap();
    machine.write_reg(12, 16).unwrap();
    let r = machine.step_quantum(512).unwrap();
    assert_eq!(r.stop_reason, StopReason::Wfi);
    let mut hex_out = [0u8; 9];
    machine.read_mem(buf_out, &mut hex_out).unwrap();
    assert_eq!(&hex_out, b"deadbeef\0");

    // 3. Test _isatty_r at ROM 0x4000_126C returns 1
    machine
        .address_space_mut()
        .load_bytes(lit_addr, &0x4000_126Cu32.to_le_bytes())
        .unwrap();
    machine.reset().unwrap();
    machine.write_reg(10, 0x3FC9_0000).unwrap();
    machine.write_reg(11, 1).unwrap();
    let r = machine.step_quantum(64).unwrap();
    assert_eq!(r.stop_reason, StopReason::Wfi);
    assert_eq!(machine.read_reg(10).unwrap(), 1);
}

#[test]
fn stm32f4_system_mem_uid_and_cal_mapped() {
    let cfg = load_esp_cfg("stm32f4/stm32f405rg.json");
    let (mut machine, _handles) =
        SocBuilder::build_with_engine(&cfg, None, BoardDevices::default(), CpuEngine::Interp)
            .unwrap();
    machine.reset().unwrap();
    let mut uid = [0u8; 12];
    machine
        .address_space()
        .read_mem_bytes(0x1FFF_7A10, &mut uid)
        .unwrap();
    assert_ne!(uid, [0u8; 12]);
    let mut flash_kb = [0u8; 2];
    machine
        .address_space()
        .read_mem_bytes(0x1FFF_7A22, &mut flash_kb)
        .unwrap();
    assert_eq!(u16::from_le_bytes(flash_kb), 1024);
    let mut vrefint_cal = [0u8; 2];
    machine
        .address_space()
        .read_mem_bytes(0x1FFF_7A2A, &mut vrefint_cal)
        .unwrap();
    assert_ne!(u16::from_le_bytes(vrefint_cal), 0);
}

#[test]
fn esp32c3_rom_rv32_md5_and_strlcpy() {
    let cfg = load_esp_cfg("esp32/esp32c3.json");
    let (mut machine, _handles) =
        SocBuilder::build_with_engine(&cfg, None, BoardDevices::default(), CpuEngine::Interp)
            .unwrap();
    let entry: u64 = 0x4038_0000;
    let ctx_addr: u32 = 0x3FC8_2000;
    let msg_addr: u32 = 0x3FC8_2100;
    let digest_addr: u32 = 0x3FC8_2200;
    let dst_addr: u32 = 0x3FC8_2300;
    machine
        .address_space_mut()
        .load_bytes(msg_addr as u64, b"abc\0")
        .unwrap();

    // Small RV32I harness: jalr ra, t0, 0; wfi (0x1050_0073)
    let tramp: [u32; 2] = [0x0002_80E7, 0x1050_0073];
    let mut code = Vec::new();
    for w in tramp {
        code.extend_from_slice(&w.to_le_bytes());
    }
    machine
        .address_space_mut()
        .load_bytes(entry, &code)
        .unwrap();
    machine.set_entry_addr(entry);

    let call_rv32 =
        |m: &mut rsemu_core::SimMachine, fn_addr: u64, a0: u64, a1: u64, a2: u64| -> u64 {
            m.reset().unwrap();
            m.write_reg(2, 0x3FCA_0000).unwrap(); // sp
            m.write_reg(5, fn_addr).unwrap(); // t0
            m.write_reg(10, a0).unwrap(); // a0
            m.write_reg(11, a1).unwrap(); // a1
            m.write_reg(12, a2).unwrap(); // a2
            let r = m.step_quantum(4096).unwrap();
            assert_eq!(r.stop_reason, StopReason::Wfi);
            m.read_reg(10).unwrap()
        };

    // 1. RFC 1321 MD5("abc") == 900150983cd24fb0d6963f7d28e17f72
    call_rv32(&mut machine, 0x4000_0614, ctx_addr.into(), 0, 0);
    let mut ctx_buf = [0u8; 88];
    machine.read_mem(ctx_addr as u64, &mut ctx_buf).unwrap();
    machine
        .address_space_mut()
        .load_bytes(ctx_addr as u64, &ctx_buf)
        .unwrap();
    call_rv32(
        &mut machine,
        0x4000_0618,
        ctx_addr.into(),
        msg_addr.into(),
        3,
    );
    machine.read_mem(ctx_addr as u64, &mut ctx_buf).unwrap();
    machine
        .address_space_mut()
        .load_bytes(ctx_addr as u64, &ctx_buf)
        .unwrap();
    call_rv32(
        &mut machine,
        0x4000_061C,
        digest_addr.into(),
        ctx_addr.into(),
        0,
    );
    let mut digest = [0u8; 16];
    machine.read_mem(digest_addr as u64, &mut digest).unwrap();
    assert_eq!(
        digest,
        [
            0x90, 0x01, 0x50, 0x98, 0x3c, 0xd2, 0x4f, 0xb0, 0xd6, 0x96, 0x3f, 0x7d, 0x28, 0xe1,
            0x7f, 0x72,
        ]
    );

    // 2. strlcpy(dst, "abc", 3) -> returns 3, writes "ab\0"
    let ret = call_rv32(
        &mut machine,
        0x4000_03F0,
        dst_addr.into(),
        msg_addr.into(),
        3,
    );
    assert_eq!(ret, 3);
    let mut out = [0u8; 3];
    machine.read_mem(dst_addr as u64, &mut out).unwrap();
    assert_eq!(&out, b"ab\0");
}

#[test]
fn esp32s3_rom_isprint_and_strlcpy() {
    let cfg = load_esp_cfg("esp32/esp32s3.json");
    let (mut machine, _handles) =
        SocBuilder::build_with_engine(&cfg, None, BoardDevices::default(), CpuEngine::Interp)
            .unwrap();
    let entry: u64 = 0x4037_8000;
    let lit_addr: u64 = 0x4037_7FFC;
    let src_addr: u64 = 0x3FC9_2000;
    let dst_addr: u64 = 0x3FC9_2100;
    machine
        .address_space_mut()
        .load_bytes(src_addr, b"hello\0")
        .unwrap();
    let tramp: [u8; 9] = [
        0x81, 0xFF, 0xFF, // l32r a8, 0x4037_7FFC
        0xE0, 0x08, 0x00, // callx8 a8
        0x00, 0x70, 0x00, // waiti 0
    ];
    machine
        .address_space_mut()
        .load_bytes(entry, &tramp)
        .unwrap();
    machine.set_entry_addr(entry);

    // 1. isprint('A') == 1, isprint('\n') == 0
    machine
        .address_space_mut()
        .load_bytes(lit_addr, &0x4000_12E4u32.to_le_bytes())
        .unwrap();
    machine.reset().unwrap();
    machine.write_reg(10, u64::from(b'A')).unwrap();
    let r = machine.step_quantum(64).unwrap();
    assert_eq!(r.stop_reason, StopReason::Wfi);
    assert_eq!(machine.read_reg(10).unwrap(), 1);

    machine.reset().unwrap();
    machine.write_reg(10, u64::from(b'\n')).unwrap();
    let r = machine.step_quantum(64).unwrap();
    assert_eq!(r.stop_reason, StopReason::Wfi);
    assert_eq!(machine.read_reg(10).unwrap(), 0);

    // 2. strlcpy(dst, "hello", 4) -> returns 5, writes "hel\0"
    machine
        .address_space_mut()
        .load_bytes(lit_addr, &0x4000_13BCu32.to_le_bytes())
        .unwrap();
    machine.reset().unwrap();
    machine.write_reg(10, dst_addr).unwrap();
    machine.write_reg(11, src_addr).unwrap();
    machine.write_reg(12, 4).unwrap();
    let r = machine.step_quantum(256).unwrap();
    assert_eq!(r.stop_reason, StopReason::Wfi);
    assert_eq!(machine.read_reg(10).unwrap(), 5);
    let mut out = [0u8; 4];
    machine.read_mem(dst_addr, &mut out).unwrap();
    assert_eq!(&out, b"hel\0");
}
