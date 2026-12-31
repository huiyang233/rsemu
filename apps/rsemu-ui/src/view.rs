//! Declarative Rune view for the `rsemu-ui` hardware workbench.
//!
//! Renders the top transport bar, target/IO sidebar, crisp nearest-neighbor SSD1306 OLED
//! preview, core registers, UART console, and SPI/I2C/GPIO bus monitors.

use rune::tok::{self, TextStyle, motion};
use rune::{Color, Cursor, Cx, El, ImageFilter, ScrollSpec, Tx, col, el, row, spacer, text};

use crate::AppState;
use crate::sim_host::{BoardPreset, OLED_HEIGHT, OLED_WIDTH};

const OLED_SCALE: f32 = 3.0;

struct Palette {
    bg: Color,
    panel: Color,
    elevated: Color,
    hover: Color,
    press: Color,
    border: Color,
    border_active: Color,
    text: Color,
    text_dim: Color,
    text_muted: Color,
    accent: Color,
    accent_bg: Color,
    green: Color,
    amber: Color,
    red: Color,
    bezel: Color,
    terminal: Color,
}

fn palette() -> Palette {
    Palette {
        bg: Color::srgb(0x0B0F17),
        panel: Color::srgb(0x111827),
        elevated: Color::srgb(0x162032),
        hover: Color::srgb(0x1E2B42),
        press: Color::srgb(0x263752),
        border: Color::srgb(0x1F2D45),
        border_active: Color::srgb(0x38BDF8),
        text: Color::srgb(0xE8EEF8),
        text_dim: Color::srgb(0x94A3B8),
        text_muted: Color::srgb(0x64748B),
        accent: Color::srgb(0x38BDF8),
        accent_bg: Color::srgb(0x10253A),
        green: Color::srgb(0x34D399),
        amber: Color::srgb(0xFBBF24),
        red: Color::srgb(0xF87171),
        bezel: Color::srgb(0x06090F),
        terminal: Color::srgb(0x080C14),
    }
}

fn mono(size: f32, weight: f32) -> TextStyle {
    TextStyle::new(size, weight).mono()
}

fn sans(size: f32, weight: f32) -> TextStyle {
    TextStyle::new(size, weight)
}

fn status_color(p: &Palette, label: &str) -> Color {
    if label.contains("PASS") || label == "RUNNING" {
        p.green
    } else if label.starts_with("FAULT") || label.starts_with("ERR") {
        p.red
    } else {
        p.amber
    }
}

pub fn view(s: &AppState, _: &mut Cx<AppState>) -> El {
    let p = palette();
    col()
        .w_full()
        .h_full()
        .fill(p.bg)
        .child(toolbar(s, &p))
        .child(
            row()
                .grow(1.0)
                .min_h(0.0)
                .gap(12.0)
                .padding(12.0)
                .child(sidebar(s, &p))
                .child(stage(s, &p)),
        )
}

fn toolbar(s: &AppState, p: &Palette) -> El {
    let status_label = if s.load_error.is_some() {
        "LOAD ERR"
    } else if s.running {
        "RUNNING"
    } else if let Some(host) = &s.host {
        host.telemetry.stop_label.as_str()
    } else {
        "IDLE"
    };
    let dot_color = status_color(p, status_label);

    let brand = row()
        .center_y()
        .gap(10.0)
        .child(el().size(8.0, 8.0).radius(4.0).fill(p.accent))
        .child(text("rsemu").font(sans(15.0, 700.0)).color(p.text))
        .child(badge(
            s.active_preset.label(),
            p.accent,
            p.accent_bg,
            p.border_active,
        ))
        .child(badge(
            s.active_preset.arch_tag(),
            p.text_dim,
            p.elevated,
            p.border,
        ))
        .child(badge("Interp", p.text_dim, p.elevated, p.border));

    let status_pill = row()
        .center_y()
        .gap(6.0)
        .px(10.0)
        .h(26.0)
        .radius(13.0)
        .fill(p.elevated)
        .border(1.0, p.border)
        .child(el().size(7.0, 7.0).radius(3.5).fill(dot_color))
        .child(
            text(status_label)
                .font(mono(11.0, 600.0))
                .color(dot_color)
                .single_line(),
        );

    let run_btn = action_btn(
        "btn-run",
        if s.running { "Pause" } else { "Run" },
        s.running,
        p,
        |s: &mut AppState, tx: &mut Tx| {
            if s.host.is_some() {
                s.running = !s.running;
                if s.running {
                    tx.wake_after(std::time::Duration::from_millis(16));
                }
            }
        },
    );

    let step_btn = action_btn("btn-step", "Step", false, p, |s: &mut AppState| {
        s.running = false;
        s.step_once(250_000);
    });

    let reset_btn = action_btn("btn-reset", "Reset", false, p, |s: &mut AppState| {
        s.reset_machine();
    });

    row()
        .w_full()
        .h(52.0)
        .px(16.0)
        .center_y()
        .fill(p.panel)
        .border_sides([0.0, 0.0, 1.0, 0.0], p.border)
        .child(brand)
        .child(spacer())
        .child(
            row()
                .center_y()
                .gap(8.0)
                .child(status_pill)
                .child(run_btn)
                .child(step_btn)
                .child(reset_btn),
        )
}

