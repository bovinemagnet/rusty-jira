//! Application themes: the Rusty Jira light and dark gpui-component themes, and showing the
//! stored [`ThemePreference`].
//!
//! The app's own surfaces paint from [`Palette`] (design spec §1.1 and §1.2). gpui-component's
//! widgets (inputs, buttons, scrollbars, popovers) paint from its global [`Theme`], so the bundled
//! theme set in `themes/rusty-jira.json` gives them the same tokens. Both read one mode, the
//! global theme's, so app surfaces and widgets cannot drift apart. The theme file is data only:
//! parsed as JSON at start-up, never run.

use crate::tokens::Palette;
use gpui::{App, SharedString, Window};
use gpui_component::theme::{ActiveTheme, Theme, ThemeConfig, ThemeMode, ThemeSet};
use rusty_jira_domain::ThemePreference;
use std::rc::Rc;

/// The bundled theme set: "Rusty Jira Light" and "Rusty Jira Dark".
pub const THEME_SET_JSON: &str = include_str!("../themes/rusty-jira.json");

/// The bundled light and dark themes, in that order.
pub fn bundled_themes() -> Result<(ThemeConfig, ThemeConfig), String> {
    let set: ThemeSet = serde_json::from_str(THEME_SET_JSON)
        .map_err(|e| format!("bundled theme set is not valid: {e}"))?;
    let mut light = None;
    let mut dark = None;
    for theme in set.themes {
        let slot = if theme.mode.is_dark() {
            &mut dark
        } else {
            &mut light
        };
        if slot.is_none() {
            *slot = Some(theme);
        }
    }
    match (light, dark) {
        (Some(light), Some(dark)) => Ok((light, dark)),
        _ => Err("bundled theme set needs one light and one dark theme".to_owned()),
    }
}

/// Installs the bundled themes as gpui-component's light and dark themes. They take effect at
/// the next [`apply_theme_preference`]. If the bundled file cannot be read, gpui-component's
/// default themes stay in place and the failure is logged.
pub fn install_themes(cx: &mut App) {
    match bundled_themes() {
        Ok((light, dark)) => {
            let theme = Theme::global_mut(cx);
            theme.light_theme = Rc::new(light);
            theme.dark_theme = Rc::new(dark);
        }
        Err(error) => tracing::error!(%error, "keeping the default widget themes"),
    }
}

/// Shows `preference` in every window: `Dark` and `Light` select that theme; `System` follows
/// the window's appearance, or the platform's when there is no window yet.
pub fn apply_theme_preference(
    preference: ThemePreference,
    window: Option<&mut Window>,
    cx: &mut App,
) {
    match preference {
        ThemePreference::Dark => Theme::change(ThemeMode::Dark, window, cx),
        ThemePreference::Light => Theme::change(ThemeMode::Light, window, cx),
        ThemePreference::System => Theme::sync_system_appearance(window, cx),
    }
}

/// The theme's monospace family, which gpui-component resolves to one installed on the machine
/// (§1.4: issue keys, version names, JQL and code).
pub fn mono_font(cx: &App) -> SharedString {
    cx.theme().mono_font_family.clone()
}

