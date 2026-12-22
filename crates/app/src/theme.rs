//! Night and sunrise: Lumipane's colours, from its logo, in a light and a dark
//! version. Windows' app mode picks one, and the window follows it live.
//!
//! The sun is too pale for text on a light page, so light mode draws accent
//! text in the logo's crimson. Buttons are the sun with dark labels in
//! both. The window's traffic lights, the record button and the "plugged
//! in" dot keep their usual red, yellow and green: those mean something.

use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

#[derive(Debug)]
pub struct Theme {
    pub light: bool,
    /// The frame around the phone's screen, like the edge of the phone.
    pub frame: [f32; 3],
    /// Behind a page shown instead of the phone's screen.
    pub page: D2D1_COLOR_F,
    pub text: D2D1_COLOR_F,
    pub text_soft: D2D1_COLOR_F,
    pub text_faint: D2D1_COLOR_F,
    /// Button and chip fill, and what is written on it.
    pub accent: D2D1_COLOR_F,
    pub on_accent: D2D1_COLOR_F,
    /// Accent as text, icons and outlines on the page.
    pub accent_ink: D2D1_COLOR_F,
    /// A row on a page, and that row under the pointer.
    pub row: D2D1_COLOR_F,
    pub row_hover: D2D1_COLOR_F,
    /// A checklist step that is done, and its tick.
    pub done: D2D1_COLOR_F,
    pub on_done: D2D1_COLOR_F,
    /// A checklist step still to come: its circle.
    pub outline: D2D1_COLOR_F,
    /// Over the picture while files are dragged onto it.
    pub drop_scrim: D2D1_COLOR_F,
    /// Short messages: the pill and its text.
    pub toast: D2D1_COLOR_F,
    pub on_toast: D2D1_COLOR_F,
    /// The hover bar: body, the line above the window, icons, icon under the
    /// pointer.
    pub bar: D2D1_COLOR_F,
    pub bar_line: D2D1_COLOR_F,
    pub bar_icon: D2D1_COLOR_F,
    pub bar_hover: D2D1_COLOR_F,
    /// The name under a bar icon the pointer rests on.
    pub tip: D2D1_COLOR_F,
    pub tip_edge: D2D1_COLOR_F,
    pub panel: PanelTheme,
}

/// Local patch: the information panel, its setup guide and its handle.
#[derive(Debug)]
pub struct PanelTheme {
    pub body: D2D1_COLOR_F,
    pub edge: D2D1_COLOR_F,
    pub text: D2D1_COLOR_F,
    pub text_soft: D2D1_COLOR_F,
    /// Section labels, captions and hints.
    pub text_faint: D2D1_COLOR_F,
    pub disabled: D2D1_COLOR_F,
    /// A group of rows, the line between two rows, what is under the pointer.
    pub group: D2D1_COLOR_F,
    pub line: D2D1_COLOR_F,
    pub hover: D2D1_COLOR_F,
    /// A small button and the close button, and them under the pointer.
    pub button: D2D1_COLOR_F,
    pub button_hover: D2D1_COLOR_F,
    /// The chosen half of USB | Wi-Fi.
    pub chosen: D2D1_COLOR_F,
    /// Accent fill and what is written on it, accent text, a tint behind it.
    pub accent: D2D1_COLOR_F,
    pub on_accent: D2D1_COLOR_F,
    pub accent_text: D2D1_COLOR_F,
    pub accent_tint: D2D1_COLOR_F,
    pub accent_tint_hover: D2D1_COLOR_F,
    /// Switches: on, off, unavailable, and their knob.
    pub switch_on: D2D1_COLOR_F,
    pub switch_off: D2D1_COLOR_F,
    pub switch_disabled: D2D1_COLOR_F,
    pub knob: D2D1_COLOR_F,
    pub knob_disabled: D2D1_COLOR_F,
    /// All is well, and something to do.
    pub good: D2D1_COLOR_F,
    pub good_tint: D2D1_COLOR_F,
    pub warn_text: D2D1_COLOR_F,
    /// The handle: its face, edge and chevron, and them under the pointer.
    pub tab: D2D1_COLOR_F,
    pub tab_hover: D2D1_COLOR_F,
    pub tab_edge: D2D1_COLOR_F,
    pub tab_edge_hover: D2D1_COLOR_F,
    pub tab_mark: D2D1_COLOR_F,
    pub tab_mark_hover: D2D1_COLOR_F,
}

const fn hex(rgb: u32) -> D2D1_COLOR_F {
    alpha(rgb, 1.0)
}

const fn alpha(rgb: u32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((rgb >> 16) & 255) as f32 / 255.0,
        g: ((rgb >> 8) & 255) as f32 / 255.0,
        b: (rgb & 255) as f32 / 255.0,
        a,
    }
}

const fn rgb(rgb: u32) -> [f32; 3] {
    let c = hex(rgb);
    [c.r, c.g, c.b]
}

