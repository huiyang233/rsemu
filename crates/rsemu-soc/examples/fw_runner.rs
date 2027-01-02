//! Generic firmware verification runner for `rsemu-soc`.
//!
//! Loads raw `.bin` or ELF32 `.elf` firmware images via `rsemu_core::FirmwareLoader`,
//! attaches optional UART/SPI/I2C/GPIO/ADC/display board peripherals, executes on
//! `SimMachine`, and prints a structured report for automated verification.

use std::collections::VecDeque;
use std::env;
use std::path::Path;
use std::sync::{Arc, Mutex};

use rsemu_core::{
    FirmwareLoader, FrameUpdate, GpioListener, I2cSlave, PacingMode, WifiMedium, WifiRxFrame,
    ms_to_ps,
};
use rsemu_net::{PortForward, VirtualWifiMedium, WifiConfig};
use rsemu_peripherals::{LoopbackSpi, PinMapping, SharedDevice, Ssd1306I2c, St7789, VirtualUart};
use rsemu_soc::schema::parse_u64_addr;
use rsemu_soc::{BoardDevices, CpuEngine, SocArchConfig, SocBuilder, TopologyBuilder};

struct RecordingI2c<T> {
    inner: SharedDevice<T>,
    writes: Arc<Mutex<Vec<u8>>>,
}

impl<T: I2cSlave> I2cSlave for RecordingI2c<T> {
    fn address(&mut self, addr7: u8, read: bool) -> bool {
        self.inner.address(addr7, read)
    }
    fn write_byte(&mut self, data: u8) {
        if let Ok(mut w) = self.writes.lock() {
            w.push(data);
        }
        self.inner.write_byte(data);
    }
    fn read_byte(&mut self) -> u8 {
        self.inner.read_byte()
    }
    fn stop(&mut self) {
        self.inner.stop();
    }
    fn reset(&mut self) {
        self.inner.reset();
    }
    fn poll_frame(&mut self) -> Option<FrameUpdate> {
        self.inner.poll_frame()
    }
}

struct SeqI2cSlave {
    addr7: u8,
    rx_bytes: VecDeque<u8>,
    writes: Arc<Mutex<Vec<u8>>>,
}

impl I2cSlave for SeqI2cSlave {
    fn address(&mut self, addr7: u8, _read: bool) -> bool {
        addr7 == self.addr7
    }
    fn write_byte(&mut self, data: u8) {
        if let Ok(mut w) = self.writes.lock() {
            w.push(data);
        }
    }
    fn read_byte(&mut self) -> u8 {
        self.rx_bytes.pop_front().unwrap_or(0xFF)
    }
    fn stop(&mut self) {}
    fn reset(&mut self) {}
}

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

struct CaptureGpio {
    log: Arc<Mutex<Vec<String>>>,
}

impl GpioListener for CaptureGpio {
    fn pin_changed(&mut self, port: char, pin: u8, high: bool) {
        if let Ok(mut log) = self.log.lock() {
            log.push(format!("P{port}{pin}={}", if high { 1 } else { 0 }));
        }
    }
}

struct Args {
    soc: String,
    bin: String,
    backend: String,
    load_addr: Option<u64>,
    run_ms: Option<u64>,
    max_insns: u64,
    uart: Option<String>,
    uart_rx: Vec<u8>,
    spi_loopback: Option<String>,
    spi_xor: u8,
    st7789_spi: Option<String>,
    st7789_cs: String,
    st7789_dc: String,
    ssd1306_i2c: Option<String>,
    ssd1306_addr: u8,
    i2c_read_seq: Option<(String, u8, Vec<u8>)>,
    gpio_watch: Vec<String>,
    gpio_in: Vec<(String, u8, bool)>,
    gpio_pulse: Vec<(String, u8, bool)>,
    adc_in: Vec<(String, u8, u16)>,
    exti: Vec<(u8, bool)>,
    dump_mem: Vec<(u64, usize)>,
    wifi_ap: Option<String>,
    wifi_pass: Option<String>,
    wifi_gw: Option<std::net::Ipv4Addr>,
    wifi_ip: Option<std::net::Ipv4Addr>,
    wifi_join_ap: bool,
    net_fwd: Vec<PortForward>,
    wifi_pcap: Option<std::path::PathBuf>,
    realtime: bool,
    rom_path: Option<std::path::PathBuf>,
    smp_core1_entry: Option<u64>,
    init_sp: Option<u64>,
}

