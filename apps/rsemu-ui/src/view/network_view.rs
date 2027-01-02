//! `DebugTab::Network` (`网络` / `Network`) panel:
//! 1. Live Wi-Fi status bar with Deauth / Simulate Offline / Export PCAP / Clear buttons.
//! 2. Real-time packet monitor with protocol filters and clickable Hex + ASCII dump.
//! 3. Active TCP sessions, bound port forwards (inline add/remove), and virtual APs panel.
//! 4. Non-blocking HTTP GET probe bar backed by `Arc<Mutex<HttpProbeState>>`.

use rsemu_net::{NetPacketRecord, NetProto, WifiSecurity, WifiTelemetrySnapshot};
use rune::{Cursor, El, ScrollSpec, Tx, col, row, spacer, text, text_input};

use crate::view::theme::{
    Palette, UiCtx, badge, mono, primary_btn, sans, secondary_btn, section_title, small_btn,
};
use crate::{AppState, NetProtoFilter};

pub fn network_view(s: &AppState, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;
    let snap = s
        .host
        .as_ref()
        .and_then(|h| h.wifi_medium.as_ref())
        .and_then(|m| m.lock().ok())
        .map(|w| w.telemetry_snapshot());

    let Some(snap) = snap else {
        return col()
            .w_full()
            .grow(1.0)
            .padding(16.0)
            .radius(10.0)
            .fill(p.panel)
            .border(1.0, p.border)
            .child(
                text(ctx.t(
                    "当前目标未启用虚拟 Wi-Fi 接口",
                    "No virtual Wi-Fi interface attached to active target",
                ))
                .font(sans(12.0, 500.0))
                .color(p.text_muted),
            );
    };

    col()
        .key("net-section-root")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(8.0)
        .child(status_bar(&snap, ctx))
        .child(packet_monitor(s, &snap, ctx))
        .child(bottom_panels(s, &snap, ctx))
        .child(http_probe_bar(s, &snap, ctx))
}

fn status_bar(snap: &WifiTelemetrySnapshot, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;
    let mode_color = match snap.mode.as_str() {
        "AP" => (p.green, p.green_bg),
        "SoftAP" => (p.accent, p.accent_bg),
        _ => (p.text_muted, p.control),
    };
    let ssid = snap.connected_ssid.as_deref().unwrap_or("-");
    let sec_label = match (snap.security, snap.wpa2_authenticated) {
        (WifiSecurity::Open, _) => "Open",
        (WifiSecurity::Wpa2Psk, true) => "WPA2-PSK (AUTH)",
        (WifiSecurity::Wpa2Psk, false) => "WPA2-PSK",
    };
    let (mac, mcu_ip) = (
        snap.mcu_mac
            .map(|m| {
                format!(
                    "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                    m[0], m[1], m[2], m[3], m[4], m[5]
                )
            })
            .unwrap_or_else(|| "-".into()),
        snap.mcu_ip
            .map(|ip| ip.to_string())
            .unwrap_or_else(|| "-".into()),
    );

    let metrics = row()
        .w_full()
        .gap(12.0)
        .center_y()
        .flex_wrap()
        .child(badge(&snap.mode, mode_color.0, mode_color.1))
        .child(kv("SSID", ssid, p))
        .child(kv(ctx.t("安全", "SEC"), sec_label, p))
        .child(kv("CH", &snap.channel.to_string(), p))
        .child(kv("MAC", &mac, p))
        .child(kv("MCU IP", &mcu_ip, p))
        .child(kv(
            "GW",
            &format!("{}/{}", snap.gateway_ip, snap.subnet_prefix),
            p,
        ))
        .child(kv(
            "TX/RX",
            &format!(
                "{}f ({}B) / {}f ({}B)",
                snap.tx_frames, snap.tx_bytes, snap.rx_frames, snap.rx_bytes
            ),
            p,
        ));

    let offline_label = if snap.offline_simulated {
        ctx.t("恢复网络", "Restore Link")
    } else {
        ctx.t("模拟断网", "Sim Offline")
    };
    let capture_label = if snap.capturing {
        ctx.t("⏸ 暂停录制", "⏸ Pause Capture")
    } else {
        ctx.t("● 开始录制", "● Start Capture")
    };
    let capture_badge = if snap.capturing {
        badge(ctx.t("● 录制中", "● REC"), p.red, p.red_bg)
    } else {
        badge(ctx.t("⏸ 已暂停", "⏸ PAUSED"), p.amber, p.amber_bg)
    };
    let export_label = format!(
        "{} ({})",
        ctx.t("导出 PCAP", "Export PCAP"),
        snap.packets.len()
    );

    let actions = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .flex_wrap()
        .child(capture_badge)
        .child(secondary_btn(
            "net-btn-capture",
            capture_label,
            snap.capturing,
            p,
            |s: &mut AppState| s.net_toggle_capture(),
        ))
        .child(secondary_btn(
            "net-btn-pcap",
            &export_label,
            false,
            p,
            |s: &mut AppState| s.net_export_pcap(),
        ))
        .child(secondary_btn(
            "net-btn-deauth",
            ctx.t("断开重连 (Deauth)", "Deauth"),
            false,
            p,
            |s: &mut AppState| s.net_force_deauth(),
        ))
        .child(secondary_btn(
            "net-btn-offline",
            offline_label,
            snap.offline_simulated,
            p,
            |s: &mut AppState| s.net_toggle_offline(),
        ))
        .child(spacer())
        .child(small_btn(
            "net-btn-clear",
            ctx.t("清空日志", "Clear"),
            false,
            true,
            p,
            |s: &mut AppState| s.net_clear_packets(),
        ));

    panel_box(p, 10.0, 8.0).child(metrics).child(actions)
}

