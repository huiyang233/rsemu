//! Per-peripheral UI component registry (`apps/rsemu-ui/src/components/`).
//!
//! Each peripheral lives in its own file with a distinct visual card style (reused in both
//! Board Editor and Debug Overview) and a dedicated property inspector with real dropdowns.

pub mod button;
pub mod i2c_eeprom;
pub mod led;
pub mod nrf24l01;
pub mod potentiometer;
pub mod rotary_encoder;
pub mod spi_flash;
pub mod spi_loopback;
pub mod ssd1306;
pub mod st7789;
pub mod sx1262;
pub mod sx1280;
pub mod tmp102;
pub mod transparent_radio;
pub mod uart;

use std::collections::HashMap;

use rune::{Cursor, El, col, row, spacer, text};

use crate::AppState;
use crate::board::{
    BoardConfig, PeripheralBinding, PeripheralKind, bus_options, detect_conflicts, gpio_options,
};
use crate::view::theme::{UiCtx, badge, danger_btn, dropdown_select, mono, sans, small_btn};

/// Renders the visual board canvas showing every component on `board` in its own style.
/// When `editable` is true (Board Editor), clicking selects the component for inspection;
/// when false (Debug Overview), components are directly interactive.
pub fn render_board_canvas(
    board: &BoardConfig,
    s: &AppState,
    ctx: &UiCtx<'_>,
    editable: bool,
) -> El {
    let p = ctx.p;
    let conflicts = detect_conflicts(&board.peripherals);
    if board.peripherals.is_empty() {
        return col()
            .w_full()
            .h(180.0)
            .center()
            .radius(8.0)
            .fill(p.elevated)
            .child(
                text(ctx.t(
                    "从左侧外设库点击添加元器件",
                    "Click peripherals on the left to add them",
                ))
                .font(sans(12.0, 400.0))
                .color(p.text_muted),
            );
    }

    let mut grid = row().w_full().gap(10.0).flex_wrap().items_start();
    for b in &board.peripherals {
        let selected = editable && s.selected_component_id == Some(b.id);
        let has_conflict = b
            .claimed_pins()
            .iter()
            .any(|(pin, _)| conflicts.contains_key(pin));
        let card_el = match b.kind {
            PeripheralKind::Ssd1306 => {
                ssd1306::render_card(b, s, ctx, selected, !editable, has_conflict)
            }
            PeripheralKind::St7789 => {
                st7789::render_card(b, s, ctx, selected, !editable, has_conflict)
            }
            PeripheralKind::Led => led::render_card(b, s, ctx, selected, !editable, has_conflict),
            PeripheralKind::Button => {
                button::render_card(b, s, ctx, selected, !editable, has_conflict)
            }
            PeripheralKind::RotaryEncoder => {
                rotary_encoder::render_card(b, s, ctx, selected, !editable, has_conflict)
            }
            PeripheralKind::AdcPot => {
                potentiometer::render_card(b, s, ctx, selected, !editable, has_conflict)
            }
            PeripheralKind::UartConsole => {
                uart::render_card(b, s, ctx, selected, !editable, has_conflict)
            }
            PeripheralKind::SpiFlash => {
                spi_flash::render_card(b, s, ctx, selected, !editable, has_conflict)
            }
            PeripheralKind::SpiLoopback => {
                spi_loopback::render_card(b, s, ctx, selected, !editable, has_conflict)
            }
            PeripheralKind::Tmp102 => {
                tmp102::render_card(b, s, ctx, selected, !editable, has_conflict)
            }
            PeripheralKind::I2cEeprom => {
                i2c_eeprom::render_card(b, s, ctx, selected, !editable, has_conflict)
            }
            PeripheralKind::Nrf24l01 => {
                nrf24l01::render_card(b, s, ctx, selected, !editable, has_conflict)
            }
            PeripheralKind::Sx1262 => {
                sx1262::render_card(b, s, ctx, selected, !editable, has_conflict)
            }
            PeripheralKind::Sx1280 => {
                sx1280::render_card(b, s, ctx, selected, !editable, has_conflict)
            }
            PeripheralKind::TransparentRadio => {
                transparent_radio::render_card(b, s, ctx, selected, !editable, has_conflict)
            }
        };
        grid = grid.child(card_el);
    }
    grid
}