fn parse_args() -> Result<Args, String> {
    let mut it = env::args().skip(1);
    let mut soc = None;
    let mut bin = None;
    let mut backend = "interp".to_string();
    let mut load_addr = None;
    let mut run_ms = None;
    let mut max_insns = 500_000u64;
    let mut uart = None;
    let mut uart_rx = Vec::new();
    let mut spi_loopback = None;
    let mut spi_xor = 0u8;
    let mut st7789_spi = None;
    let mut st7789_cs = "GPIOA:4".to_string();
    let mut st7789_dc = "GPIOA:3".to_string();
    let mut ssd1306_i2c = None;
    let mut ssd1306_addr = 0x3Cu8;
    let mut i2c_read_seq = None;
    let mut gpio_watch = Vec::new();
    let mut gpio_in = Vec::new();
    let mut gpio_pulse = Vec::new();
    let mut adc_in = Vec::new();
    let mut exti = Vec::new();
    let mut dump_mem = Vec::new();
    let mut wifi_ap = None;
    let mut wifi_pass = None;
    let mut wifi_gw = None;
    let mut wifi_ip = None;
    let mut wifi_join_ap = false;
    let mut net_fwd = Vec::new();
    let mut wifi_pcap = None;
    let mut realtime = false;
    let mut rom_path = None;
    let mut smp_core1_entry = None;
    let mut init_sp = None;

    while let Some(flag) = it.next() {
        let mut next = || it.next().ok_or_else(|| format!("missing value for {flag}"));
        match flag.as_str() {
            "--soc" => soc = Some(next()?),
            "--bin" | "--fw" => bin = Some(next()?),
            "--backend" => backend = next()?,
            "--load-addr" => load_addr = Some(parse_u64_addr(&next()?)?),
            "--run-ms" => {
                run_ms = Some(next()?.parse::<u64>().map_err(|e| format!("run-ms: {e}"))?)
            }
            "--max-insns" => {
                max_insns = next()?
                    .parse::<u64>()
                    .map_err(|e| format!("max-insns: {e}"))?
            }
            "--uart" => uart = Some(next()?),
            "--uart-rx" => uart_rx.extend_from_slice(next()?.as_bytes()),
            "--uart-rx-hex" => uart_rx.extend(parse_hex_bytes(&next()?)?),
            "--spi-loopback" => spi_loopback = Some(next()?),
            "--spi-xor" => spi_xor = parse_u64_addr(&next()?)? as u8,
            "--st7789-spi" => st7789_spi = Some(next()?),
            "--st7789-cs" => st7789_cs = next()?,
            "--st7789-dc" => st7789_dc = next()?,
            "--ssd1306-i2c" => ssd1306_i2c = Some(next()?),
            "--ssd1306-addr" => ssd1306_addr = parse_u64_addr(&next()?)? as u8,
            "--i2c-read-seq" => {
                let spec = next()?;
                let parts: Vec<&str> = spec.split(':').collect();
                if parts.len() != 3 {
                    return Err(format!(
                        "invalid --i2c-read-seq '{spec}', expected PERIPH:ADDR:HEX"
                    ));
                }
                let addr = parse_u64_addr(parts[1])? as u8;
                let data = parse_hex_bytes(parts[2])?;
                i2c_read_seq = Some((parts[0].to_string(), addr, data));
            }
            "--gpio-watch" => gpio_watch.push(next()?),
            "--gpio-in" => {
                let spec = next()?;
                let parts: Vec<&str> = spec.split(':').collect();
                if parts.len() != 3 {
                    return Err(format!("invalid --gpio-in '{spec}', expected PORT:PIN:0|1"));
                }
                let pin = parts[1]
                    .parse::<u8>()
                    .map_err(|e| format!("gpio pin: {e}"))?;
                let high = parts[2] == "1";
                gpio_in.push((parts[0].to_string(), pin, high));
            }
            "--gpio-pulse" => {
                let spec = next()?;
                let parts: Vec<&str> = spec.split(':').collect();
                if parts.len() != 3 {
                    return Err(format!(
                        "invalid --gpio-pulse '{spec}', expected PORT:PIN:0|1"
                    ));
                }
                let pin = parts[1]
                    .parse::<u8>()
                    .map_err(|e| format!("gpio pin: {e}"))?;
                let high = parts[2] == "1";
                gpio_pulse.push((parts[0].to_string(), pin, high));
            }
            "--adc-in" => {
                let spec = next()?;
                let parts: Vec<&str> = spec.split(':').collect();
                if parts.len() != 3 {
                    return Err(format!("invalid --adc-in '{spec}', expected ADC:CH:VAL"));
                }
                let ch = parts[1].parse::<u8>().map_err(|e| format!("adc ch: {e}"))?;
                let val = parts[2]
                    .parse::<u16>()
                    .map_err(|e| format!("adc val: {e}"))?;
                adc_in.push((parts[0].to_string(), ch, val));
            }
            "--exti" => {
                let spec = next()?;
                let parts: Vec<&str> = spec.split(':').collect();
                if parts.len() != 2 {
                    return Err(format!(
                        "invalid --exti '{spec}', expected LINE:rising|falling"
                    ));
                }
                let line = parts[0]
                    .parse::<u8>()
                    .map_err(|e| format!("exti line: {e}"))?;
                let rising = parts[1].eq_ignore_ascii_case("rising");
                exti.push((line, rising));
            }
            "--dump-mem" => {
                let spec = next()?;
                let parts: Vec<&str> = spec.split(':').collect();
                if parts.len() != 2 {
                    return Err(format!("invalid --dump-mem '{spec}', expected ADDR:LEN"));
                }
                let addr = parse_u64_addr(parts[0])?;
                let len = parts[1]
                    .parse::<usize>()
                    .map_err(|e| format!("dump len: {e}"))?;
                dump_mem.push((addr, len));
            }
            "--wifi-ap" => wifi_ap = Some(next()?),
            "--wifi-pass" => wifi_pass = Some(next()?),
            "--wifi-gw" => {
                wifi_gw = Some(
                    next()?
                        .parse::<std::net::Ipv4Addr>()
                        .map_err(|e| format!("wifi-gw: {e}"))?,
                )
            }
            "--wifi-ip" => {
                wifi_ip = Some(
                    next()?
                        .parse::<std::net::Ipv4Addr>()
                        .map_err(|e| format!("wifi-ip: {e}"))?,
                )
            }
            "--wifi-join-ap" => wifi_join_ap = true,
            "--net-fwd" => {
                let spec = next()?;
                let parts: Vec<&str> = spec.split(':').collect();
                if parts.len() != 2 {
                    return Err(format!(
                        "invalid --net-fwd '{spec}', expected HOST_PORT:MCU_PORT"
                    ));
                }
                let host_port = parts[0]
                    .parse::<u16>()
                    .map_err(|e| format!("host port: {e}"))?;
                let mcu_port = parts[1]
                    .parse::<u16>()
                    .map_err(|e| format!("mcu port: {e}"))?;
                net_fwd.push(PortForward {
                    host_port,
                    mcu_port,
                });
            }
            "--wifi-pcap" => wifi_pcap = Some(std::path::PathBuf::from(next()?)),
            "--realtime" => realtime = true,
            "--rom" => rom_path = Some(std::path::PathBuf::from(next()?)),
            "--smp-core1-entry" => smp_core1_entry = Some(parse_u64_addr(&next()?)?),
            "--init-sp" => init_sp = Some(parse_u64_addr(&next()?)?),
            other => return Err(format!("unknown argument '{other}'")),
        }
    }

    Ok(Args {
        soc: soc.ok_or_else(|| "missing --soc".to_string())?,
        bin: bin.ok_or_else(|| "missing --bin".to_string())?,
        backend,
        load_addr,
        run_ms,
        max_insns,
        uart,
        uart_rx,
        spi_loopback,
        spi_xor,
        st7789_spi,
        st7789_cs,
        st7789_dc,
        ssd1306_i2c,
        ssd1306_addr,
        i2c_read_seq,
        gpio_watch,
        gpio_in,
        gpio_pulse,
        adc_in,
        exti,
        dump_mem,
        wifi_ap,
        wifi_pass,
        wifi_gw,
        wifi_ip,
        wifi_join_ap,
        net_fwd,
        wifi_pcap,
        realtime,
        rom_path,
        smp_core1_entry,
        init_sp,
    })
}

