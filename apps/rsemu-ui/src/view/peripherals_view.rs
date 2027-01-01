//! `板子` (`Board`) section: `SoC + 外设` composer with declarative pin binding & conflict checks.
//! Also exports `overview_board_card` used inside Debug Tab 1 (`工程与概览`).

use std::collections::HashMap;

use rune::tok::motion;
use rune::{Color, Cursor, El, ImageFilter, ScrollSpec, col, el, row, spacer, text};

use crate::AppState;
use crate::board::{PeripheralBinding, PeripheralKind, detect_conflicts};
use crate::sim_host::{BoardPreset, OLED_HEIGHT, OLED_WIDTH};
use crate::view::theme::{UiCtx, badge, card, mono, sans, section_title, small_btn};

/// Full declarative board composer for the top-level `Board` (`板子`) section.
pub fn board_composer_view(s: &AppState, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;
    let Some(host) = &s.host else {
        return card(
            p,
            ctx.t("板级配置", "BOARD CONFIG"),
            text(ctx.t("尚未加载芯片。", "No active SoC."))
                .font(sans(12.0, 400.0))
                .color(p.text_muted),
        );
    };
    let conflicts = detect_conflicts(&host.board.peripherals);

    let mut soc_bar = row().w_full().gap(6.0).center_y().flex_wrap();
    soc_bar = soc_bar.child(
        text(ctx.t("主控芯片:", "Base SoC:"))
            .font(sans(11.5, 600.0))
            .color(p.text_muted),
    );
    for preset in BoardPreset::ALL {
        let active = host.soc_name == preset.soc_name();
        soc_bar = soc_bar.child(small_btn(
            format!("board-soc-{}", preset.soc_name()),
            preset.label(),
            active,
            false,
            p,
            move |s: &mut AppState| s.select_preset(preset),
        ));
    }

    let mut add_bar = row().w_full().gap(6.0).center_y().flex_wrap();
    add_bar = add_bar.child(
        text(ctx.t("添加外设:", "Add:"))
            .font(sans(11.5, 600.0))
            .color(p.text_muted),
    );
    for kind in PeripheralKind::ALL {
        let label = match kind {
            PeripheralKind::Ssd1306 => "+OLED",
            PeripheralKind::Led => "+LED",
            PeripheralKind::Button => "+KEY",
            PeripheralKind::AdcPot => "+ADC",
            PeripheralKind::UartConsole => "+UART",
            PeripheralKind::SpiLoopback => "+SPI",
        };
        add_bar = add_bar.child(small_btn(
            format!("add-periph-{label}"),
            label,
            false,
            false,
            p,
            move |s: &mut AppState| s.add_peripheral(kind),
        ));
    }
    add_bar = add_bar.child(spacer());
    add_bar = add_bar.child(small_btn(
        "btn-save-board",
        ctx.t("保存板子 JSON", "Save Board JSON"),
        true,
        false,
        p,
        |s: &mut AppState| s.save_board_json(),
    ));
    add_bar = add_bar.child(small_btn(
        "btn-apply-board",
        ctx.t("应用并重载", "Apply & Reload"),
        true,
        false,
        p,
        |s: &mut AppState| s.reload_with_current_board(),
    ));

    let mut list = col().w_full().gap(6.0);
    for binding in &host.board.peripherals {
        list = list.child(binding_card(binding, &host.board.probes, &conflicts, ctx));
    }

    let summary = if conflicts.is_empty() {
        badge(
            ctx.t("0 引脚冲突", "0 Pin Conflicts"),
            p.green,
            p.green_bg,
            p.green,
        )
    } else {
        badge(
            &format!("{} {}", conflicts.len(), ctx.t("处冲突", "Conflict(s)")),
            p.red,
            p.red_bg,
            p.red,
        )
    };

    col()
        .w_full()
        .h_full()
        .min_h(0.0)
        .padding(14.0)
        .radius(10.0)
        .fill(p.panel)
        .border(1.0, p.border)
        .gap(10.0)
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .child(section_title(
                    ctx.t(
                        "板子组合（SOC + 外设声明式引脚绑定）",
                        "BOARD COMPOSER (SOC + DECLARATIVE PIN BINDING)",
                    ),
                    p,
                ))
                .child(summary),
        )
        .child(soc_bar)
        .child(add_bar)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(list),
        )
}