/// Renders the right-side property inspector for the currently selected component in Board Editor.
pub fn render_selected_properties(
    board: &BoardConfig,
    is_riscv: bool,
    s: &AppState,
    ctx: &UiCtx<'_>,
) -> El {
    let p = ctx.p;
    let Some(sel_id) = s.selected_component_id else {
        return col().w_full().grow(1.0).center().child(
            text(ctx.t(
                "点击画布中的元器件进行配置",
                "Select a component on the board",
            ))
            .font(sans(11.5, 400.0))
            .color(p.text_muted),
        );
    };
    let Some(b) = board.peripherals.iter().find(|x| x.id == sel_id) else {
        return col();
    };
    let conflicts = detect_conflicts(&board.peripherals);

    let specific = match b.kind {
        PeripheralKind::Ssd1306 => ssd1306::render_props(b, s, ctx, is_riscv, &conflicts),
        PeripheralKind::St7789 => st7789::render_props(b, s, ctx, is_riscv, &conflicts),
        PeripheralKind::Led => led::render_props(b, s, ctx, is_riscv, &conflicts),
        PeripheralKind::Button => button::render_props(b, s, ctx, is_riscv, &conflicts),
        PeripheralKind::RotaryEncoder => {
            rotary_encoder::render_props(b, s, ctx, is_riscv, &conflicts)
        }
        PeripheralKind::AdcPot => potentiometer::render_props(b, s, ctx, is_riscv, &conflicts),
        PeripheralKind::UartConsole => uart::render_props(b, s, ctx, is_riscv, &conflicts),
        PeripheralKind::SpiFlash => spi_flash::render_props(b, s, ctx, is_riscv, &conflicts),
        PeripheralKind::SpiLoopback => spi_loopback::render_props(b, s, ctx, is_riscv, &conflicts),
        PeripheralKind::Tmp102 => tmp102::render_props(b, s, ctx, is_riscv, &conflicts),
        PeripheralKind::I2cEeprom => i2c_eeprom::render_props(b, s, ctx, is_riscv, &conflicts),
        PeripheralKind::Nrf24l01 => nrf24l01::render_props(b, s, ctx, is_riscv, &conflicts),
        PeripheralKind::Sx1262 => sx1262::render_props(b, s, ctx, is_riscv, &conflicts),
        PeripheralKind::Sx1280 => sx1280::render_props(b, s, ctx, is_riscv, &conflicts),
        PeripheralKind::TransparentRadio => {
            transparent_radio::render_props(b, s, ctx, is_riscv, &conflicts)
        }
    };

    let id = b.id;
    let mut probe_row = row().w_full().gap(5.0).flex_wrap().center_y();
    for pin in [b.pin.as_deref(), b.secondary_pin.as_deref()]
        .into_iter()
        .flatten()
    {
        if pin.is_empty() {
            continue;
        }
        let probed = board.probes.iter().any(|x| x == pin);
        let pin_owned = pin.to_string();
        probe_row = probe_row.child(small_btn(
            format!("prop-probe-{id}-{pin}"),
            &format!("{pin} {}", if probed { "◎" } else { "○" }),
            probed,
            false,
            p,
            move |s: &mut AppState| s.toggle_editor_probe(&pin_owned),
        ));
    }

    col()
        .w_full()
        .gap(10.0)
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .child(
                    col()
                        .gap(2.0)
                        .child(text(&b.name).font(mono(12.5, 700.0)).color(p.text))
                        .child(
                            text(ctx.t(b.kind.title_zh(), b.kind.title_en()))
                                .font(sans(10.5, 400.0))
                                .color(p.text_muted),
                        ),
                )
                .child(
                    row()
                        .gap(4.0)
                        .child(small_btn(
                            "prop-mv-up",
                            "↑",
                            false,
                            false,
                            p,
                            move |s: &mut AppState| {
                                s.move_editor_peripheral(id, -1);
                            },
                        ))
                        .child(small_btn(
                            "prop-mv-dn",
                            "↓",
                            false,
                            false,
                            p,
                            move |s: &mut AppState| {
                                s.move_editor_peripheral(id, 1);
                            },
                        )),
                ),
        )
        .child(specific)
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text(ctx.t("波形探头", "Logic Probes"))
                        .font(sans(10.5, 600.0))
                        .color(p.text_muted),
                )
                .child(probe_row),
        )
        .child(
            row()
                .w_full()
                .pt(6.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], p.border)
                .child(spacer())
                .child(danger_btn(
                    format!("prop-rm-{id}"),
                    ctx.t("移除元器件", "Remove"),
                    false,
                    p,
                    move |s: &mut AppState| s.remove_editor_peripheral(id),
                )),
        )
}

/// Shared card container wrapper applying selection ring, conflict border, and click-to-select.
pub(crate) fn component_frame(
    id: u32,
    width: f32,
    selected: bool,
    has_conflict: bool,
    editable: bool,
    ctx: &UiCtx<'_>,
    inner: El,
) -> El {
    let p = ctx.p;
    let border_c = if has_conflict {
        p.red
    } else if selected {
        p.border_active
    } else {
        p.border
    };
    let mut box_el = col()
        .key(format!("comp-card-{id}"))
        .w(width)
        .padding(10.0)
        .radius(9.0)
        .fill(if selected { p.accent_bg } else { p.elevated })
        .border(if selected || has_conflict { 1.5 } else { 1.0 }, border_c)
        .gap(6.0)
        .child(inner);
    if editable {
        box_el = box_el
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut AppState| s.select_editor_component(id));
    }
    box_el
}