/// The logo's sun, and what reads on it.
const SUN: u32 = 0xFFC23D;
const ON_SUN: u32 = 0x1B1524;

pub static DARK: Theme = Theme {
    light: false,
    frame: rgb(0x1C1926),
    page: hex(0x17151F),
    text: hex(0xF6EEE8),
    text_soft: hex(0xB9AFC0),
    text_faint: hex(0x9D93A8),
    accent: hex(SUN),
    on_accent: hex(ON_SUN),
    accent_ink: hex(SUN),
    row: alpha(0xFFFFFF, 0.06),
    row_hover: alpha(0xFFFFFF, 0.12),
    done: hex(0x7A1D3C),
    on_done: hex(0xFFE3D8),
    outline: hex(0x574E69),
    drop_scrim: alpha(0x17151F, 0.86),
    toast: alpha(0x262233, 0.95),
    on_toast: hex(0xF6EEE8),
    bar: hex(0x2A2538),
    bar_line: alpha(0x000000, 0.35),
    bar_icon: alpha(0xF6EEE8, 0.95),
    bar_hover: alpha(0xFFFFFF, 0.16),
    tip: hex(0x302A40),
    tip_edge: alpha(0xFFFFFF, 0.14),
    panel: PanelTheme {
        body: hex(0x221E2E),
        edge: alpha(0xFFFFFF, 0.10),
        text: hex(0xF6EEE8),
        text_soft: hex(0xB9AFC0),
        text_faint: hex(0xA89EB3),
        disabled: alpha(0xF6EEE8, 0.34),
        group: alpha(0xFFFFFF, 0.05),
        line: alpha(0xFFFFFF, 0.07),
        hover: alpha(0xFFFFFF, 0.07),
        button: alpha(0xFFFFFF, 0.09),
        button_hover: alpha(0xFFFFFF, 0.17),
        chosen: alpha(0xFFFFFF, 0.18),
        accent: hex(SUN),
        on_accent: hex(ON_SUN),
        accent_text: hex(SUN),
        accent_tint: alpha(SUN, 0.16),
        accent_tint_hover: alpha(SUN, 0.28),
        switch_on: hex(0x34C759),
        switch_off: alpha(0xFFFFFF, 0.22),
        switch_disabled: alpha(0xFFFFFF, 0.08),
        knob: hex(0xFFFFFF),
        knob_disabled: alpha(0xFFFFFF, 0.40),
        good: hex(0x34C759),
        good_tint: alpha(0x34C759, 0.14),
        warn_text: hex(0xFF9A76),
        tab: hex(0x2A2538),
        tab_hover: hex(0x3B3450),
        tab_edge: alpha(SUN, 0.24),
        tab_edge_hover: alpha(SUN, 0.60),
        tab_mark: hex(0xF3D9B8),
        tab_mark_hover: hex(0xFFFFFF),
    },
};

pub static LIGHT: Theme = Theme {
    light: true,
    frame: rgb(0xDCCFC6),
    page: hex(0xFBF5EE),
    text: hex(0x221C2B),
    text_soft: hex(0x62576B),
    text_faint: hex(0x6B6074),
    accent: hex(SUN),
    on_accent: hex(ON_SUN),
    accent_ink: hex(0xA3274B),
    row: alpha(0x2C2438, 0.06),
    row_hover: alpha(0x2C2438, 0.11),
    done: hex(0x7A1D3C),
    on_done: hex(0xFFE3D8),
    outline: hex(0xBFB0B5),
    drop_scrim: alpha(0xFBF5EE, 0.90),
    toast: alpha(0xFFFFFF, 0.97),
    on_toast: hex(0x221C2B),
    bar: hex(0xF0E5DB),
    bar_line: alpha(0x2C2438, 0.14),
    bar_icon: hex(0x2C2438),
    bar_hover: alpha(0x2C2438, 0.10),
    tip: hex(0xFFFFFF),
    tip_edge: alpha(0x2C2438, 0.18),
    panel: PanelTheme {
        body: hex(0xFFFBF6),
        edge: alpha(0x2C2438, 0.16),
        text: hex(0x221C2B),
        text_soft: hex(0x62576B),
        text_faint: hex(0x6B6074),
        disabled: alpha(0x221C2B, 0.36),
        group: alpha(0x2C2438, 0.055),
        line: alpha(0x2C2438, 0.10),
        hover: alpha(0x2C2438, 0.06),
        button: alpha(0x2C2438, 0.09),
        button_hover: alpha(0x2C2438, 0.17),
        chosen: hex(0xFFFFFF),
        accent: hex(SUN),
        on_accent: hex(ON_SUN),
        accent_text: hex(0x98224A),
        accent_tint: alpha(SUN, 0.32),
        accent_tint_hover: alpha(SUN, 0.52),
        switch_on: hex(0x2FB350),
        switch_off: alpha(0x2C2438, 0.32),
        switch_disabled: alpha(0x2C2438, 0.12),
        knob: hex(0xFFFFFF),
        knob_disabled: alpha(0xFFFFFF, 0.70),
        good: hex(0x2FB350),
        good_tint: alpha(0x2FB350, 0.16),
        warn_text: hex(0x8A5200),
        tab: hex(0xF0E5DB),
        tab_hover: hex(0xFFFBF6),
        tab_edge: alpha(0x2C2438, 0.26),
        tab_edge_hover: hex(0xC4627F),
        tab_mark: hex(0x4A3E55),
        tab_mark_hover: hex(0x1B1524),
    },
};