fn sidebar(s: &AppState, p: &Palette) -> El {
    col()
        .w(228.0)
        .h_full()
        .min_h(0.0)
        .gap(12.0)
        .child(presets_card(s, p))
        .child(io_card(s, p))
        .child(stats_card(s, p))
}

fn presets_card(s: &AppState, p: &Palette) -> El {
    let mut list = col().w_full().gap(5.0);
    for preset in BoardPreset::ALL {
        let active = preset == s.active_preset;
        let key = format!("preset-{}", preset.soc_name());
        let item = row()
            .key(key)
            .w_full()
            .h(38.0)
            .px(10.0)
            .center_y()
            .justify_between()
            .radius(7.0)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .fill(if active { p.accent_bg } else { p.elevated })
            .border(1.0, if active { p.border_active } else { p.border })
            .hover_fill(if active { p.accent_bg } else { p.hover })
            .press_fill(p.press)
            .on_press(move |s: &mut AppState| {
                s.select_preset(preset);
            })
            .child(
                text(preset.label())
                    .font(sans(12.5, if active { 600.0 } else { 500.0 }))
                    .color(if active { p.text } else { p.text_dim })
                    .single_line(),
            )
            .child(
                text(preset.arch_tag())
                    .font(mono(10.0, 500.0))
                    .color(if active { p.accent } else { p.text_muted })
                    .single_line(),
            );
        list = list.child(item);
    }

    card(p, "TARGETS", list)
}

fn io_card(s: &AppState, p: &Palette) -> El {
    let (led_pin, btn_pin) = s.active_preset.pin_labels();
    let led_on = s.host.as_ref().is_some_and(|h| h.telemetry.led_on);
    let btn_pressed = s.host.as_ref().is_some_and(|h| h.button_pressed);

    let led_row = row()
        .w_full()
        .h(30.0)
        .center_y()
        .justify_between()
        .child(
            text(format!("LED ({led_pin})"))
                .font(sans(12.0, 500.0))
                .color(p.text_dim),
        )
        .child(
            row()
                .center_y()
                .gap(7.0)
                .child(
                    el().key("led-dot")
                        .size(12.0, 12.0)
                        .radius(6.0)
                        .fill(if led_on {
                            p.green
                        } else {
                            Color::srgb(0x1E293B)
                        })
                        .border(1.0, if led_on { p.green } else { p.border })
                        .motion(motion::SNAPPY),
                )
                .child(
                    text(if led_on { "ON" } else { "OFF" })
                        .font(mono(11.0, 600.0))
                        .color(if led_on { p.green } else { p.text_muted }),
                ),
        );

    let btn_row = row()
        .key("btn-user-io")
        .w_full()
        .h(32.0)
        .px(10.0)
        .center_y()
        .justify_between()
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .fill(if btn_pressed {
            Color::srgb(0x2D2310)
        } else {
            p.elevated
        })
        .border(1.0, if btn_pressed { p.amber } else { p.border })
        .hover_fill(if btn_pressed {
            Color::srgb(0x3B2E14)
        } else {
            p.hover
        })
        .press_fill(p.press)
        .on_press(|s: &mut AppState| {
            s.toggle_button();
        })
        .child(
            text(format!("BTN ({btn_pin})"))
                .font(sans(12.0, 500.0))
                .color(if btn_pressed { p.amber } else { p.text_dim }),
        )
        .child(
            text(if btn_pressed { "HELD" } else { "UP" })
                .font(mono(10.5, 600.0))
                .color(if btn_pressed { p.amber } else { p.text_muted }),
        );

    let uart_btn = full_btn("btn-uart-ok", "Send UART \"OK\"", p, |s: &mut AppState| {
        if let Some(host) = &mut s.host {
            host.send_uart_rx(b"OK");
        }
    });

    let demo_btn = full_btn("btn-run-pass", "Run to PASS", p, |s: &mut AppState| {
        s.run_demo();
    });

    card(
        p,
        "BOARD I/O",
        col()
            .w_full()
            .gap(8.0)
            .child(led_row)
            .child(btn_row)
            .child(uart_btn)
            .child(demo_btn),
    )
}