fn parse_hex_bytes(s: &str) -> Result<Vec<u8>, String> {
    let clean: String = s
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ':')
        .collect();
    if !clean.len().is_multiple_of(2) {
        return Err(format!("odd-length hex string '{s}'"));
    }
    let mut out = Vec::with_capacity(clean.len() / 2);
    for i in (0..clean.len()).step_by(2) {
        let byte = u8::from_str_radix(&clean[i..i + 2], 16)
            .map_err(|e| format!("invalid hex byte '{}': {e}", &clean[i..i + 2]))?;
        out.push(byte);
    }
    Ok(out)
}

fn parse_pin_spec(spec: &str) -> Result<(String, String, u8), String> {
    let parts: Vec<&str> = spec.split(':').collect();
    if parts.len() != 2 {
        return Err(format!("invalid pin spec '{spec}', expected PERIPH:PIN"));
    }
    let pin = parts[1]
        .parse::<u8>()
        .map_err(|e| format!("pin parse: {e}"))?;
    let port = if parts[0].eq_ignore_ascii_case("GPIO") {
        // ESP32-C3 has a single GPIO peripheral whose listener emits port char `'0'`.
        "0".to_string()
    } else {
        parts[0]
            .chars()
            .last()
            .map(|c| c.to_ascii_uppercase().to_string())
            .unwrap_or_else(|| "A".to_string())
    };
    Ok((parts[0].to_string(), port, pin))
}