/// Builds a real GPIO pin dropdown with live conflict labels.
#[allow(clippy::too_many_arguments)]
pub(crate) fn pin_dropdown(
    field_key: &str,
    label: &str,
    b: &PeripheralBinding,
    current: &str,
    is_secondary: bool,
    is_riscv: bool,
    s: &AppState,
    ctx: &UiCtx<'_>,
    conflicts: &HashMap<String, Vec<String>>,
) -> El {
    let opts: Vec<(String, Option<String>)> = gpio_options(is_riscv)
        .iter()
        .map(|&pin| {
            let warn = conflicts
                .get(pin)
                .map(|_| ctx.t("冲突", "Conflict").to_string());
            (pin.to_string(), warn)
        })
        .collect();
    let id = b.id;
    let dd_key = format!("{field_key}-{id}");
    let is_open = s.open_dropdown.as_deref() == Some(dd_key.as_str());
    dropdown_select(
        &dd_key,
        label,
        current,
        &opts,
        is_open,
        ctx.p,
        move |s, val| {
            s.set_editor_pin(id, is_secondary, val);
        },
    )
}

/// Builds a real GPIO pin dropdown for a peripheral's tertiary pin (`RST` / `SW`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn tertiary_pin_dropdown(
    field_key: &str,
    label: &str,
    b: &PeripheralBinding,
    current: &str,
    is_riscv: bool,
    s: &AppState,
    ctx: &UiCtx<'_>,
    conflicts: &HashMap<String, Vec<String>>,
) -> El {
    let opts: Vec<(String, Option<String>)> = gpio_options(is_riscv)
        .iter()
        .map(|&pin| {
            let warn = conflicts
                .get(pin)
                .map(|_| ctx.t("冲突", "Conflict").to_string());
            (pin.to_string(), warn)
        })
        .collect();
    let id = b.id;
    let dd_key = format!("{field_key}-{id}");
    let is_open = s.open_dropdown.as_deref() == Some(dd_key.as_str());
    dropdown_select(
        &dd_key,
        label,
        current,
        &opts,
        is_open,
        ctx.p,
        move |s, val| {
            s.set_editor_tertiary_pin(id, val);
        },
    )
}

/// Builds a real Bus dropdown (updates bus + default AF pin pair together).
pub(crate) fn bus_dropdown(
    b: &PeripheralBinding,
    label: &str,
    is_riscv: bool,
    s: &AppState,
    ctx: &UiCtx<'_>,
) -> El {
    let raw_opts = bus_options(b.kind, is_riscv);
    let opts: Vec<(String, Option<String>)> = raw_opts
        .iter()
        .map(|(bus, p1, p2)| {
            let label = if p2.is_empty() {
                format!("{bus} ({p1})")
            } else {
                format!("{bus} ({p1}/{p2})")
            };
            (label, None)
        })
        .collect();
    let current = match (
        b.bus.as_deref(),
        b.pin.as_deref(),
        b.secondary_pin.as_deref(),
    ) {
        (Some(bus), Some(p1), Some(p2)) if !p2.is_empty() => format!("{bus} ({p1}/{p2})"),
        (Some(bus), Some(p1), _) => format!("{bus} ({p1})"),
        (Some(bus), _, _) => bus.to_string(),
        _ => "-".to_string(),
    };
    let id = b.id;
    let kind = b.kind;
    let dd_key = format!("bus-{id}");
    let is_open = s.open_dropdown.as_deref() == Some(dd_key.as_str());
    dropdown_select(
        &dd_key,
        label,
        &current,
        &opts,
        is_open,
        ctx.p,
        move |s, picked| {
            for &(bus, p1, p2) in bus_options(kind, is_riscv) {
                let fmt = if p2.is_empty() {
                    format!("{bus} ({p1})")
                } else {
                    format!("{bus} ({p1}/{p2})")
                };
                if fmt == picked {
                    s.set_editor_bus(
                        id,
                        bus.to_string(),
                        p1.to_string(),
                        (!p2.is_empty()).then(|| p2.to_string()),
                    );
                    break;
                }
            }
        },
    )
}

/// Builds a compact read-only pin badge row on a component card.
pub(crate) fn pin_pill(label: &str, ctx: &UiCtx<'_>) -> El {
    badge(label, ctx.p.text_dim, ctx.p.control)
}
