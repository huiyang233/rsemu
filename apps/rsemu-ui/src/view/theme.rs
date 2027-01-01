//! Shared Dark/Light palettes, 4-tier button hierarchy (no loud outline spam),
//! and real expandable dropdown selector component.

use rune::tok::{self, TextStyle};
use rune::{Color, Cursor, El, IntoPressHandler, ScrollSpec, col, row, spacer, text};

use crate::AppState;
use crate::i18n::{Language, tr};
use crate::settings::ThemeMode;

pub struct Palette {
    pub bg: Color,
    pub sidebar: Color,
    pub panel: Color,
    pub elevated: Color,
    pub control: Color,
    pub hover: Color,
    pub press: Color,
    pub border: Color,
    pub border_active: Color,
    pub text: Color,
    pub text_dim: Color,
    pub text_muted: Color,
    pub accent: Color,
    pub accent_fg: Color,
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
            sidebar: Color::srgb(0x0F1522),
            panel: Color::srgb(0x131B2B),
            elevated: Color::srgb(0x1A2438),
            control: Color::srgb(0x212E47),
            hover: Color::srgb(0x283854),
            press: Color::srgb(0x314466),
            border: Color::srgb(0x23314B),
            border_active: Color::srgb(0x38BDF8),
            text: Color::srgb(0xEDF2FA),
            text_dim: Color::srgb(0x9FB0C8),
            text_muted: Color::srgb(0x6D7E99),
            accent: Color::srgb(0x38BDF8),
            accent_fg: Color::srgb(0x06131E),
            accent_bg: Color::srgb(0x122A42),
            green: Color::srgb(0x34D399),
            green_bg: Color::srgb(0x0F2D24),
            amber: Color::srgb(0xFBBF24),
            amber_bg: Color::srgb(0x32250F),
            red: Color::srgb(0xF87171),
            red_bg: Color::srgb(0x33161A),
            purple: Color::srgb(0xA78BFA),
            bezel: Color::srgb(0x05080E),
            terminal: Color::srgb(0x080C14),
            terminal_text: Color::srgb(0x34D399),
        },
        ThemeMode::Light => Palette {
            bg: Color::srgb(0xF1F5F9),
            sidebar: Color::srgb(0xE8EEF5),
            panel: Color::srgb(0xFFFFFF),
            elevated: Color::srgb(0xF8FAFC),
            control: Color::srgb(0xE2E8F0),
            hover: Color::srgb(0xCBD5E1),
            press: Color::srgb(0xB8C5D6),
            border: Color::srgb(0xD8E1EC),
            border_active: Color::srgb(0x0284C7),
            text: Color::srgb(0x0F172A),
            text_dim: Color::srgb(0x334155),
            text_muted: Color::srgb(0x64748B),
            accent: Color::srgb(0x0284C7),
            accent_fg: Color::srgb(0xFFFFFF),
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
        .font(tok::type_::SECTION.tracking(0.5))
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

/// Non-interactive status pill (visually distinct from buttons: pill radius, no border).
pub fn badge(label: &str, fg: Color, bg: Color) -> El {
    row()
        .center_y()
        .px(8.0)
        .h(20.0)
        .radius(10.0)
        .fill(bg)
        .child(text(label).font(mono(10.0, 600.0)).color(fg).single_line())
}

/// Tier 1: Solid filled primary CTA button (high contrast, zero harsh outline).
pub fn primary_btn<M>(
    key: impl Into<String>,
    label: &str,
    p: &Palette,
    on_press: impl IntoPressHandler<M>,
) -> El {
    row()
        .key(key.into())
        .h(28.0)
        .px(12.0)
        .center()
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .fill(p.accent)
        .hover_fill(p.accent.alpha(0.88))
        .press_fill(p.accent.alpha(0.75))
        .on_press(on_press)
        .child(
            text(label)
                .font(sans(11.5, 600.0))
                .color(p.accent_fg)
                .single_line(),
        )
}

/// Tier 2: Soft filled secondary button (clean surface, no outline clutter).
pub fn secondary_btn<M>(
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
        .fill(if active { p.accent_bg } else { p.control })
        .hover_fill(if active { p.accent_bg } else { p.hover })
        .press_fill(p.press)
        .on_press(on_press)
        .child(
            text(label)
                .font(sans(11.5, if active { 600.0 } else { 500.0 }))
                .color(if active { p.accent } else { p.text })
                .single_line(),
        )
}

/// Tier 3: Compact chip button for toolbars, probes, and register bits (no harsh border).
pub fn small_btn<M>(
    key: impl Into<String>,
    label: &str,
    active: bool,
    danger: bool,
    p: &Palette,
    on_press: impl IntoPressHandler<M>,
) -> El {
    let (bg, fg) = if danger {
        (p.red_bg, p.red)
    } else if active {
        (p.accent_bg, p.accent)
    } else {
        (p.control, p.text_dim)
    };
    row()
        .key(key.into())
        .h(22.0)
        .px(8.0)
        .center()
        .radius(5.0)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .fill(bg)
        .hover_fill(if danger {
            p.red_bg
        } else if active {
            p.accent_bg
        } else {
            p.hover
        })
        .press_fill(p.press)
        .on_press(on_press)
        .child(text(label).font(mono(10.0, 600.0)).color(fg).single_line())
}

/// Tier 4: Danger button (soft red fill; turns solid red when `armed` for confirmation).
pub fn danger_btn<M>(
    key: impl Into<String>,
    label: &str,
    armed: bool,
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
        .fill(if armed { p.red } else { p.red_bg })
        .hover_fill(p.red.alpha(0.85))
        .on_press(on_press)
        .child(
            text(label)
                .font(sans(11.5, 600.0))
                .color(if armed { Color::WHITE } else { p.red })
                .single_line(),
        )
}

/// Compact square SVG icon button (clean surface, no border noise).
pub fn icon_btn<M>(
    key: impl Into<String>,
    label: &str,
    icon: El,
    bg: Color,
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
        .hover_fill(p.hover)
        .press_fill(p.press)
        .on_press(on_press)
        .child(icon)
}

/// Real expandable dropdown selector: clicking toggles an options list showing all choices
/// and optional conflict warnings.
pub fn dropdown_select<F>(
    id: &str,
    label: &str,
    current: &str,
    options: &[(String, Option<String>)],
    is_open: bool,
    p: &Palette,
    on_pick: F,
) -> El
where
    F: Fn(&mut AppState, String) + Clone + 'static,
{
    let dd_id = id.to_string();
    let trigger = row()
        .key(format!("dd-trig-{id}"))
        .w_full()
        .h(28.0)
        .px(9.0)
        .center_y()
        .justify_between()
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .fill(p.elevated)
        .border(1.0, if is_open { p.border_active } else { p.border })
        .hover_fill(p.hover)
        .on_press(move |s: &mut AppState| s.toggle_dropdown(&dd_id))
        .child(
            text(current)
                .font(mono(11.0, 600.0))
                .color(p.text)
                .single_line(),
        )
        .child(
            text(if is_open { "▴" } else { "▾" })
                .font(mono(10.0, 600.0))
                .color(p.text_muted),
        );

    let mut box_col = col()
        .w_full()
        .gap(4.0)
        .child(text(label).font(sans(10.5, 600.0)).color(p.text_muted))
        .child(trigger);

    if is_open {
        let mut menu = col().w_full().gap(2.0);
        for (opt, warn) in options {
            let selected = opt == current;
            let opt_val = opt.clone();
            let cb = on_pick.clone();
            let mut item = row()
                .key(format!("dd-opt-{id}-{opt}"))
                .w_full()
                .h(24.0)
                .px(8.0)
                .center_y()
                .justify_between()
                .radius(4.0)
                .cursor(Cursor::Pointer)
                .fill(if selected {
                    p.accent_bg
                } else if warn.is_some() {
                    p.red_bg
                } else {
                    p.panel
                })
                .hover_fill(p.hover)
                .on_press(move |s: &mut AppState| {
                    cb(s, opt_val.clone());
                    s.open_dropdown = None;
                })
                .child(
                    text(opt)
                        .font(mono(10.5, if selected { 700.0 } else { 500.0 }))
                        .color(if selected {
                            p.accent
                        } else if warn.is_some() {
                            p.red
                        } else {
                            p.text
                        })
                        .single_line(),
                )
                .child(spacer());
            if let Some(w) = warn {
                item = item.child(text(w).font(mono(9.0, 600.0)).color(p.red).single_line());
            }
            menu = menu.child(item);
        }
        box_col = box_col.child(
            col()
                .w_full()
                .max_h(136.0)
                .padding(4.0)
                .radius(6.0)
                .fill(p.panel)
                .border(1.0, p.border_active)
                .scroll(ScrollSpec::default())
                .child(menu),
        );
    }
    box_col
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
