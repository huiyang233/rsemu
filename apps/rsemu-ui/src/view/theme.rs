//! Shared Dark/Light palettes, typography helpers, and compact UI primitives for `rsemu-ui`.

use rune::tok::{self, TextStyle};
use rune::{Color, Cursor, El, IntoPressHandler, col, row, text};

use crate::i18n::{Language, tr};
use crate::settings::ThemeMode;

pub struct Palette {
    pub bg: Color,
    pub sidebar: Color,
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
    pub green_bg: Color,
    pub amber: Color,
    pub amber_bg: Color,
    pub red: Color,
    pub red_bg: Color,
    pub purple: Color,
    pub bezel: Color,
    pub terminal: Color,
    pub terminal_text: Color,
}

pub fn palette(mode: ThemeMode) -> Palette {
    match mode {
        ThemeMode::Dark => Palette {
            bg: Color::srgb(0x0B0F17),
            sidebar: Color::srgb(0x0E1420),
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
            green_bg: Color::srgb(0x0E2A22),
            amber: Color::srgb(0xFBBF24),
            amber_bg: Color::srgb(0x2D2310),
            red: Color::srgb(0xF87171),
            red_bg: Color::srgb(0x2A1215),
            purple: Color::srgb(0xA78BFA),
            bezel: Color::srgb(0x06090F),
            terminal: Color::srgb(0x080C14),
            terminal_text: Color::srgb(0x34D399),
        },
        ThemeMode::Light => Palette {
            bg: Color::srgb(0xF1F5F9),
            sidebar: Color::srgb(0xE2E8F0),
            panel: Color::srgb(0xFFFFFF),
            elevated: Color::srgb(0xF8FAFC),
            hover: Color::srgb(0xE2E8F0),
            press: Color::srgb(0xCBD5E1),
            border: Color::srgb(0xCBD5E1),
            border_active: Color::srgb(0x0284C7),
            text: Color::srgb(0x0F172A),
            text_dim: Color::srgb(0x334155),
            text_muted: Color::srgb(0x64748B),
            accent: Color::srgb(0x0284C7),
            accent_bg: Color::srgb(0xE0F2FE),
            green: Color::srgb(0x059669),
            green_bg: Color::srgb(0xD1FAE5),
            amber: Color::srgb(0xD97706),
            amber_bg: Color::srgb(0xFEF3C7),
            red: Color::srgb(0xDC2626),
            red_bg: Color::srgb(0xFEE2E2),
            purple: Color::srgb(0x7C3AED),
            bezel: Color::srgb(0x0F172A),
            terminal: Color::srgb(0x0F172A),
            terminal_text: Color::srgb(0x34D399),
        },
    }
}

/// Bundles active palette and language so view builders stay concise.
pub struct UiCtx<'a> {
    pub p: &'a Palette,
    pub lang: Language,
}

impl UiCtx<'_> {
    #[inline]
    pub const fn t(&self, zh: &'static str, en: &'static str) -> &'static str {
        tr(self.lang, zh, en)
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
        .font(tok::type_::SECTION.tracking(0.6))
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

pub fn icon_btn<M>(
    key: impl Into<String>,
    label: &str,
    icon: El,
    bg: Color,
    border: Color,
    p: &Palette,
    on_press: impl IntoPressHandler<M>,
) -> El {
    row()
        .key(key.into())
        .label(label)
        .size(30.0, 28.0)
        .center()
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .fill(bg)
        .border(1.0, border)
        .hover_fill(p.hover)
        .press_fill(p.press)
        .on_press(on_press)
        .child(icon)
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
