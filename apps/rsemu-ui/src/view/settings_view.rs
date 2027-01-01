//! `设置` (`Settings`) page: Light/Dark theme, Chinese/English language, sidebar layout.
//! Zero unnecessary filler text.

use rune::{El, col, row};

use crate::AppState;
use crate::i18n::Language;
use crate::settings::{CpuEngineChoice, ThemeMode};
use crate::view::theme::{UiCtx, card, primary_btn, secondary_btn};

pub fn settings_view(s: &AppState, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;

    let theme_card = card(
        p,
        ctx.t("主题", "THEME"),
        row()
            .w_full()
            .gap(8.0)
            .child(if s.settings.theme == ThemeMode::Dark {
                primary_btn(
                    "set-theme-dark",
                    ctx.t("深色", "Dark"),
                    p,
                    |s: &mut AppState| {
                        s.set_theme(ThemeMode::Dark);
                    },
                )
            } else {
                secondary_btn(
                    "set-theme-dark",
                    ctx.t("深色", "Dark"),
                    false,
                    p,
                    |s: &mut AppState| {
                        s.set_theme(ThemeMode::Dark);
                    },
                )
            })
            .child(if s.settings.theme == ThemeMode::Light {
                primary_btn(
                    "set-theme-light",
                    ctx.t("浅色", "Light"),
                    p,
                    |s: &mut AppState| {
                        s.set_theme(ThemeMode::Light);
                    },
                )
            } else {
                secondary_btn(
                    "set-theme-light",
                    ctx.t("浅色", "Light"),
                    false,
                    p,
                    |s: &mut AppState| {
                        s.set_theme(ThemeMode::Light);
                    },
                )
            }),
    );

    let lang_card = card(
        p,
        ctx.t("语言", "LANGUAGE"),
        row()
            .w_full()
            .gap(8.0)
            .child(if s.settings.lang == Language::Zh {
                primary_btn("set-lang-zh", "中文", p, |s: &mut AppState| {
                    s.set_language(Language::Zh);
                })
            } else {
                secondary_btn("set-lang-zh", "中文", false, p, |s: &mut AppState| {
                    s.set_language(Language::Zh);
                })
            })
            .child(if s.settings.lang == Language::En {
                primary_btn("set-lang-en", "English", p, |s: &mut AppState| {
                    s.set_language(Language::En);
                })
            } else {
                secondary_btn("set-lang-en", "English", false, p, |s: &mut AppState| {
                    s.set_language(Language::En);
                })
            }),
    );

    let layout_card = card(
        p,
        ctx.t("侧边栏", "SIDEBARS"),
        row()
            .w_full()
            .gap(8.0)
            .child(secondary_btn(
                "set-toggle-left",
                if s.settings.left_collapsed {
                    ctx.t("展开左侧栏", "Expand Left")
                } else {
                    ctx.t("收起左侧栏", "Collapse Left")
                },
                !s.settings.left_collapsed,
                p,
                |s: &mut AppState| s.toggle_left_sidebar(),
            ))
            .child(secondary_btn(
                "set-toggle-right",
                if s.settings.right_collapsed {
                    ctx.t("展开右侧 SVD", "Expand Right SVD")
                } else {
                    ctx.t("收起右侧 SVD", "Collapse Right SVD")
                },
                !s.settings.right_collapsed,
                p,
                |s: &mut AppState| s.toggle_right_sidebar(),
            )),
    );

    let engine_card = card(
        p,
        ctx.t("CPU 仿真引擎", "CPU ENGINE"),
        row()
            .w_full()
            .gap(8.0)
            .child(if s.settings.engine == CpuEngineChoice::Unicorn {
                primary_btn(
                    "set-engine-unicorn",
                    "Unicorn JIT",
                    p,
                    |s: &mut AppState| {
                        s.set_engine(CpuEngineChoice::Unicorn);
                    },
                )
            } else {
                secondary_btn(
                    "set-engine-unicorn",
                    "Unicorn JIT",
                    false,
                    p,
                    |s: &mut AppState| {
                        s.set_engine(CpuEngineChoice::Unicorn);
                    },
                )
            })
            .child(if s.settings.engine == CpuEngineChoice::Interp {
                primary_btn(
                    "set-engine-interp",
                    "Interp (Rust)",
                    p,
                    |s: &mut AppState| {
                        s.set_engine(CpuEngineChoice::Interp);
                    },
                )
            } else {
                secondary_btn(
                    "set-engine-interp",
                    "Interp (Rust)",
                    false,
                    p,
                    |s: &mut AppState| {
                        s.set_engine(CpuEngineChoice::Interp);
                    },
                )
            }),
    );

    col()
        .w_full()
        .h_full()
        .min_h(0.0)
        .gap(10.0)
        .child(theme_card)
        .child(lang_card)
        .child(engine_card)
        .child(layout_card)
}