fn stats_card(s: &AppState, p: &Palette) -> El {
    let (insns, time_str, mhz, oled_bytes) = match &s.host {
        Some(h) => (
            format_count(h.telemetry.total_insns),
            format_time_us(h.telemetry.virtual_time_us),
            format!("{} MHz", h.telemetry.cpu_hz / 1_000_000),
            format!("{} B", h.telemetry.oled_bytes_written),
        ),
        None => (
            "-".to_string(),
            "-".to_string(),
            "-".to_string(),
            "-".to_string(),
        ),
    };

    col()
        .grow(1.0)
        .min_h(0.0)
        .padding(14.0)
        .radius(10.0)
        .fill(p.panel)
        .border(1.0, p.border)
        .gap(10.0)
        .child(section_title("TELEMETRY", p))
        .child(
            col()
                .w_full()
                .gap(7.0)
                .child(stat_row("Instructions", &insns, p))
                .child(stat_row("Virtual Time", &time_str, p))
                .child(stat_row("CPU Clock", &mhz, p))
                .child(stat_row("OLED Writes", &oled_bytes, p)),
        )
}

fn stage(s: &AppState, p: &Palette) -> El {
    let mut top = row()
        .w_full()
        .gap(12.0)
        .child(oled_card(s, p))
        .child(regs_card(s, p));

    if let Some(err) = &s.load_error {
        top = col()
            .w_full()
            .gap(10.0)
            .child(
                col()
                    .w_full()
                    .padding(12.0)
                    .radius(8.0)
                    .fill(Color::srgb(0x2A1215))
                    .border(1.0, p.red)
                    .child(
                        text(format!("Load error: {err}"))
                            .font(mono(11.5, 500.0))
                            .color(p.red)
                            .wrap(),
                    ),
            )
            .child(top);
    }

    let bottom = row()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(12.0)
        .child(uart_card(s, p))
        .child(bus_card(s, p));

    col()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .gap(12.0)
        .child(top)
        .child(bottom)
}

fn oled_card(s: &AppState, p: &Palette) -> El {
    let disp_w = OLED_WIDTH as f32 * OLED_SCALE;
    let disp_h = OLED_HEIGHT as f32 * OLED_SCALE;
    let has_oled = s.active_preset.i2c_name().is_some();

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
            .gap(4.0)
            .child(
                text("No SSD1306 attached")
                    .font(sans(12.5, 600.0))
                    .color(p.text_dim),
            )
            .child(
                text("SPI2 loopback verification preset")
                    .font(mono(10.5, 400.0))
                    .color(p.text_muted),
            )
    };

    let bezel = col()
        .padding(10.0)
        .radius(8.0)
        .fill(p.bezel)
        .border(1.0, Color::srgb(0x1E293B))
        .child(screen);

    let sub = if has_oled {
        let nonzero = s
            .host
            .as_ref()
            .map_or(0, |h| h.telemetry.oled_nonzero_bytes);
        format!(
            "{} · 0x3C · 128×64 · {nonzero} non-zero bytes",
            s.active_preset.i2c_name().unwrap_or("I2C")
        )
    } else {
        "I2C display disabled on this preset".to_string()
    };

    card(
        p,
        "SSD1306 OLED",
        col()
            .gap(8.0)
            .child(bezel)
            .child(text(sub).font(mono(10.5, 400.0)).color(p.text_muted)),
    )
}

