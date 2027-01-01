//! Global `环境` (`Environment`) section:
//! 1. Virtual Wi-Fi AP list & Add AP form (`Open` / `WPA2-PSK`).
//! 2. Virtual network IP/subnet/DHCP lease, NAT toggle, and MCU SoftAP client toggle.
//! 3. Port-forwarding rules and custom static DNS A-record overrides.

use rune::{El, ScrollSpec, col, row, spacer, text, text_input};

use crate::AppState;
use crate::settings::WifiSecuritySetting;
use crate::view::theme::{
    Palette, UiCtx, badge, card, danger_btn, mono, primary_btn, sans, secondary_btn, section_title,
    small_btn,
};

pub fn env_view(s: &AppState, ctx: &UiCtx<'_>) -> El {
    let body = col()
        .w_full()
        .gap(10.0)
        .child(aps_card(s, ctx))
        .child(network_card(s, ctx))
        .child(forwards_dns_card(s, ctx));

    col()
        .key("env-section-root")
        .w_full()
        .h_full()
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(body)
}

fn aps_card(s: &AppState, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;
    let mut rows = col().w_full().gap(6.0);

    if s.settings.env.aps.is_empty() {
        rows = rows.child(
            text(ctx.t(
                "(暂无虚拟热点，请在下方添加)",
                "(no virtual APs configured — add one below)",
            ))
            .key("env-ap-empty")
            .font(sans(11.0, 400.0))
            .color(p.text_muted),
        );
    }

    for (idx, ap) in s.settings.env.aps.iter().enumerate() {
        let sec_label = ap.security.label();
        let (sec_fg, sec_bg) = match ap.security {
            WifiSecuritySetting::Open => (p.text_dim, p.control),
            WifiSecuritySetting::Wpa2Psk => (p.amber, p.amber_bg),
        };
        let status_label = if ap.enabled {
            ctx.t("启用", "ON")
        } else {
            ctx.t("停用", "OFF")
        };
        let meta = format!("CH {}  {} dBm", ap.channel, ap.rssi);

        rows = rows.child(
            row()
                .key(format!("env-ap-row-{idx}"))
                .w_full()
                .min_h(34.0)
                .px(10.0)
                .py(5.0)
                .radius(7.0)
                .fill(p.elevated)
                .border(1.0, p.border)
                .center_y()
                .gap(8.0)
                .child(small_btn(
                    format!("env-ap-toggle-{idx}"),
                    status_label,
                    ap.enabled,
                    false,
                    p,
                    move |s: &mut AppState| s.env_toggle_ap(idx),
                ))
                .child(
                    text(&ap.ssid)
                        .font(mono(11.5, 700.0))
                        .color(if ap.enabled { p.text } else { p.text_muted })
                        .single_line(),
                )
                .child(small_btn(
                    format!("env-ap-sec-{idx}"),
                    sec_label,
                    ap.security == WifiSecuritySetting::Wpa2Psk,
                    false,
                    p,
                    move |s: &mut AppState| s.env_toggle_ap_security(idx),
                ))
                .child(badge(&meta, sec_fg, sec_bg))
                .child(spacer())
                .child(danger_btn(
                    format!("env-ap-del-{idx}"),
                    ctx.t("删除", "Delete"),
                    false,
                    p,
                    move |s: &mut AppState| s.env_delete_ap(idx),
                )),
        );
    }

    let add_form = row()
        .w_full()
        .pt(6.0)
        .gap(6.0)
        .center_y()
        .flex_wrap()
        .child(input_box(
            p,
            150.0,
            text_input(&s.env_ap_ssid, mono(11.0, 400.0).lh(18.0))
                .key("env-ap-ssid-input")
                .label("AP SSID")
                .single_line()
                .grow(1.0)
                .color(p.text)
                .placeholder(ctx.t("热点 SSID", "AP SSID"), p.text_muted)
                .on_edit(|s: &mut AppState| &mut s.env_ap_ssid),
        ))
        .child(secondary_btn(
            "env-ap-sec-toggle",
            if s.env_ap_wpa2 { "WPA2-PSK" } else { "Open" },
            s.env_ap_wpa2,
            p,
            |s: &mut AppState| s.env_ap_wpa2 = !s.env_ap_wpa2,
        ))
        .child(input_box(
            p,
            135.0,
            text_input(&s.env_ap_password, mono(11.0, 400.0).lh(18.0))
                .key("env-ap-pwd-input")
                .label("AP Password")
                .single_line()
                .grow(1.0)
                .color(p.text)
                .placeholder(ctx.t("密码 (≥8 位)", "Password (≥8)"), p.text_muted)
                .on_edit(|s: &mut AppState| &mut s.env_ap_password),
        ))
        .child(input_box(
            p,
            56.0,
            text_input(&s.env_ap_channel, mono(11.0, 400.0).lh(18.0))
                .key("env-ap-ch-input")
                .label("Channel")
                .single_line()
                .grow(1.0)
                .color(p.text)
                .placeholder("CH", p.text_muted)
                .on_edit(|s: &mut AppState| &mut s.env_ap_channel),
        ))
        .child(input_box(
            p,
            64.0,
            text_input(&s.env_ap_rssi, mono(11.0, 400.0).lh(18.0))
                .key("env-ap-rssi-input")
                .label("RSSI")
                .single_line()
                .grow(1.0)
                .color(p.text)
                .placeholder("RSSI", p.text_muted)
                .on_edit(|s: &mut AppState| &mut s.env_ap_rssi),
        ))
        .child(primary_btn(
            "env-ap-add",
            ctx.t("+ 添加热点", "+ Add AP"),
            p,
            |s: &mut AppState| s.env_add_ap(),
        ));

    card(
        p,
        ctx.t("虚拟 Wi-Fi 热点列表", "VIRTUAL WI-FI APS"),
        col().w_full().gap(8.0).child(rows).child(add_form),
    )
}

