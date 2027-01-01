//! Lightweight non-blocking GDB Remote Serial Protocol (RSP) listener and interactive console
//! logger for `rsemu-ui`.
//!
//! Binds `127.0.0.1:3333` when enabled, streams RSP packet traces and target lifecycle events into
//! a bounded log buffer shown in the `GDB 日志` console tab, and executes interactive commands
//! typed inside the UI (`help`, `info reg`, `info break`, `b`, `d`, `c`, `si`, `pause`, `reset`,
//! `x`).

use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};

use crate::elf_info::{find_symbol_addr, resolve_symbol};
use crate::sim_host::SimHost;

const DEFAULT_GDB_PORT: u16 = 3333;
const MAX_GDB_LOGS: usize = 400;

/// Action returned to `AppState` after polling the TCP GDB client or running a console command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GdbPollAction {
    None,
    StartMachine,
    PauseMachine,
    ResetMachine,
    Changed,
}

/// Non-blocking GDB RSP server state plus structured debugger console log.
pub struct GdbServer {
    port: u16,
    listener: Option<TcpListener>,
    client: Option<TcpStream>,
    peer_addr: Option<String>,
    rx_buf: Vec<u8>,
    waiting_stop_reply: bool,
    logs: VecDeque<String>,
}

impl GdbServer {
    /// Creates a new GDB server, optionally binding `127.0.0.1:3333` in non-blocking mode.
    pub fn new(bind_tcp: bool) -> Self {
        let mut srv = Self {
            port: DEFAULT_GDB_PORT,
            listener: None,
            client: None,
            peer_addr: None,
            rx_buf: Vec::new(),
            waiting_stop_reply: false,
            logs: VecDeque::with_capacity(MAX_GDB_LOGS),
        };
        if bind_tcp {
            let addr = format!("127.0.0.1:{DEFAULT_GDB_PORT}");
            match TcpListener::bind(&addr) {
                Ok(listener) => {
                    let _ = listener.set_nonblocking(true);
                    srv.listener = Some(listener);
                    srv.log(format!("[GDB] Listening on {addr} (RSP ready)"));
                }
                Err(err) => {
                    srv.log(format!(
                        "[GDB] TCP {addr} unavailable ({err}); log-only mode"
                    ));
                }
            }
        } else {
            srv.log("[GDB] Console logger ready (TCP listener disabled)");
        }
        srv
    }

    pub fn log(&mut self, msg: impl Into<String>) {
        let line = msg.into();
        if self.logs.len() >= MAX_GDB_LOGS {
            self.logs.pop_front();
        }
        self.logs.push_back(line);
    }

    pub fn clear_logs(&mut self) {
        self.logs.clear();
    }

    pub fn logs_text(&self) -> String {
        if self.logs.is_empty() {
            return String::new();
        }
        self.logs.iter().cloned().collect::<Vec<_>>().join("\n")
    }

    pub fn is_listening(&self) -> bool {
        self.listener.is_some()
    }

    pub fn is_connected(&self) -> bool {
        self.client.is_some()
    }

    pub fn badge_text(&self) -> String {
        if let Some(peer) = &self.peer_addr {
            format!("GDB :{0} ● {peer}", self.port)
        } else if self.is_listening() {
            format!("GDB :{}", self.port)
        } else {
            "GDB LOG".to_string()
        }
    }

    /// Notifies the log (and connected GDB client if waiting on `continue`) that execution stopped.
    pub fn notify_stopped(
        &mut self,
        stop_label: &str,
        pc: u32,
        symbol: Option<&str>,
        fault_msg: Option<&str>,
    ) {
        let sym_suffix = symbol.map(|s| format!(" <{s}>")).unwrap_or_default();
        if let Some(err) = fault_msg {
            self.log(format!(
                "[GDB] Program received signal SIGSEGV ({stop_label}) at 0x{pc:08X}{sym_suffix}: {err}"
            ));
        } else {
            self.log(format!(
                "[GDB] Target halted ({stop_label}) at 0x{pc:08X}{sym_suffix}"
            ));
        }
        if self.waiting_stop_reply {
            self.waiting_stop_reply = false;
            let reply = if stop_label.contains("FAULT") || stop_label.contains("ERR") {
                "S0b"
            } else {
                "S05"
            };
            self.send_packet(reply);
        }
    }

