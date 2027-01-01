//! Shared design palette, typography helpers, and compact UI primitives for `rsemu-ui`.

use rune::tok::{self, TextStyle};
use rune::{Color, Cursor, El, IntoPressHandler, col, row, text};

pub struct Palette {
    pub bg: Color,
    pub panel: Color,
    pub elevated: Color,
    pub hover: Color,
    pub press: Color,
    pub border: Color,
    pub border_active: Color,
    pub text: Color,
    pub text_dim: Color,
    pub text_muted: Color,
    pub accent: Color,
    pub accent_bg: Color,
    pub green: Color,
    pub amber: Color,
    pub red: Color,
    pub red_bg: Color,
    pub purple: Color,
    pub bezel: Color,
    pub terminal: Color,
}

pub fn palette() -> Palette {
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
        red_bg: Color::srgb(0x2A1215),
        purple: Color::srgb(0xA78BFA),
        bezel: Color::srgb(0x06090F),
        terminal: Color::srgb(0x080C14),
    }
}

pub fn mono(size: f32, weight: f32) -> TextStyle {
    TextStyle::new(size, weight).mono()
}

pub fn sans(size: f32, weight: f32) -> TextStyle {
    TextStyle::new(size, weight)
}

pub fn status_color(p: &Palette, label: &str) -> Color {
    if label.contains("PASS") || label == "RUNNING" {
        p.green
    } else if label.starts_with("FAULT") || label.starts_with("ERR") {
        p.red
    } else {
        p.amber
    }
}

pub fn section_title(label: &str, p: &Palette) -> El {
    text(label)
        .font(tok::type_::SECTION.tracking(0.7))
        .color(p.text_muted)
        .single_line()
}

pub fn card(p: &Palette, title: &str, body: El) -> El {
    col()
        .padding(12.0)
        .radius(10.0)
        .fill(p.panel)
        .border(1.0, p.border)
        .gap(8.0)
        .child(section_title(title, p))
        .child(body)
}

pub fn badge(label: &str, fg: Color, bg: Color, border: Color) -> El {
    row()
        .center_y()
        .px(7.0)
        .h(20.0)
        .radius(5.0)
        .fill(bg)
        .border(1.0, border)
        .child(text(label).font(mono(10.0, 600.0)).color(fg).single_line())
}

pub fn action_btn<M>(
    key: impl Into<String>,
    label: &str,
    active: bool,
    p: &Palette,
    on_press: impl IntoPressHandler<M>,
) -> El {
    row()
        .key(key.into())
        .h(26.0)
        .px(10.0)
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
                .font(sans(11.5, 600.0))
                .color(if active { p.accent } else { p.text })
                .single_line(),
        )
}

pub fn small_btn<M>(
    key: impl Into<String>,
    label: &str,
    active: bool,
    danger: bool,
    p: &Palette,
    on_press: impl IntoPressHandler<M>,
) -> El {
    let (bg, border, fg) = if danger {
        (p.red_bg, p.red, p.red)
    } else if active {
        (p.accent_bg, p.border_active, p.accent)
    } else {
        (p.elevated, p.border, p.text_dim)
    };
    row()
        .key(key.into())
        .h(22.0)
        .px(7.0)
        .center()
        .radius(5.0)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .fill(bg)
        .border(1.0, border)
        .hover_fill(if active || danger { bg } else { p.hover })
        .press_fill(p.press)
        .on_press(on_press)
        .child(text(label).font(mono(10.0, 600.0)).color(fg).single_line())
}

pub fn format_count(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.2}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

pub fn format_time_us(us: u64) -> String {
    if us >= 1_000_000 {
        format!("{:.2} s", us as f64 / 1_000_000.0)
    } else if us >= 1_000 {
        format!("{:.2} ms", us as f64 / 1_000.0)
    } else {
        format!("{us} µs")
    }
}