fn network_card(s: &AppState, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;
    let env = &s.settings.env;

    let ip_row = row()
        .w_full()
        .gap(10.0)
        .center_y()
        .flex_wrap()
        .child(labeled_input(
            p,
            ctx.t("网关 IP", "Gateway IP"),
            135.0,
            text_input(&s.env_gw_ip, mono(11.0, 400.0).lh(18.0))
                .key("env-gw-ip-input")
                .label("Gateway IP")
                .single_line()
                .grow(1.0)
                .color(p.text)
                .on_edit(|s: &mut AppState| &mut s.env_gw_ip),
        ))
        .child(labeled_input(
            p,
            ctx.t("子网掩码前缀", "Subnet Prefix"),
            86.0,
            text_input(&s.env_subnet_prefix, mono(11.0, 400.0).lh(18.0))
                .key("env-subnet-input")
                .label("Subnet Prefix")
                .single_line()
                .grow(1.0)
                .color(p.text)
                .on_edit(|s: &mut AppState| &mut s.env_subnet_prefix),
        ))
        .child(labeled_input(
            p,
            ctx.t("MCU 租约 IP", "MCU Lease IP"),
            135.0,
            text_input(&s.env_lease_ip, mono(11.0, 400.0).lh(18.0))
                .key("env-lease-ip-input")
                .label("MCU Lease IP")
                .single_line()
                .grow(1.0)
                .color(p.text)
                .on_edit(|s: &mut AppState| &mut s.env_lease_ip),
        ))
        .child(labeled_input(
            p,
            ctx.t("SoftAP 密码", "SoftAP Password"),
            145.0,
            text_input(&s.env_softap_password, mono(11.0, 400.0).lh(18.0))
                .key("env-softap-pwd-input")
                .label("SoftAP Password")
                .single_line()
                .grow(1.0)
                .color(p.text)
                .placeholder(ctx.t("可选", "optional"), p.text_muted)
                .on_edit(|s: &mut AppState| &mut s.env_softap_password),
        ));

    let toggle_row = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .flex_wrap()
        .child(secondary_btn(
            "env-toggle-nat",
            if env.enable_internet_nat {
                ctx.t("允许外网 (NAT): 开", "Internet NAT: ON")
            } else {
                ctx.t("允许外网 (NAT): 关", "Internet NAT: OFF")
            },
            env.enable_internet_nat,
            p,
            |s: &mut AppState| s.env_toggle_nat(),
        ))
        .child(secondary_btn(
            "env-toggle-softap",
            if env.join_mcu_softap {
                ctx.t("自动接入单片机 SoftAP: 开", "Join MCU SoftAP: ON")
            } else {
                ctx.t("自动接入单片机 SoftAP: 关", "Join MCU SoftAP: OFF")
            },
            env.join_mcu_softap,
            p,
            |s: &mut AppState| s.env_toggle_softap(),
        ))
        .child(spacer())
        .child(primary_btn(
            "env-apply-save",
            ctx.t("保存并应用", "Save & Apply"),
            p,
            |s: &mut AppState| s.env_apply_and_save(),
        ));

    card(
        p,
        ctx.t("虚拟网络与 IP 分配", "VIRTUAL NETWORK & IP ASSIGNMENT"),
        col().w_full().gap(10.0).child(ip_row).child(toggle_row),
    )
}