    /// Polls the non-blocking TCP listener and client stream for incoming RSP commands.
    pub fn poll_remote(&mut self, host: &mut SimHost, running: &mut bool) -> GdbPollAction {
        let mut action = GdbPollAction::None;

        // Accept a new remote client if none is currently attached.
        if self.client.is_none()
            && let Some(listener) = self.listener.as_ref()
        {
            match listener.accept() {
                Ok((stream, peer)) => {
                    let _ = stream.set_nonblocking(true);
                    let peer_str = peer.to_string();
                    self.client = Some(stream);
                    self.peer_addr = Some(peer_str.clone());
                    self.rx_buf.clear();
                    self.waiting_stop_reply = false;
                    self.log(format!("[GDB] Remote client connected: {peer_str}"));
                    action = GdbPollAction::Changed;
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) => {
                    self.log(format!("[GDB] Accept error: {e}"));
                    action = GdbPollAction::Changed;
                }
            }
        }

        // Read pending bytes from connected client.
        let mut disconnected = false;
        let mut chunk = [0u8; 512];
        if let Some(stream) = self.client.as_mut() {
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) => {
                        disconnected = true;
                        break;
                    }
                    Ok(n) => self.rx_buf.extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(e) => {
                        self.log(format!("[GDB] Read error: {e}"));
                        disconnected = true;
                        break;
                    }
                }
            }
        }

        if disconnected {
            self.disconnect_client("Remote client disconnected");
            return GdbPollAction::Changed;
        }

        // Process all complete RSP packets (and Ctrl-C interrupt byte).
        while let Some(evt) = self.next_rsp_event() {
            match evt {
                RspEvent::Interrupt => {
                    self.log("[GDB] <- <Ctrl-C> (interrupt)");
                    self.waiting_stop_reply = false;
                    if *running {
                        action = GdbPollAction::PauseMachine;
                    }
                    self.send_packet("S02");
                }
                RspEvent::Packet(payload) => {
                    let act = self.handle_rsp_packet(&payload, host, running);
                    if act != GdbPollAction::None {
                        action = act;
                    }
                }
            }
        }

        action
    }

    /// Executes an interactive GDB command typed in the UI console tab.
    pub fn exec_console_cmd(
        &mut self,
        raw: &str,
        host: &mut SimHost,
        running: &mut bool,
    ) -> GdbPollAction {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return GdbPollAction::None;
        }
        self.log(format!("(gdb) {trimmed}"));
        let mut parts = trimmed.split_whitespace();
        let cmd = parts.next().unwrap_or("");
        let arg1 = parts.next();
        let arg2 = parts.next();

        match cmd {
            "help" | "h" => {
                self.log(
                    "Commands: help | info reg | info break | b <0xADDR|sym> | d <idx|0xADDR>",
                );
                self.log(
                    "          c | continue | si [N] | pause | halt | reset | x <0xADDR> [LEN]",
                );
                GdbPollAction::Changed
            }
            "info" | "i" => match arg1.unwrap_or("") {
                "reg" | "regs" | "r" => {
                    let mut line = String::new();
                    for (idx, reg) in host.telemetry.core_regs.iter().enumerate() {
                        if idx > 0 && idx % 4 == 0 {
                            self.log(line.clone());
                            line.clear();
                        }
                        if !line.is_empty() {
                            line.push_str("  ");
                        }
                        line.push_str(&format!("{:<4}=0x{:08X}", reg.name, reg.value));
                    }
                    if !line.is_empty() {
                        self.log(line);
                    }
                    GdbPollAction::Changed
                }
                "break" | "breakpoints" | "b" => {
                    if host.breakpoints.is_empty() {
                        self.log("No breakpoints.");
                    } else {
                        for (i, bp) in host.breakpoints.iter().enumerate() {
                            let label = bp.label.as_deref().unwrap_or("");
                            self.log(format!(
                                "#{}: 0x{:08X} ({}) {label}",
                                i + 1,
                                bp.addr,
                                if bp.enabled { "enabled" } else { "disabled" }
                            ));
                        }
                    }
                    GdbPollAction::Changed
                }
                _ => {
                    self.log("Usage: info reg | info break");
                    GdbPollAction::Changed
                }
            },
            "b" | "break" => {
                let Some(target) = arg1 else {
                    self.log("Usage: b <0xADDR|symbol>");
                    return GdbPollAction::Changed;
                };
                if let Some(addr) = parse_addr_or_symbol(target, host) {
                    let sym = resolve_symbol(&host.symbols, addr);
                    let added = host.add_breakpoint(addr, sym.clone());
                    let note = if added {
                        "Breakpoint set"
                    } else {
                        "Breakpoint already exists"
                    };
                    self.log(format!(
                        "[GDB] {note} @ 0x{:08X}{}",
                        addr & !1,
                        sym.map(|s| format!(" <{s}>")).unwrap_or_default()
                    ));
                } else {
                    self.log(format!("Unknown address or symbol: '{target}'"));
                }
                GdbPollAction::Changed
            }
            "d" | "delete" => {
                let Some(target) = arg1 else {
                    self.log("Usage: d <index|0xADDR>");
                    return GdbPollAction::Changed;
                };
                if let Some(addr) = parse_hex_u32(target) {
                    let ok = host.remove_breakpoint(addr);
                    self.log(if ok {
                        format!("[GDB] Breakpoint cleared @ 0x{:08X}", addr & !1)
                    } else {
                        format!("No breakpoint at 0x{:08X}", addr & !1)
                    });
                } else if let Ok(idx) = target.parse::<usize>()
                    && idx >= 1
                    && idx <= host.breakpoints.len()
                {
                    let addr = host.breakpoints[idx - 1].addr;
                    host.remove_breakpoint(addr);
                    self.log(format!("[GDB] Breakpoint #{idx} cleared @ 0x{addr:08X}"));
                } else {
                    self.log(format!("Invalid breakpoint selector: '{target}'"));
                }
                GdbPollAction::Changed
            }
            "c" | "continue" => GdbPollAction::StartMachine,
            "si" | "stepi" => {
                let count = arg1.and_then(|s| s.parse::<u64>().ok()).unwrap_or(1).max(1);
                if *running {
                    *running = false;
                    host.stop_async();
                }
                let _ = host.step_batch(count);
                let sym = host
                    .telemetry
                    .active_symbol
                    .as_deref()
                    .map(|s| format!(" <{s}>"))
                    .unwrap_or_default();
                self.log(format!(
                    "[GDB] stepi {count} -> PC=0x{:08X}{sym} ({})",
                    host.telemetry.pc, host.telemetry.stop_label
                ));
                GdbPollAction::Changed
            }
            "pause" | "halt" => GdbPollAction::PauseMachine,
            "reset" => GdbPollAction::ResetMachine,
            "x" => {
                let Some(addr_str) = arg1 else {
                    self.log("Usage: x <0xADDR> [LEN]");
                    return GdbPollAction::Changed;
                };
                let Some(addr) = parse_addr_or_symbol(addr_str, host) else {
                    self.log(format!("Invalid address: '{addr_str}'"));
                    return GdbPollAction::Changed;
                };
                let len = arg2
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(64)
                    .clamp(16, 256);
                if *running {
                    self.log("Target is running; pause first to inspect memory.");
                } else {
                    let dump = host.read_hexdump(addr, len);
                    for line in dump.lines() {
                        self.log(line.to_string());
                    }
                }
                GdbPollAction::Changed
            }
            _ => {
                self.log(format!(
                    "Unknown command '{cmd}'. Type 'help' for available commands."
                ));
                GdbPollAction::Changed
            }
        }
    }

    fn handle_rsp_packet(
        &mut self,
        payload: &str,
        host: &mut SimHost,
        running: &mut bool,
    ) -> GdbPollAction {
        let preview = if payload.len() > 64 {
            format!("{}...", &payload[..64])
        } else {
            payload.to_string()
        };
        self.log(format!("[GDB] <- ${preview}"));

        if payload == "?" {
            self.send_packet("S05");
            return GdbPollAction::Changed;
        }
        if payload.starts_with("qSupported") {
            self.send_packet("PacketSize=4000;swbreak+;hwbreak+");
            return GdbPollAction::Changed;
        }
        if payload == "qAttached" {
            self.send_packet("1");
            return GdbPollAction::Changed;
        }
        if payload == "qC" {
            self.send_packet("QC1");
            return GdbPollAction::Changed;
        }
        if payload.starts_with("Hg") || payload.starts_with("Hc") {
            self.send_packet("OK");
            return GdbPollAction::Changed;
        }
        if payload == "g" {
            let mut hex = String::with_capacity(host.telemetry.core_regs.len() * 8);
            for reg in &host.telemetry.core_regs {
                for b in reg.value.to_le_bytes() {
                    hex.push_str(&format!("{b:02x}"));
                }
            }
            self.send_packet(&hex);
            return GdbPollAction::Changed;
        }
        if let Some(rest) = payload.strip_prefix('p') {
            if let Ok(idx) = usize::from_str_radix(rest, 16)
                && let Some(reg) = host.telemetry.core_regs.get(idx)
            {
                let hex: String = reg
                    .value
                    .to_le_bytes()
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect();
                self.send_packet(&hex);
            } else {
                self.send_packet("00000000");
            }
            return GdbPollAction::Changed;
        }
        if let Some(rest) = payload.strip_prefix('m') {
            if let Some((a, l)) = rest.split_once(',')
                && let (Ok(addr), Ok(len)) =
                    (u32::from_str_radix(a, 16), usize::from_str_radix(l, 16))
                && let Some(bytes) = host.read_mem_bytes(addr, len)
            {
                let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
                self.send_packet(&hex);
            } else {
                self.send_packet("E01");
            }
            return GdbPollAction::Changed;
        }
        if let Some(rest) = payload
            .strip_prefix("Z0,")
            .or_else(|| payload.strip_prefix("Z1,"))
        {
            if let Some(addr_str) = rest.split(',').next()
                && let Ok(addr) = u32::from_str_radix(addr_str, 16)
            {
                let sym = resolve_symbol(&host.symbols, addr);
                host.add_breakpoint(addr, sym);
                self.log(format!("[GDB] Breakpoint set @ 0x{:08X}", addr & !1));
                self.send_packet("OK");
            } else {
                self.send_packet("E01");
            }
            return GdbPollAction::Changed;
        }
        if let Some(rest) = payload
            .strip_prefix("z0,")
            .or_else(|| payload.strip_prefix("z1,"))
        {
            if let Some(addr_str) = rest.split(',').next()
                && let Ok(addr) = u32::from_str_radix(addr_str, 16)
            {
                host.remove_breakpoint(addr);
                self.log(format!("[GDB] Breakpoint cleared @ 0x{:08X}", addr & !1));
                self.send_packet("OK");
            } else {
                self.send_packet("E01");
            }
            return GdbPollAction::Changed;
        }
        if payload == "s" {
            if *running {
                *running = false;
                host.stop_async();
            }
            let _ = host.step_batch(1);
            self.log(format!("[GDB] stepi -> PC=0x{:08X}", host.telemetry.pc));
            self.send_packet("S05");
            return GdbPollAction::Changed;
        }
        if payload == "c" {
            self.waiting_stop_reply = true;
            self.log("[GDB] continue");
            return GdbPollAction::StartMachine;
        }
        if payload == "D" || payload == "k" {
            self.send_packet("OK");
            self.disconnect_client("Client detached");
            return GdbPollAction::Changed;
        }

        self.send_packet("");
        GdbPollAction::Changed
    }

    fn next_rsp_event(&mut self) -> Option<RspEvent> {
        loop {
            let first = *self.rx_buf.first()?;
            match first {
                b'+' | b'-' => {
                    self.rx_buf.remove(0);
                }
                0x03 => {
                    self.rx_buf.remove(0);
                    return Some(RspEvent::Interrupt);
                }
                b'$' => {
                    let hash_pos = self.rx_buf.iter().position(|&b| b == b'#')?;
                    if self.rx_buf.len() < hash_pos + 3 {
                        return None;
                    }
                    let payload = String::from_utf8_lossy(&self.rx_buf[1..hash_pos]).into_owned();
                    self.rx_buf.drain(..hash_pos + 3);
                    self.write_raw(b"+");
                    return Some(RspEvent::Packet(payload));
                }
                _ => {
                    self.rx_buf.remove(0);
                }
            }
        }
    }

    fn send_packet(&mut self, payload: &str) {
        let checksum = payload.bytes().fold(0u8, u8::wrapping_add);
        let framed = format!("${payload}#{checksum:02x}");
        let preview = if payload.len() > 64 {
            format!("{}...", &payload[..64])
        } else {
            payload.to_string()
        };
        if self.client.is_some() {
            self.write_raw(framed.as_bytes());
            self.log(format!("[GDB] -> ${preview}"));
        }
    }

    fn write_raw(&mut self, bytes: &[u8]) {
        if let Some(stream) = self.client.as_mut()
            && let Err(e) = stream.write_all(bytes)
            && e.kind() != ErrorKind::WouldBlock
        {
            self.disconnect_client("Write failed; client dropped");
        }
    }

    fn disconnect_client(&mut self, reason: &str) {
        self.client = None;
        self.peer_addr = None;
        self.rx_buf.clear();
        self.waiting_stop_reply = false;
        self.log(format!("[GDB] {reason}"));
    }
}

enum RspEvent {
    Interrupt,
    Packet(String),
}

fn parse_hex_u32(s: &str) -> Option<u32> {
    let cleaned = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))?;
    u32::from_str_radix(cleaned, 16).ok()
}

fn parse_addr_or_symbol(s: &str, host: &SimHost) -> Option<u32> {
    if let Some(addr) = parse_hex_u32(s) {
        return Some(addr);
    }
    if let Ok(addr) = u32::from_str_radix(s, 16)
        && s.chars().all(|c| c.is_ascii_hexdigit())
    {
        return Some(addr);
    }
    find_symbol_addr(&host.symbols, s)
}