fn to_hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join("")
}

fn resolve_soc_path(soc: &str) -> Result<std::path::PathBuf, String> {
    let direct = Path::new(soc);
    if direct.exists() {
        return Ok(direct.to_path_buf());
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configs/soc");
    let filename = format!("{soc}.json");
    for sub in ["esp32", "stm32f1", "stm32f4", "stm32g4", ""] {
        let candidate = if sub.is_empty() {
            root.join(&filename)
        } else {
            root.join(sub).join(&filename)
        };
        if candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "SoC manifest '{soc}' not found under '{}'",
        root.display()
    ))
}

fn maybe_run_topology() -> Result<Option<()>, String> {
    let raw_args: Vec<String> = env::args().skip(1).collect();
    let Some(pos) = raw_args.iter().position(|a| a == "--topology") else {
        return Ok(None);
    };
    let topo_path = raw_args
        .get(pos + 1)
        .ok_or_else(|| "missing value after --topology".to_string())?;
    let mut backend = "interp".to_string();
    let mut run_ms_override: Option<u64> = None;

    let mut idx = 0usize;
    while idx < raw_args.len() {
        match raw_args[idx].as_str() {
            "--topology" => idx += 2,
            "--backend" => {
                backend = raw_args
                    .get(idx + 1)
                    .ok_or_else(|| "missing value after --backend".to_string())?
                    .clone();
                idx += 2;
            }
            "--run-ms" => {
                let v = raw_args
                    .get(idx + 1)
                    .ok_or_else(|| "missing value after --run-ms".to_string())?;
                run_ms_override = Some(
                    v.parse::<u64>()
                        .map_err(|e| format!("invalid --run-ms '{v}': {e}"))?,
                );
                idx += 2;
            }
            other => return Err(format!("unknown --topology argument '{other}'")),
        }
    }

    let engine = match backend.as_str() {
        "interp" => CpuEngine::Interp,
        #[cfg(feature = "unicorn")]
        "unicorn" => CpuEngine::Unicorn,
        other => return Err(format!("unknown or disabled --backend '{other}'")),
    };

    let cfg = TopologyBuilder::load(Path::new(topo_path))?;
    let max_ms = run_ms_override.unwrap_or(cfg.max_sim_ms);
    let mut assembled = TopologyBuilder::build(cfg, engine)?;
    let report = assembled.multi.run_for_ps(ms_to_ps(max_ms))?;

    println!("topology={}", assembled.config.name);
    println!("global_sim_ms={:.3}", report.global_ps as f64 / 1e9);
    println!("total_insns={}", report.total_insns);
    if let Some((node_id, msg)) = &report.fault {
        println!("fault={node_id}:{msg}");
    }
    for node in assembled.multi.nodes() {
        println!("node.{}.insns={}", node.id, node.machine.total_insns());
        println!("node.{}.stop={:?}", node.id, node.last_stop);
        if let Some(console) = assembled.consoles.get(&node.id) {
            let text = console.tx_string();
            println!("node.{}.uart_tx_utf8={}", node.id, text.escape_debug());
        }
    }
    for (i, link) in assembled.uart_links.iter().enumerate() {
        let s = link.stats();
        println!(
            "uart_link.{i}=a2b:{}/{}(drop:{}) b2a:{}/{}(drop:{})",
            s.a_to_b_delivered,
            s.a_to_b_sent,
            s.a_to_b_dropped,
            s.b_to_a_delivered,
            s.b_to_a_sent,
            s.b_to_a_dropped
        );
    }
    for (i, rf) in assembled.rf_media.iter().enumerate() {
        let s = rf.stats();
        println!(
            "rf_medium.{i}=sent:{} delivered:{} dropped:{} collided:{} out_of_range:{} captured:{}",
            s.packets_sent,
            s.packets_delivered,
            s.packets_dropped,
            s.packets_collided,
            s.packets_out_of_range,
            rf.capture_records().len()
        );
    }
    for (i, lan) in assembled.wifi_lans.iter().enumerate() {
        println!(
            "wifi_lan.{i}=associated:{} leases:{} l2_fwd:{}",
            lan.associated_count(),
            lan.leased_ips().len(),
            lan.l2_forwarded_frames()
        );
    }
    for (i, air) in assembled.wifi_airs.iter().enumerate() {
        println!("wifi_air.{i}=relayed:{}", air.frames_relayed());
    }

    // Evaluate optional declarative expectations.
    let mut failures = Vec::new();
    for (node_id, exp) in &assembled.config.expect {
        let text = assembled
            .consoles
            .get(node_id)
            .map(|c| c.tx_string())
            .unwrap_or_default();
        for needle in &exp.uart_contains {
            if !text.contains(needle) {
                failures.push(format!(
                    "node '{node_id}' console missing expected substring '{needle}'"
                ));
            }
        }
    }
    if let Some((node_id, msg)) = report.fault {
        failures.push(format!("node '{node_id}' faulted: {msg}"));
    }
    if !failures.is_empty() {
        return Err(failures.join("; "));
    }
    Ok(Some(()))
}