/// Interactive board overview card shown inside Debug Tab 1 (`工程与概览`).
pub fn overview_board_card(s: &AppState, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;
    let conflicts = s
        .host
        .as_ref()
        .map(|h| detect_conflicts(&h.board.peripherals))
        .unwrap_or_default();

    let led_on = s.host.as_ref().is_some_and(|h| h.telemetry.led_on);
    let btn_held = s.host.as_ref().is_some_and(|h| h.button_pressed);
    let adc_val = s.host.as_ref().map_or(0, |h| h.adc_value);
    let is_riscv = s.host.as_ref().is_some_and(|h| h.is_riscv);
    let led_pin = find_pin(
        s,
        PeripheralKind::Led,
        if is_riscv { "GPIO8" } else { "PA1" },
    );
    let btn_pin = find_pin(
        s,
        PeripheralKind::Button,
        if is_riscv { "GPIO3" } else { "PA2" },
    );

    let led_card = col()
        .grow(1.0)
        .min_w(0.0)
        .padding(10.0)
        .radius(8.0)
        .fill(p.elevated)
        .border(
            1.0,
            if conflicts.contains_key(&led_pin) {
                p.red
            } else {
                p.border
            },
        )
        .gap(5.0)
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .child(text("LED1").font(sans(12.0, 600.0)).color(p.text))
                .child(
                    row()
                        .center_y()
                        .gap(6.0)
                        .child(
                            el().key("led-dot")
                                .size(11.0, 11.0)
                                .radius(5.5)
                                .fill(if led_on { p.green } else { p.border })
                                .motion(motion::SNAPPY),
                        )
                        .child(
                            text(if led_on { "ON" } else { "OFF" })
                                .font(mono(10.5, 600.0))
                                .color(if led_on { p.green } else { p.text_muted }),
                        ),
                ),
        )
        .child(pin_probe_row(&led_pin, s, &conflicts, p));

    let btn_card = col()
        .key("btn-user-io")
        .grow(1.0)
        .min_w(0.0)
        .padding(10.0)
        .radius(8.0)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .fill(if btn_held { p.amber_bg } else { p.elevated })
        .border(1.0, if btn_held { p.amber } else { p.border })
        .on_press(|s: &mut AppState| s.toggle_button())
        .gap(5.0)
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .child(text("KEY1").font(sans(12.0, 600.0)).color(p.text))
                .child(
                    text(if btn_held { "HELD" } else { "UP" })
                        .font(mono(10.5, 600.0))
                        .color(if btn_held { p.amber } else { p.text_muted }),
                ),
        )
        .child(pin_probe_row(&btn_pin, s, &conflicts, p));

    let adc_card = col()
        .grow(1.0)
        .min_w(0.0)
        .padding(10.0)
        .radius(8.0)
        .fill(p.elevated)
        .border(1.0, p.border)
        .gap(5.0)
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .child(text("ADC0").font(sans(12.0, 600.0)).color(p.text))
                .child(
                    text(format!("{adc_val}"))
                        .font(mono(10.5, 600.0))
                        .color(p.accent),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(4.0)
                .child(small_btn(
                    "adc-dn",
                    "−512",
                    false,
                    false,
                    p,
                    |s: &mut AppState| s.adjust_adc(-512),
                ))
                .child(small_btn(
                    "adc-up",
                    "+512",
                    false,
                    false,
                    p,
                    |s: &mut AppState| s.adjust_adc(512),
                )),
        );

    card(
        p,
        ctx.t("板载外设交互", "BOARD INTERACTION"),
        col().w_full().gap(10.0).child(oled_hero(s, ctx)).child(
            row()
                .w_full()
                .gap(8.0)
                .child(led_card)
                .child(btn_card)
                .child(adc_card),
        ),
    )
}