fn regs_card(s: &AppState, p: &Palette) -> El {
    let is_riscv = s.active_preset.is_riscv();
    let names = if is_riscv {
        ["A0", "A1", "A2", "A3"]
    } else {
        ["R0", "R1", "R2", "R3"]
    };

    let (pc, sp, regs) = match &s.host {
        Some(h) => (h.telemetry.pc, h.telemetry.sp, h.telemetry.regs),
        None => (0, 0, [0; 4]),
    };

    let grid = col()
        .w_full()
        .gap(8.0)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(reg_cell("PC", pc, p.accent, p))
                .child(reg_cell("SP", sp, p.text, p)),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(reg_cell(names[0], regs[0], p.text_dim, p))
                .child(reg_cell(names[1], regs[1], p.text_dim, p)),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(reg_cell(names[2], regs[2], p.text_dim, p))
                .child(reg_cell(names[3], regs[3], p.text_dim, p)),
        );

    let periphs = format!(
        "{}  ·  {}  ·  {}  ·  {}",
        s.active_preset.uart_name(),
        s.active_preset.spi_name(),
        s.active_preset.i2c_name().unwrap_or("No I2C"),
        s.active_preset.gpio_name(),
    );

    col()
        .grow(1.0)
        .min_w(0.0)
        .padding(14.0)
        .radius(10.0)
        .fill(p.panel)
        .border(1.0, p.border)
        .gap(10.0)
        .child(section_title("CORE REGISTERS", p))
        .child(grid)
        .child(spacer())
        .child(
            col()
                .w_full()
                .pt(8.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], p.border)
                .gap(3.0)
                .child(
                    text("ATTACHED BUSES")
                        .font(mono(9.5, 600.0))
                        .color(p.text_muted),
                )
                .child(
                    text(periphs)
                        .font(mono(11.0, 500.0))
                        .color(p.text_dim)
                        .single_line(),
                ),
        )
}

fn uart_card(s: &AppState, p: &Palette) -> El {
    let uart_text = s
        .host
        .as_ref()
        .map(|h| h.telemetry.uart_text.as_str())
        .filter(|t| !t.is_empty())
        .unwrap_or("(waiting for UART TX output...)");

    let title = format!("UART CONSOLE ({})", s.active_preset.uart_name());

    col()
        .grow(1.15)
        .min_w(0.0)
        .min_h(0.0)
        .padding(14.0)
        .radius(10.0)
        .fill(p.panel)
        .border(1.0, p.border)
        .gap(8.0)
        .child(section_title(&title, p))
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .padding(10.0)
                .radius(6.0)
                .fill(p.terminal)
                .border(1.0, p.border)
                .scroll(ScrollSpec { stick_bottom: true })
                .child(
                    text(uart_text)
                        .font(mono(11.5, 400.0))
                        .color(if uart_text.starts_with('(') {
                            p.text_muted
                        } else {
                            p.green
                        })
                        .wrap(),
                ),
        )
}

fn bus_card(s: &AppState, p: &Palette) -> El {
    let (spi_hex, i2c_hex, gpio_log) = match &s.host {
        Some(h) => (
            empty_fallback(&h.telemetry.spi_hex, "(no SPI frames)"),
            empty_fallback(&h.telemetry.i2c_hex, "(no I2C writes)"),
            empty_fallback(&h.telemetry.gpio_log, "(no GPIO transitions)"),
        ),
        None => ("-", "-", "-"),
    };

    col()
        .grow(0.85)
        .min_w(0.0)
        .min_h(0.0)
        .padding(14.0)
        .radius(10.0)
        .fill(p.panel)
        .border(1.0, p.border)
        .gap(8.0)
        .child(section_title("BUS TRAFFIC", p))
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .gap(8.0)
                .scroll(ScrollSpec::default())
                .child(bus_block(s.active_preset.spi_name(), spi_hex, p))
                .child(bus_block(
                    s.active_preset.i2c_name().unwrap_or("I2C"),
                    i2c_hex,
                    p,
                ))
                .child(bus_block(s.active_preset.gpio_name(), gpio_log, p)),
        )
}

