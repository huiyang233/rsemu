//! `设置` (`Settings`) page: Light/Dark theme, Chinese/English language, and sidebar defaults.

use rune::{El, col, row, text};

use crate::AppState;
use crate::i18n::Language;
use crate::settings::ThemeMode;
use crate::view::theme::{UiCtx, action_btn, card, mono, sans};

pub fn settings_view(s: &AppState, ctx: &UiCtx<'_>) -> El {
    let p = ctx.p;

    let theme_card = card(
        p,
        ctx.t("外观主题", "APPEARANCE / THEME"),
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(action_btn(
                "set-theme-dark",
                ctx.t("深色主题 (Dark)", "Dark Theme"),
                s.settings.theme == ThemeMode::Dark,
                p,
                |s: &mut AppState| s.set_theme(ThemeMode::Dark),
            ))
            .child(action_btn(
                "set-theme-light",
                ctx.t("浅色主题 (Light)", "Light Theme"),
                s.settings.theme == ThemeMode::Light,
                p,
                |s: &mut AppState| s.set_theme(ThemeMode::Light),
            )),
    );

    let lang_card = card(
        p,
        ctx.t("界面语言", "LANGUAGE"),
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(action_btn(
                "set-lang-zh",
                "中文 (简体)",
                s.settings.lang == Language::Zh,
                p,
                |s: &mut AppState| s.set_language(Language::Zh),
            ))
            .child(action_btn(
                "set-lang-en",
                "English",
                s.settings.lang == Language::En,
                p,
                |s: &mut AppState| s.set_language(Language::En),
            )),
    );

    let layout_card = card(
        p,
        ctx.t("侧边栏默认状态", "SIDEBAR LAYOUT"),
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(action_btn(
                "set-toggle-left",
                if s.settings.left_collapsed {
                    ctx.t("展开左侧导航", "Expand Left Rail")
                } else {
                    ctx.t("收起左侧导航", "Collapse Left Rail")
                },
                !s.settings.left_collapsed,
                p,
                |s: &mut AppState| s.toggle_left_sidebar(),
            ))
            .child(action_btn(
                "set-toggle-right",
                if s.settings.right_collapsed {
                    ctx.t("展开右侧 SVD 栏", "Expand Right SVD")
                } else {
                    ctx.t("收起右侧 SVD 栏", "Collapse Right SVD")
                },
                !s.settings.right_collapsed,
                p,
                |s: &mut AppState| s.toggle_right_sidebar(),
            )),
    );

    let info_card = card(
        p,
        ctx.t("配置持久化", "PERSISTENCE"),
        col()
            .w_full()
            .gap(4.0)
            .child(
                text(ctx.t(
                    "设置自动保存至 configs/ui_settings.json（包含主题、语言、侧边栏折叠状态与上次工程路径）。",
                    "Settings auto-save to configs/ui_settings.json (theme, language, sidebar state, last project).",
                ))
                .font(sans(11.5, 400.0))
                .color(p.text_dim)
                .wrap(),
            )
            .child(
                text(format!(
                    "{}: {}",
                    ctx.t("上次工程", "Last Project"),
                    s.settings.last_project.as_deref().unwrap_or("-")
                ))
                .font(mono(10.5, 400.0))
                .color(p.text_muted),
            ),
    );

    col()
        .w_full()
        .h_full()
        .min_h(0.0)
        .gap(10.0)
        .child(theme_card)
        .child(lang_card)
        .child(layout_card)
        .child(info_card)
}