fn binding_card(
    b: &PeripheralBinding,
    probes: &[String],
    conflicts: &HashMap<String, Vec<String>>,
    ctx: &UiCtx<'_>,
) -> El {
    let p = ctx.p;
    let claimed = b.claimed_pins();
    let has_conflict = claimed.iter().any(|(pin, _)| conflicts.contains_key(pin));
    let id = b.id;

    let mut controls = row().w_full().gap(6.0).center_y().flex_wrap();
    if let Some(bus) = &b.bus {
        controls = controls.child(small_btn(
            format!("periph-bus-{id}"),
            &format!("{}: {bus} ▾", ctx.t("总线", "Bus")),
            true,
            false,
            p,
            move |s: &mut AppState| s.cycle_peripheral_bus(id),
        ));
    }
    if let Some(pin) = &b.pin {
        let pin_conflict = conflicts.contains_key(pin);
        let probed = probes.iter().any(|x| x == pin);
        let pin_owned = pin.clone();
        controls = controls.child(small_btn(
            format!("periph-pin-{id}"),
            &format!("{}: {pin} ▾", ctx.t("引脚", "Pin")),
            !pin_conflict,
            pin_conflict,
            p,
            move |s: &mut AppState| s.cycle_peripheral_pin(id),
        ));
        controls = controls.child(small_btn(
            format!("periph-probe-{id}"),
            if probed {
                ctx.t("◎ 已采波形", "◎ Probed")
            } else {
                ctx.t("○ 挂探头", "○ Probe")
            },
            probed,
            false,
            p,
            move |s: &mut AppState| s.toggle_probe(&pin_owned),
        ));
    }
    if let Some(pin2) = &b.secondary_pin {
        let pin2_conflict = conflicts.contains_key(pin2);
        let probed = probes.iter().any(|x| x == pin2);
        let pin2_owned = pin2.clone();
        controls = controls.child(small_btn(
            format!("periph-pin2-probe-{id}"),
            &format!("{pin2} {}", if probed { "◎" } else { "○" }),
            probed && !pin2_conflict,
            pin2_conflict,
            p,
            move |s: &mut AppState| s.toggle_probe(&pin2_owned),
        ));
    }
    if let Some(addr) = b.address {
        controls = controls.child(badge(
            &format!("0x{addr:02X}"),
            p.text_dim,
            p.elevated,
            p.border,
        ));
    }

    let mut card_col = col()
        .key(format!("periph-card-{id}"))
        .w_full()
        .padding(9.0)
        .radius(8.0)
        .fill(p.elevated)
        .border(1.0, if has_conflict { p.red } else { p.border })
        .gap(6.0)
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .child(
                    row()
                        .center_y()
                        .gap(8.0)
                        .child(text(&b.name).font(mono(11.5, 700.0)).color(p.text))
                        .child(
                            text(b.kind.title())
                                .font(sans(11.0, 400.0))
                                .color(p.text_muted),
                        ),
                )
                .child(small_btn(
                    format!("periph-rm-{id}"),
                    ctx.t("移除", "Remove"),
                    false,
                    true,
                    p,
                    move |s: &mut AppState| s.remove_peripheral(id),
                )),
        )
        .child(controls);

    if has_conflict {
        let msg = claimed
            .iter()
            .filter_map(|(pin, _)| {
                conflicts
                    .get(pin)
                    .map(|list| format!("{pin}: {}", list.join(" vs ")))
            })
            .collect::<Vec<_>>()
            .join(" | ");
        card_col = card_col.child(text(msg).font(mono(10.0, 600.0)).color(p.red));
    }
    card_col
}