fn main() -> Result<(), String> {
    if maybe_run_topology()?.is_some() {
        return Ok(());
    }
    let args = parse_args()?;
    let soc_path = resolve_soc_path(&args.soc)?;
    let config = SocBuilder::load_config(&soc_path)?;
    let svd_xml = config.svd_file.as_ref().and_then(|file| {
        let p = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../configs/svd")
            .join(file);
        std::fs::read_to_string(p).ok()
    });

    let mut devices = BoardDevices::default();
    let uart_dev = VirtualUart::new();
    let uart_handle = uart_dev.handle();
    if let Some(name) = &args.uart {
        devices.uarts.insert(name.clone(), Box::new(uart_dev));
    }

    let spi_dev = LoopbackSpi::new(args.spi_xor);
    let spi_handle = spi_dev.handle();
    if let Some(name) = &args.spi_loopback {
        devices.spi_slaves.insert(name.clone(), Box::new(spi_dev));
    }

    let mut st7789_ref: Option<SharedDevice<St7789>> = None;
    if let Some(name) = &args.st7789_spi {
        let (cs_periph, cs_port, cs_pin) = parse_pin_spec(&args.st7789_cs)?;
        let (dc_periph, dc_port, dc_pin) = parse_pin_spec(&args.st7789_dc)?;
        let disp = SharedDevice::new(St7789::with_pins(
            240,
            320,
            Some(PinMapping::new(cs_port, cs_pin)),
            PinMapping::new(dc_port, dc_pin),
            None,
        ));
        devices
            .spi_slaves
            .insert(name.clone(), Box::new(disp.clone()));
        devices
            .gpio_listeners
            .entry(cs_periph)
            .or_default()
            .push((Some(cs_pin), Box::new(disp.clone())));
        devices
            .gpio_listeners
            .entry(dc_periph)
            .or_default()
            .push((Some(dc_pin), Box::new(disp.clone())));
        st7789_ref = Some(disp);
    }

    let mut ssd1306_ref: Option<SharedDevice<Ssd1306I2c>> = None;
    let i2c_writes = Arc::new(Mutex::new(Vec::<u8>::new()));
    if let Some(name) = &args.ssd1306_i2c {
        let disp = SharedDevice::new(Ssd1306I2c::with_address(128, 64, args.ssd1306_addr));
        devices.i2c_slaves.insert(
            name.clone(),
            Box::new(RecordingI2c {
                inner: disp.clone(),
                writes: i2c_writes.clone(),
            }),
        );
        ssd1306_ref = Some(disp);
    }
    if let Some((name, addr, data)) = &args.i2c_read_seq {
        devices.i2c_slaves.insert(
            name.clone(),
            Box::new(SeqI2cSlave {
                addr7: *addr,
                rx_bytes: VecDeque::from(data.clone()),
                writes: i2c_writes.clone(),
            }),
        );
    }

    let gpio_log = Arc::new(Mutex::new(Vec::<String>::new()));
    for port in &args.gpio_watch {
        devices
            .gpio_listeners
            .entry(port.clone())
            .or_default()
            .push((
                None,
                Box::new(CaptureGpio {
                    log: gpio_log.clone(),
                }),
            ));
    }

    if let Some(path) = &args.rom_path {
        let bytes = std::fs::read(path)
            .map_err(|e| format!("failed to read --rom '{}': {e}", path.display()))?;
        devices.rom_image = Some(bytes);
    }

    let mut wifi_ref: Option<Arc<Mutex<VirtualWifiMedium>>> = None;
    let enable_wifi = args.wifi_ap.is_some()
        || args.wifi_pass.is_some()
        || args.wifi_gw.is_some()
        || args.wifi_ip.is_some()
        || args.wifi_join_ap
        || !args.net_fwd.is_empty()
        || args.wifi_pcap.is_some();
    if enable_wifi {
        let mut wifi_cfg = WifiConfig {
            ap_ssid: args.wifi_ap.clone(),
            ap_password: args.wifi_pass.clone(),
            softap_password: args.wifi_pass.clone(),
            join_mcu_softap: args.wifi_join_ap,
            port_forwards: args.net_fwd.clone(),
            pcap_path: args.wifi_pcap.clone(),
            ..WifiConfig::default()
        };
        if let Some(gw) = args.wifi_gw {
            wifi_cfg.gateway_ip = gw;
        }
        if let Some(ip) = args.wifi_ip {
            wifi_cfg.lease_ip = ip;
        }
        if wifi_cfg.ap_ssid.is_none() && !wifi_cfg.join_mcu_softap {
            wifi_cfg.ap_ssid = Some("rsemu-wifi".to_string());
        }
        let medium = Arc::new(Mutex::new(VirtualWifiMedium::new(wifi_cfg)?));
        wifi_ref = Some(medium.clone());
        devices
            .wifi
            .insert("WIFI_MAC".to_string(), Box::new(SharedWifi(medium)));
    }

    let engine = match args.backend.as_str() {
        "interp" => CpuEngine::Interp,
        #[cfg(feature = "unicorn")]
        "unicorn" => CpuEngine::Unicorn,
        other => return Err(format!("unknown or disabled --backend '{other}'")),
    };
    let (mut machine, handles) =
        SocBuilder::build_with_engine(&config, svd_xml.as_deref(), devices, engine)?;

    let default_load = args
        .load_addr
        .unwrap_or(parse_u64_addr(&config.entry_addr)?);
    let image = FirmwareLoader::load_file(&args.bin, default_load)?;
    for seg in image.segments() {
        machine
            .address_space_mut()
            .load_bytes(seg.load_address, &seg.bytes)?;
    }
    SocBuilder::apply_initial_words(&config, machine.address_space_mut())?;
    SocBuilder::apply_esp32_image_header(&config, &image, machine.address_space_mut())?;
    if (config.arch == SocArchConfig::Riscv32 || config.arch == SocArchConfig::Xtensa)
        && args.load_addr.is_none()
        && let Some(ep) = image.entry_point()
    {
        machine.set_entry_addr(ep);
    }

    for (port, pin, high) in &args.gpio_in {
        if let Some(h) = handles.stm32_gpio_inputs.get(port) {
            h.set_pin(*pin, *high);
        }
        if let Some(h) = handles.esp32_gpio_inputs.get(port) {
            h.set_pin(*pin, *high);
        }
    }
    for (adc, ch, val) in &args.adc_in {
        if let Some(h) = handles.stm32_adc_inputs.get(adc) {
            h.set_channel(*ch, *val);
        }
    }

    if let Some(sp) = args.init_sp {
        let sp_reg = match config.arch {
            SocArchConfig::Riscv32 => 2,
            SocArchConfig::Xtensa => 1,
            SocArchConfig::ArmM => 13,
        };
        machine.set_initial_sp(sp_reg, sp);
    }

    machine.reset()?;
    if let Some(core1_ep) = args.smp_core1_entry {
        machine.start_core(1, Some(core1_ep))?;
    }
    if args.realtime {
        machine.set_pacing_mode(PacingMode::RealTime);
    }
    if !args.uart_rx.is_empty() {
        uart_handle.push_rx(&args.uart_rx);
    }

    // Run either by virtual time or by instruction budget.
    let run_start = std::time::Instant::now();
    let stop_reason = if let Some(ms) = args.run_ms {
        machine.run_for_ps(ms_to_ps(ms))?
    } else {
        let (_insns, reason) = machine.run_insns_with_reason(args.max_insns)?;
        reason
    };
    let elapsed = run_start.elapsed();
    let elapsed_ms = elapsed.as_secs_f64() * 1000.0;
    let mips = if elapsed.as_secs_f64() > 0.0 {
        (machine.total_insns() as f64) / elapsed.as_secs_f64() / 1_000_000.0
    } else {
        0.0
    };

    for (line, rising) in &args.exti {
        for h in handles.stm32_exti.values() {
            if let Some(irq) = h.trigger_edge(*line, *rising) {
                machine.intc_mut().raise_irq(irq);
            }
        }
        let _ = machine.run_insns_with_reason(4_096)?;
    }

    for (port, pin, high) in &args.gpio_pulse {
        if let Some(h) = handles.stm32_gpio_inputs.get(port) {
            h.set_pin(*pin, *high);
        }
        if let Some(h) = handles.esp32_gpio_inputs.get(port) {
            h.set_pin(*pin, *high);
        }
        let _ = machine.run_insns_with_reason(4_096)?;
    }

    let tx_bytes = uart_handle.tx_bytes();
    let spi_bytes = spi_handle.tx_bytes();
    let i2c_bytes = i2c_writes.lock().map(|v| v.clone()).unwrap_or_default();
    let gpios = gpio_log.lock().map(|v| v.clone()).unwrap_or_default();

    println!("soc={}", config.id);
    println!("cores={}", machine.core_count());
    println!("backend={}", args.backend);
    println!("stop_reason={stop_reason:?}");
    println!("insns={}", machine.total_insns());
    println!("elapsed_ms={elapsed_ms:.3}");
    println!("mips={mips:.2}");
    println!("virtual_time_us={}", machine.now_ps() / 1_000_000);
    println!("cpu_hz={}", machine.clocks().hz(&config.cpu_clock_domain));
    println!("pc=0x{:08x}", machine.pc());
    if let Some(pc1) = machine.core_pc(1) {
        println!("core1_pc=0x{pc1:08x}");
    }
    println!("sp=0x{:08x}", machine.sp());
    for i in 0..4u32 {
        if let Ok(v) = machine.read_reg(i) {
            println!("r{i}=0x{v:08x}");
        }
    }
    if config.arch == SocArchConfig::Riscv32 {
        for i in 10..14u32 {
            if let Ok(v) = machine.read_reg(i) {
                println!("a{}=0x{v:08x}", i - 10);
            }
        }
    }
    println!("uart_tx_len={}", tx_bytes.len());
    println!(
        "uart_tx_utf8={}",
        String::from_utf8_lossy(&tx_bytes).escape_debug()
    );
    println!("uart_tx_hex={}", to_hex(&tx_bytes));
    println!("spi_tx_len={}", spi_bytes.len());
    println!("spi_tx_hex={}", to_hex(&spi_bytes));
    println!("i2c_tx_len={}", i2c_bytes.len());
    println!("i2c_tx_hex={}", to_hex(&i2c_bytes));
    println!("gpio_changes={}", gpios.join(","));

    if let Some(disp) = st7789_ref
        && let Some(mut d) = disp.lock()
    {
        let pixels_written = d.pixels_written();
        let nonzero = d.nonzero_pixels();
        let frame_ready = d.latest_frame().is_some();
        println!("st7789_pixels_written={pixels_written}");
        println!("st7789_nonzero_pixels={nonzero}");
        println!("st7789_frame_ready={frame_ready}");
    }
    if let Some(disp) = ssd1306_ref
        && let Some(mut d) = disp.lock()
    {
        let bytes_written = d.data_bytes_written();
        let nonzero = d.nonzero_bytes();
        let frame_ready = d.latest_frame().is_some();
        println!("ssd1306_bytes_written={bytes_written}");
        println!("ssd1306_nonzero_bytes={nonzero}");
        println!("ssd1306_frame_ready={frame_ready}");
    }
    if let Some(w) = wifi_ref
        && let Ok(m) = w.lock()
    {
        println!("wifi_sta_associated={}", m.sta_associated());
        println!("wifi_wpa2_auth={}", m.wpa2_authenticated());
        println!(
            "wifi_mcu_ip={}",
            m.mcu_ip().map(|ip| ip.to_string()).unwrap_or_default()
        );
        println!("wifi_softap_associated={}", m.softap_associated());
    }

    for (addr, len) in &args.dump_mem {
        let mut buf = vec![0u8; *len];
        match machine.read_mem(*addr, &mut buf) {
            Ok(()) => println!("mem_0x{addr:08x}={}", to_hex(&buf)),
            Err(e) => println!("mem_0x{addr:08x}=ERR:{e}"),
        }
    }

    Ok(())
}