fn bus_block(label: &str, body: &str, p: &Palette) -> El {
    col()
        .w_full()
        .gap(3.0)
        .padding(8.0)
        .radius(6.0)
        .fill(p.terminal)
        .border(1.0, p.border)
        .child(text(label).font(mono(10.0, 600.0)).color(p.accent))
        .child(
            text(body)
                .font(mono(10.5, 400.0))
                .color(if body.starts_with('(') {
                    p.text_muted
                } else {
                    p.text_dim
                })
                .wrap_anywhere()
                .max_lines(4),
        )
}

fn card(p: &Palette, title: &str, body: El) -> El {
    col()
        .padding(14.0)
        .radius(10.0)
        .fill(p.panel)
        .border(1.0, p.border)
        .gap(10.0)
        .child(section_title(title, p))
        .child(body)
}

fn section_title(label: &str, p: &Palette) -> El {
    text(label)
        .font(tok::type_::SECTION.tracking(0.8))
        .color(p.text_muted)
}

fn badge(label: &str, fg: Color, bg: Color, border: Color) -> El {
    row()
        .center_y()
        .px(8.0)
        .h(22.0)
        .radius(6.0)
        .fill(bg)
        .border(1.0, border)
        .child(text(label).font(mono(10.5, 600.0)).color(fg).single_line())
}

fn action_btn<M>(
    key: &'static str,
    label: &str,
    active: bool,
    p: &Palette,
    on_press: impl rune::IntoPressHandler<M>,
) -> El {
    row()
        .key(key)
        .h(28.0)
        .px(12.0)
        .center()
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .fill(if active { p.accent_bg } else { p.elevated })
        .border(1.0, if active { p.border_active } else { p.border })
        .hover_fill(if active { p.accent_bg } else { p.hover })
        .press_fill(p.press)
        .on_press(on_press)
        .child(
            text(label)
                .font(sans(12.0, 600.0))
                .color(if active { p.accent } else { p.text })
                .single_line(),
        )
}

fn full_btn<M>(
    key: &'static str,
    label: &str,
    p: &Palette,
    on_press: impl rune::IntoPressHandler<M>,
) -> El {
    row()
        .key(key)
        .w_full()
        .h(30.0)
        .center()
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .fill(p.elevated)
        .border(1.0, p.border)
        .hover_fill(p.hover)
        .press_fill(p.press)
        .on_press(on_press)
        .child(
            text(label)
                .font(sans(11.5, 500.0))
                .color(p.text)
                .single_line(),
        )
}

fn stat_row(label: &str, value: &str, p: &Palette) -> El {
    row()
        .w_full()
        .center_y()
        .justify_between()
        .child(text(label).font(sans(11.5, 400.0)).color(p.text_muted))
        .child(text(value).font(mono(11.5, 600.0)).color(p.text))
}

fn reg_cell(name: &str, val: u32, val_color: Color, p: &Palette) -> El {
    row()
        .grow(1.0)
        .min_w(0.0)
        .h(34.0)
        .px(10.0)
        .center_y()
        .justify_between()
        .radius(6.0)
        .fill(p.terminal)
        .border(1.0, p.border)
        .child(text(name).font(mono(10.5, 600.0)).color(p.text_muted))
        .child(
            text(format!("0x{val:08X}"))
                .font(mono(11.5, 600.0))
                .color(val_color)
                .single_line(),
        )
}

fn empty_fallback<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    if value.is_empty() { fallback } else { value }
}

fn format_count(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.2}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

fn format_time_us(us: u64) -> String {
    if us >= 1_000_000 {
        format!("{:.2} s", us as f64 / 1_000_000.0)
    } else if us >= 1_000 {
        format!("{:.2} ms", us as f64 / 1_000.0)
    } else {
        format!("{us} µs")
    }
}