fn packet_monitor(s: &AppState, snap: &WifiTelemetrySnapshot, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;

    let mut pills = row().w_full().gap(4.0).center_y().flex_wrap();
    for flt in NetProtoFilter::ALL {
        pills = pills.child(small_btn(
            flt.key(),
            flt.label(ctx.lang),
            s.net_proto_filter == flt,
            false,
            p,
            move |s: &mut AppState| s.net_proto_filter = flt,
        ));
    }

    let filtered: Vec<&NetPacketRecord> = snap
        .packets
        .iter()
        .rev()
        .filter(|r| s.net_proto_filter.matches(r.proto))
        .collect();

    let selected = s
        .net_selected_seq
        .and_then(|seq| snap.packets.iter().find(|r| r.seq == seq))
        .or_else(|| filtered.first().copied());

    let mut list = col().w_full().gap(2.0);
    if filtered.is_empty() {
        list = list.child(
            text(ctx.t("(暂无匹配的数据包)", "(no matching packets yet)"))
                .key("net-pkt-empty")
                .font(mono(10.0, 400.0))
                .color(p.text_muted),
        );
    }

    for rec in filtered.iter().take(120) {
        let seq = rec.seq;
        let is_sel = selected.is_some_and(|sel| sel.seq == seq);
        let dir = if rec.tx { "TX" } else { "RX" };
        let dir_color = if rec.tx { p.amber } else { p.green };
        let (proto_txt, proto_color) = proto_style(rec.proto, p);
        let route = if rec.src.is_empty() && rec.dst.is_empty() {
            "-".to_string()
        } else {
            format!("{} → {}", rec.src, rec.dst)
        };

        list = list.child(
            row()
                .key(format!("net-pkt-{seq}"))
                .w_full()
                .min_h(21.0)
                .px(6.0)
                .gap(8.0)
                .radius(4.0)
                .center_y()
                .cursor(Cursor::Pointer)
                .fill(if is_sel { p.accent_bg } else { p.elevated })
                .hover_fill(if is_sel { p.accent_bg } else { p.hover })
                .on_press(move |s: &mut AppState| s.net_selected_seq = Some(seq))
                .child(
                    text(format!("{:>6}µs", rec.time_us))
                        .font(mono(9.5, 400.0))
                        .color(p.text_muted),
                )
                .child(text(dir).font(mono(9.5, 700.0)).color(dir_color))
                .child(text(proto_txt).font(mono(9.5, 700.0)).color(proto_color))
                .child(
                    text(route)
                        .font(mono(9.5, 400.0))
                        .color(p.text_dim)
                        .single_line(),
                )
                .child(
                    text(&rec.summary)
                        .font(mono(9.5, 500.0))
                        .color(p.text)
                        .single_line(),
                )
                .child(spacer()),
        );
    }

    let dump_text = selected
        .map(|r| format_hex_ascii(&r.raw))
        .unwrap_or_else(|| {
            ctx.t(
                "(选择一行查看 Hex + ASCII)",
                "(select a packet for Hex + ASCII)",
            )
            .into()
        });

    panel_box(p, 10.0, 6.0)
        .grow(1.1)
        .min_h(160.0)
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .child(section_title(
                    ctx.t("实时数据包监视器", "PACKET MONITOR"),
                    p,
                ))
                .child(
                    text(format!("{} pkts", filtered.len()))
                        .font(mono(9.5, 500.0))
                        .color(p.text_muted),
                ),
        )
        .child(pills)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(76.0)
                .scroll(ScrollSpec::default())
                .child(list),
        )
        .child(
            col()
                .w_full()
                .h(86.0)
                .padding(7.0)
                .radius(6.0)
                .fill(p.terminal)
                .scroll(ScrollSpec::default())
                .child(
                    text(dump_text)
                        .font(mono(9.0, 400.0))
                        .color(p.terminal_text),
                ),
        )
}