fn oled_hero(s: &AppState, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;
    let has_oled = s.host.as_ref().is_some_and(|h| {
        h.board
            .peripherals
            .iter()
            .any(|x| x.kind == PeripheralKind::Ssd1306)
    });
    let scale = 2.4_f32;
    let disp_w = OLED_WIDTH as f32 * scale;
    let disp_h = OLED_HEIGHT as f32 * scale;

    let screen = if has_oled {
        el().key("oled-screen")
            .size(disp_w, disp_h)
            .radius(4.0)
            .pixels(&s.oled_pixels)
            .image_filter(ImageFilter::Nearest)
    } else {
        col()
            .size(disp_w, disp_h)
            .center()
            .radius(4.0)
            .fill(p.bezel)
            .child(
                text(ctx.t("未挂载 SSD1306", "No SSD1306 bound"))
                    .font(sans(12.0, 600.0))
                    .color(Color::srgb(0x94A3B8)),
            )
    };

    let sub = match &s.host {
        Some(h) if has_oled => {
            let bus = h
                .board
                .peripherals
                .iter()
                .find(|x| x.kind == PeripheralKind::Ssd1306)
                .and_then(|x| x.bus.as_deref())
                .unwrap_or("I2C");
            format!(
                "{bus} · 0x3C · 128×64 · {} {}",
                h.telemetry.oled_nonzero_bytes,
                ctx.t("字节非零", "non-zero B")
            )
        }
        _ => ctx
            .t("可在“板子”栏目添加 SSD1306", "Add SSD1306 in Board section")
            .to_string(),
    };

    row()
        .w_full()
        .gap(12.0)
        .center_y()
        .child(
            col()
                .padding(7.0)
                .radius(8.0)
                .fill(p.bezel)
                .border(1.0, p.border)
                .child(screen),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(6.0)
                .child(text("SSD1306 OLED").font(sans(13.0, 600.0)).color(p.text))
                .child(text(sub).font(mono(10.5, 400.0)).color(p.text_muted).wrap())
                .child(
                    row()
                        .gap(6.0)
                        .child(small_btn(
                            "btn-run-pass",
                            ctx.t("跑至 PASS", "Run to PASS"),
                            true,
                            false,
                            p,
                            |s: &mut AppState| s.run_demo(),
                        ))
                        .child(small_btn(
                            "btn-uart-ok",
                            ctx.t("发送 \"OK\"", "Send \"OK\""),
                            false,
                            false,
                            p,
                            |s: &mut AppState| {
                                if let Some(h) = &mut s.host {
                                    h.send_uart_rx(b"OK");
                                }
                            },
                        )),
                ),
        )
}

fn pin_probe_row(
    pin: &str,
    s: &AppState,
    conflicts: &HashMap<String, Vec<String>>,
    p: &crate::view::theme::Palette,
) -> El {
    let probed = s
        .host
        .as_ref()
        .is_some_and(|h| h.board.probes.iter().any(|x| x == pin));
    let conflict = conflicts.contains_key(pin);
    let pin_owned = pin.to_string();
    row()
        .w_full()
        .center_y()
        .justify_between()
        .child(
            text(pin)
                .font(mono(10.0, 600.0))
                .color(if conflict { p.red } else { p.text_muted }),
        )
        .child(small_btn(
            format!("wb-probe-{pin}"),
            if probed { "◎" } else { "○" },
            probed,
            conflict,
            p,
            move |s: &mut AppState| s.toggle_probe(&pin_owned),
        ))
}

fn find_pin(s: &AppState, kind: PeripheralKind, fallback: &str) -> String {
    s.host
        .as_ref()
        .and_then(|h| {
            h.board
                .peripherals
                .iter()
                .find(|p| p.kind == kind)
                .and_then(|p| p.pin.clone())
        })
        .unwrap_or_else(|| fallback.to_string())
}