fn forwards_dns_card(s: &AppState, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;

    // Port forwards column
    let mut fwd_list = col().w_full().gap(5.0);
    for (idx, pf) in s.settings.env.port_forwards.iter().enumerate() {
        fwd_list = fwd_list.child(
            row()
                .key(format!("env-fwd-row-{idx}"))
                .w_full()
                .h(28.0)
                .px(8.0)
                .radius(6.0)
                .fill(p.elevated)
                .center_y()
                .justify_between()
                .child(
                    text(format!("127.0.0.1:{} → MCU:{}", pf.host_port, pf.mcu_port))
                        .font(mono(10.5, 600.0))
                        .color(p.text),
                )
                .child(small_btn(
                    format!("env-fwd-del-{idx}"),
                    "×",
                    false,
                    true,
                    p,
                    move |s: &mut AppState| s.env_remove_port_forward(idx),
                )),
        );
    }

    let fwd_col = col()
        .grow(1.0)
        .min_w(240.0)
        .gap(6.0)
        .child(section_title(ctx.t("端口转发", "PORT FORWARDS"), p))
        .child(fwd_list)
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(input_box(
                    p,
                    76.0,
                    text_input(&s.env_fwd_host, mono(10.5, 400.0).lh(16.0))
                        .key("env-fwd-host-input")
                        .label("Host port")
                        .single_line()
                        .grow(1.0)
                        .color(p.text)
                        .placeholder("host", p.text_muted)
                        .on_edit(|s: &mut AppState| &mut s.env_fwd_host),
                ))
                .child(text("→").font(mono(11.0, 600.0)).color(p.text_muted))
                .child(input_box(
                    p,
                    66.0,
                    text_input(&s.env_fwd_mcu, mono(10.5, 400.0).lh(16.0))
                        .key("env-fwd-mcu-input")
                        .label("MCU port")
                        .single_line()
                        .grow(1.0)
                        .color(p.text)
                        .placeholder("mcu", p.text_muted)
                        .on_edit(|s: &mut AppState| &mut s.env_fwd_mcu),
                ))
                .child(secondary_btn(
                    "env-fwd-add",
                    ctx.t("+ 添加", "+ Add"),
                    false,
                    p,
                    |s: &mut AppState| s.env_add_port_forward(),
                )),
        );

    // DNS overrides column
    let mut dns_list = col().w_full().gap(5.0);
    if s.settings.env.dns_entries.is_empty() {
        dns_list = dns_list.child(
            text(ctx.t("(暂无自定义 DNS)", "(no custom DNS records)"))
                .key("env-dns-empty")
                .font(sans(10.5, 400.0))
                .color(p.text_muted),
        );
    }
    for (idx, d) in s.settings.env.dns_entries.iter().enumerate() {
        dns_list = dns_list.child(
            row()
                .key(format!("env-dns-row-{idx}"))
                .w_full()
                .h(28.0)
                .px(8.0)
                .radius(6.0)
                .fill(p.elevated)
                .center_y()
                .justify_between()
                .child(
                    text(format!("{} → {}", d.hostname, d.ip))
                        .font(mono(10.5, 600.0))
                        .color(p.text),
                )
                .child(small_btn(
                    format!("env-dns-del-{idx}"),
                    "×",
                    false,
                    true,
                    p,
                    move |s: &mut AppState| s.env_remove_dns_entry(idx),
                )),
        );
    }

    let dns_col = col()
        .grow(1.0)
        .min_w(260.0)
        .gap(6.0)
        .child(section_title(ctx.t("自定义 DNS", "CUSTOM DNS"), p))
        .child(dns_list)
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(input_box(
                    p,
                    126.0,
                    text_input(&s.env_dns_host, mono(10.5, 400.0).lh(16.0))
                        .key("env-dns-host-input")
                        .label("Hostname")
                        .single_line()
                        .grow(1.0)
                        .color(p.text)
                        .placeholder("api.local", p.text_muted)
                        .on_edit(|s: &mut AppState| &mut s.env_dns_host),
                ))
                .child(text("→").font(mono(11.0, 600.0)).color(p.text_muted))
                .child(input_box(
                    p,
                    108.0,
                    text_input(&s.env_dns_ip, mono(10.5, 400.0).lh(16.0))
                        .key("env-dns-ip-input")
                        .label("IPv4")
                        .single_line()
                        .grow(1.0)
                        .color(p.text)
                        .placeholder("10.10.0.10", p.text_muted)
                        .on_edit(|s: &mut AppState| &mut s.env_dns_ip),
                ))
                .child(secondary_btn(
                    "env-dns-add",
                    ctx.t("+ 添加", "+ Add"),
                    false,
                    p,
                    |s: &mut AppState| s.env_add_dns_entry(),
                )),
        );

    card(
        p,
        ctx.t("端口转发与自定义 DNS", "PORT FORWARDS & CUSTOM DNS"),
        row()
            .w_full()
            .gap(16.0)
            .items_start()
            .child(fwd_col)
            .child(dns_col),
    )
}

fn input_box(p: &Palette, width: f32, input: El) -> El {
    row()
        .w(width)
        .h(28.0)
        .px(8.0)
        .radius(6.0)
        .fill(p.elevated)
        .border(1.0, p.border)
        .center_y()
        .child(input)
}

fn labeled_input(p: &Palette, label: &str, width: f32, input: El) -> El {
    col()
        .gap(4.0)
        .child(text(label).font(sans(10.5, 600.0)).color(p.text_muted))
        .child(input_box(p, width, input))
}