fn active_sessions_col(snap: &WifiTelemetrySnapshot, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;
    let mut sess_col = col().w_full().gap(3.0);
    if snap.active_sessions.is_empty() {
        return sess_col.child(
            text(ctx.t("(暂无活跃连接)", "(no active sessions)"))
                .key("net-sess-empty")
                .font(mono(9.5, 400.0))
                .color(p.text_muted),
        );
    }
    for sess in &snap.active_sessions {
        let stats = format!("{} ↑{}B ↓{}B", sess.state, sess.tx_bytes, sess.rx_bytes);
        sess_col = sess_col.child(mini_row(
            format!("net-sess-{}", sess.id),
            &format!("{} ↔ {}", sess.local, sess.remote),
            text(stats).font(mono(9.0, 500.0)).color(p.accent),
            p,
        ));
    }
    sess_col
}

fn port_forwards_col(s: &AppState, snap: &WifiTelemetrySnapshot, p: &Palette) -> El {
    let mut fwd_col = col().w_full().gap(3.0);
    for &(hp, mp) in &snap.port_forwards {
        let del = small_btn(
            format!("net-fwd-del-{hp}"),
            "×",
            false,
            true,
            p,
            move |s: &mut AppState| s.net_remove_port_forward(hp),
        );
        fwd_col = fwd_col.child(mini_row(
            format!("net-fwd-{hp}-{mp}"),
            &format!("127.0.0.1:{hp} → :{mp}"),
            del,
            p,
        ));
    }
    let add_row = row()
        .w_full()
        .gap(4.0)
        .center_y()
        .child(mini_input(
            p,
            62.0,
            text_input(&s.net_fwd_host_input, mono(9.5, 400.0).lh(14.0))
                .key("net-fwd-host-input")
                .label("Host port")
                .single_line()
                .grow(1.0)
                .color(p.text)
                .on_edit(|s: &mut AppState| &mut s.net_fwd_host_input),
        ))
        .child(text(":").font(mono(10.0, 600.0)).color(p.text_muted))
        .child(mini_input(
            p,
            48.0,
            text_input(&s.net_fwd_mcu_input, mono(9.5, 400.0).lh(14.0))
                .key("net-fwd-mcu-input")
                .label("MCU port")
                .single_line()
                .grow(1.0)
                .color(p.text)
                .on_edit(|s: &mut AppState| &mut s.net_fwd_mcu_input),
        ))
        .child(small_btn(
            "net-fwd-add",
            "+",
            true,
            false,
            p,
            |s: &mut AppState| s.net_add_port_forward(),
        ));
    col().w_full().gap(4.0).child(fwd_col).child(add_row)
}

fn active_aps_col(snap: &WifiTelemetrySnapshot, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;
    let mut ap_col = col().w_full().gap(3.0);
    if snap.active_aps.is_empty() {
        return ap_col.child(
            text(ctx.t("(SoftAP 模式)", "(SoftAP mode)"))
                .key("net-ap-empty")
                .font(mono(9.5, 400.0))
                .color(p.text_muted),
        );
    }
    for (idx, ap) in snap.active_aps.iter().enumerate() {
        let sec = if matches!(ap.security, WifiSecurity::Wpa2Psk) {
            "WPA2"
        } else {
            "Open"
        };
        let meta = format!("{sec} ch{} {}dBm", ap.channel, ap.rssi);
        ap_col = ap_col.child(mini_row(
            format!("net-ap-{idx}"),
            &ap.ssid,
            text(meta).font(mono(9.0, 400.0)).color(p.text_dim),
            p,
        ));
    }
    ap_col
}

fn bottom_panels(s: &AppState, snap: &WifiTelemetrySnapshot, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;
    row()
        .w_full()
        .gap(8.0)
        .child(mini_card(
            p,
            ctx.t("活跃连接", "ACTIVE TCP"),
            active_sessions_col(snap, ctx),
        ))
        .child(mini_card(
            p,
            ctx.t("端口转发", "PORT FORWARDS"),
            port_forwards_col(s, snap, p),
        ))
        .child(mini_card(
            p,
            ctx.t("虚拟热点", "VIRTUAL APS"),
            active_aps_col(snap, ctx),
        ))
}

fn mini_row(key: String, label: &str, trailing: El, p: &Palette) -> El {
    row()
        .key(key)
        .w_full()
        .px(6.0)
        .h(22.0)
        .radius(4.0)
        .fill(p.elevated)
        .center_y()
        .justify_between()
        .child(
            text(label)
                .font(mono(9.5, 600.0))
                .color(p.text)
                .single_line(),
        )
        .child(trailing)
}