pub fn of(light: bool) -> &'static Theme {
    if light { &LIGHT } else { &DARK }
}

/// The theme for Windows' current mode. `MIRROR_THEME=light|dark` overrides
/// it, to try one without changing the system's.
pub fn for_system(system_light: bool) -> &'static Theme {
    match std::env::var("MIRROR_THEME").as_deref() {
        Ok("light") => &LIGHT,
        Ok("dark") => &DARK,
        _ => of(system_light),
    }
}

impl Default for &'static Theme {
    fn default() -> Self {
        &DARK
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WCAG contrast between two opaque colours.
    fn contrast(a: D2D1_COLOR_F, b: D2D1_COLOR_F) -> f32 {
        fn lum(c: D2D1_COLOR_F) -> f32 {
            let f = |v: f32| if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
            0.2126 * f(c.r) + 0.7152 * f(c.g) + 0.0722 * f(c.b)
        }
        let (x, y) = (lum(a), lum(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    #[test]
    fn text_is_readable_in_both_themes() {
        for t in [&DARK, &LIGHT] {
            assert!(contrast(t.text, t.page) >= 7.0, "main text, light {}", t.light);
            assert!(contrast(t.text_soft, t.page) >= 4.5, "soft text, light {}", t.light);
            assert!(contrast(t.accent_ink, t.page) >= 4.5, "accent text, light {}", t.light);
            assert!(contrast(t.on_accent, t.accent) >= 4.5, "button label, light {}", t.light);
            assert!(contrast(t.on_done, t.done) >= 4.5, "tick, light {}", t.light);
            assert!(contrast(t.text_faint, t.page) >= 4.5, "faint text, light {}", t.light);
            assert!(contrast(t.on_toast, over(t.toast, t.page)) >= 4.5, "toast, light {}", t.light);
            assert!(contrast(t.text, t.tip) >= 4.5 && contrast(t.text_soft, t.tip) >= 4.5, "tip, light {}", t.light);
        }
    }

    /// `c` as it looks painted over `under`.
    fn over(c: D2D1_COLOR_F, under: D2D1_COLOR_F) -> D2D1_COLOR_F {
        let mix = |a: f32, b: f32| a * c.a + b * (1.0 - c.a);
        D2D1_COLOR_F { r: mix(c.r, under.r), g: mix(c.g, under.g), b: mix(c.b, under.b), a: 1.0 }
    }

    #[test]
    fn panel_text_is_readable_where_it_is_drawn() {
        for t in [&DARK, &LIGHT] {
            let p = &t.panel;
            let group = over(p.group, p.body);
            // On the card, in a group, and on a row under the pointer.
            for (name, c) in [("text", p.text), ("soft", p.text_soft), ("faint", p.text_faint), ("accent", p.accent_text)] {
                for (place, under) in [("card", p.body), ("group", group)] {
                    let k = contrast(c, under);
                    assert!(k >= 4.5, "{name} on the {place}: {k:.2}, light {}", t.light);
                }
            }
            let row = over(p.hover, group);
            assert!(contrast(p.text, row) >= 4.5, "a row under the pointer, light {}", t.light);
            for tint in [p.accent_tint, p.accent_tint_hover] {
                let c = if tint == p.accent_tint { p.accent_text } else { p.text };
                assert!(contrast(c, over(tint, p.body)) >= 4.5, "accent button, light {}", t.light);
            }
            for fill in [p.button, p.button_hover] {
                assert!(contrast(p.text, over(fill, group)) >= 4.5, "small button, light {}", t.light);
            }
            assert!(contrast(p.text, over(p.chosen, group)) >= 4.5, "USB | Wi-Fi, light {}", t.light);
            assert!(contrast(p.on_accent, p.accent) >= 4.5, "step number, light {}", t.light);
            assert!(contrast(p.warn_text, p.body) >= 4.5, "what is left to do, light {}", t.light);
            assert!(contrast(p.text_soft, over(p.good_tint, p.body)) >= 4.5, "ready banner, light {}", t.light);
            assert!(contrast(p.tab_mark, p.tab) >= 4.5, "chevron, light {}", t.light);
        }
    }

    #[test]
    fn picks_by_mode() {
        assert!(of(true).light);
        assert!(!of(false).light);
    }
}