/// The app palette for the theme mode currently shown.
pub fn palette(cx: &App) -> Palette {
    Palette::for_mode(cx.theme().is_dark())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Rgba;

    fn hex(value: Option<&gpui::SharedString>, key: &str, theme: &str) -> Rgba {
        let value = value.unwrap_or_else(|| panic!("{theme} has no `{key}`"));
        Rgba::try_from(value.as_ref())
            .unwrap_or_else(|_| panic!("{theme} `{key}` is not a hex colour: {value}"))
    }

    /// The widget theme's core colours are the app palette's, in both modes, so gpui-component
    /// inputs, buttons and focus rings match the surfaces around them.
    #[test]
    fn bundled_themes_match_the_palette() {
        let (light, dark) = bundled_themes().expect("bundled theme set");
        assert_eq!(light.mode, ThemeMode::Light);
        assert_eq!(dark.mode, ThemeMode::Dark);
        assert_eq!(light.name.as_ref(), "Rusty Jira Light");
        assert_eq!(dark.name.as_ref(), "Rusty Jira Dark");
        for (theme, palette) in [(&light, Palette::light()), (&dark, Palette::dark())] {
            let name = theme.name.as_ref();
            let c = &theme.colors;
            let pairs = [
                (
                    "background",
                    hex(c.background.as_ref(), "background", name),
                    palette.bg_list,
                ),
                (
                    "foreground",
                    hex(c.foreground.as_ref(), "foreground", name),
                    palette.text_primary,
                ),
                (
                    "border",
                    hex(c.border.as_ref(), "border", name),
                    palette.border,
                ),
                (
                    "input.border",
                    hex(c.input.as_ref(), "input.border", name),
                    palette.border_control,
                ),
                (
                    "primary.background",
                    hex(c.primary.as_ref(), "primary", name),
                    palette.accent,
                ),
                (
                    "primary.foreground",
                    hex(c.primary_foreground.as_ref(), "primary.foreground", name),
                    palette.accent_on,
                ),
                ("ring", hex(c.ring.as_ref(), "ring", name), palette.accent),
                (
                    "muted.foreground",
                    hex(c.muted_foreground.as_ref(), "muted.foreground", name),
                    palette.text_muted,
                ),
                (
                    "list.active.background",
                    hex(c.list_active.as_ref(), "list.active.background", name),
                    palette.bg_selected,
                ),
            ];
            for (key, theme_colour, palette_colour) in pairs {
                assert_eq!(
                    theme_colour, palette_colour,
                    "{name} `{key}` drifted from the palette"
                );
            }
        }
    }

    /// `fg` composited over the opaque `bg`, as the widget paints a translucent fill.
    fn over(fg: gpui::Hsla, bg: Rgba) -> Rgba {
        let fg = Rgba::from(fg);
        let mix = |f: f32, b: f32| f * fg.a + b * (1.0 - fg.a);
        Rgba {
            r: mix(fg.r, bg.r),
            g: mix(fg.g, bg.g),
            b: mix(fg.b, bg.b),
            a: 1.0,
        }
    }

    /// The danger buttons (discard a draft, overwrite the server, sign out and purge) draw their
    /// label on a translucent danger fill, over the warning banner or the settings dialog.
    #[gpui::test]
    fn danger_button_labels_meet_text_contrast(cx: &mut gpui::TestAppContext) {
        use crate::tokens::tests::contrast_ratio;
        cx.update(|cx| {
            gpui_component::init(cx);
            install_themes(cx);
            for (preference, palette) in [
                (ThemePreference::Light, Palette::light()),
                (ThemePreference::Dark, Palette::dark()),
            ] {
                apply_theme_preference(preference, None, cx);
                let theme = cx.theme();
                let label = Rgba::from(theme.button_danger_foreground);
                for (surface, bg) in [
                    ("warning.bg", palette.warning_bg),
                    ("bg.input", palette.bg_input),
                ] {
                    let fill = over(theme.button_danger, bg);
                    let ratio = contrast_ratio(label, fill);
                    assert!(
                        ratio >= 4.5,
                        "{preference:?} danger button label on {surface}: {ratio:.2} < 4.5"
                    );
                }
            }
        });
    }

    /// Issue keys, version names, JQL and code use the theme's mono font (§1.4). The generic
    /// name `monospace` is not a family GPUI can load on Linux, so naming it logs a font-load
    /// failure at start-up; the test platform's text system resolves every name, so this checks
    /// the sources instead.
    #[test]
    fn mono_text_uses_the_theme_mono_family_not_a_generic_name() {
        let generic = concat!("font_family(", "\"monospace\")");
        for (file, source) in [
            ("adf_view.rs", include_str!("adf_view.rs")),
            ("hierarchy_view.rs", include_str!("hierarchy_view.rs")),
            ("releases_view.rs", include_str!("releases_view.rs")),
            ("workspace.rs", include_str!("workspace.rs")),
            ("icons.rs", include_str!("icons.rs")),
        ] {
            let uses = source.matches(generic).count();
            assert_eq!(
                uses, 0,
                "{file} names the generic `monospace` family {uses} times"
            );
        }
    }

    /// Every colour key in the bundled file is one gpui-component reads; an unknown or misspelt
    /// key would be ignored without an error.
    #[test]
    fn bundled_theme_keys_are_all_read_by_gpui_component() {
        let raw: serde_json::Value = serde_json::from_str(THEME_SET_JSON).expect("theme JSON");
        let (light, dark) = bundled_themes().expect("bundled theme set");
        let themes = raw["themes"].as_array().expect("themes array");
        for (raw_theme, parsed) in themes.iter().zip([light, dark]) {
            let read = serde_json::to_value(&parsed.colors).expect("serialise colours");
            let raw_colours = raw_theme["colors"].as_object().expect("colours object");
            for key in raw_colours.keys() {
                assert!(
                    read.get(key).is_some_and(|v| !v.is_null()),
                    "{} `{key}` is not a gpui-component theme key",
                    parsed.name
                );
            }
        }
    }
}