fn http_probe_bar(s: &AppState, snap: &WifiTelemetrySnapshot, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;
    let port = snap.port_forwards.first().map(|(h, _)| *h).unwrap_or(18080);
    let probe = s.http_probe.lock().map(|st| st.clone()).unwrap_or_default();

    let bar = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(badge(&format!("127.0.0.1:{port}"), p.accent, p.accent_bg))
        .child(
            row()
                .grow(1.0)
                .min_w(120.0)
                .h(26.0)
                .px(8.0)
                .radius(6.0)
                .fill(p.elevated)
                .border(1.0, p.border)
                .center_y()
                .child(
                    text_input(&s.net_probe_path_input, mono(10.5, 400.0).lh(16.0))
                        .key("net-probe-path")
                        .label("HTTP probe path")
                        .single_line()
                        .grow(1.0)
                        .color(p.text)
                        .placeholder("/", p.text_muted)
                        .on_edit(|s: &mut AppState| &mut s.net_probe_path_input)
                        .on_submit(|s: &mut AppState, tx: &mut Tx| s.net_send_http_probe(tx)),
                ),
        )
        .child(primary_btn(
            "net-probe-send",
            if probe.loading {
                ctx.t("请求中...", "Loading...")
            } else {
                ctx.t("发送 GET", "Send GET")
            },
            p,
            |s: &mut AppState, tx: &mut Tx| s.net_send_http_probe(tx),
        ));

    let mut card_col = panel_box(p, 10.0, 6.0)
        .child(section_title(ctx.t("HTTP GET 探测", "HTTP GET PROBE"), p))
        .child(bar);

    if !probe.status.is_empty() || !probe.body.is_empty() {
        let status_color = if probe.status.starts_with("ERR") {
            p.red
        } else if probe.loading {
            p.amber
        } else {
            p.green
        };
        card_col = card_col.child(
            text(&probe.status)
                .font(mono(10.0, 700.0))
                .color(status_color),
        );
        if !probe.body.is_empty() {
            card_col = card_col.child(
                col()
                    .w_full()
                    .max_h(80.0)
                    .padding(6.0)
                    .radius(6.0)
                    .fill(p.terminal)
                    .scroll(ScrollSpec::default())
                    .child(
                        text(&probe.body)
                            .font(mono(9.5, 400.0))
                            .color(p.terminal_text),
                    ),
            );
        }
    }
    card_col
}

fn panel_box(p: &Palette, pad: f32, gap: f32) -> El {
    col()
        .w_full()
        .padding(pad)
        .radius(10.0)
        .fill(p.panel)
        .border(1.0, p.border)
        .gap(gap)
}

fn mini_card(p: &Palette, title: &str, body: El) -> El {
    panel_box(p, 8.0, 5.0)
        .grow(1.0)
        .min_w(0.0)
        .child(section_title(title, p))
        .child(body)
}

fn mini_input(p: &Palette, width: f32, input: El) -> El {
    row()
        .w(width)
        .h(22.0)
        .px(5.0)
        .radius(4.0)
        .fill(p.elevated)
        .border(1.0, p.border)
        .center_y()
        .child(input)
}

fn kv(k: &str, v: &str, p: &Palette) -> El {
    row()
        .gap(4.0)
        .center_y()
        .child(text(k).font(mono(9.5, 600.0)).color(p.text_muted))
        .child(text(v).font(mono(10.0, 700.0)).color(p.text).single_line())
}

fn proto_style(proto: NetProto, p: &Palette) -> (&'static str, rune::Color) {
    match proto {
        NetProto::Mgmt80211 => ("802.11", p.purple),
        NetProto::Eapol => ("EAPOL", p.amber),
        NetProto::Arp => ("ARP", p.text_dim),
        NetProto::Dhcp => ("DHCP", p.accent),
        NetProto::Dns => ("DNS", p.accent),
        NetProto::Tcp => ("TCP", p.green),
        NetProto::Udp => ("UDP", p.green),
        NetProto::Icmp => ("ICMP", p.amber),
        NetProto::Other => ("RAW", p.text_muted),
    }
}

fn format_hex_ascii(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return "(empty)".to_string();
    }
    bytes
        .chunks(16)
        .enumerate()
        .map(|(i, chunk)| {
            let hex = chunk
                .iter()
                .map(|b| format!("{b:02X}"))
                .collect::<Vec<_>>()
                .join(" ");
            let ascii: String = chunk
                .iter()
                .map(|&b| {
                    if (0x20..=0x7E).contains(&b) {
                        b as char
                    } else {
                        '.'
                    }
                })
                .collect();
            format!("{:04X}: {hex:<47}  |{ascii}|", i * 16)
        })
        .collect::<Vec<_>>()
        .join("\n")
}
