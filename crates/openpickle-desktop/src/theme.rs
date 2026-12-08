//! Colors and sizes of the chat screen, read off the Figma frames (440 pt wide, dark).
//!
//! Follows the OS light/dark appearance via [`attach_window_appearance`]: in dark mode the
//! original Figma constants are used verbatim; in light mode [`color`] and [`alpha`] map the
//! semantic palette constants and translucent overlays onto [`ThemePalette::default_light`].

use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{Hsla, Pixels, Rgba, Window, WindowAppearance, px, rgb, rgba};

pub const PAGE: u32 = 0x101113;
pub const SURFACE: u32 = 0x25272d;
pub const SURFACE_INSET: u32 = 0x1b1d21;
pub const CHROME: u32 = 0x131414;
pub const CHROME_SELECTED: u32 = 0x353536;
pub const HAIRLINE: u32 = 0x38393b;
pub const TEXT: u32 = 0xf4f5f7;
pub const TEXT_MUTED: u32 = 0xaeb1b9;
pub const TEXT_FAINT: u32 = 0x9195a1;
pub const PLACEHOLDER: u32 = 0x545457;
pub const LINK: u32 = 0x82a8f8;
pub const MINE: u32 = 0x9de68d;
pub const ON_MINE: u32 = 0x000000;
pub const DANGER: u32 = 0xff6b6b;
/// The End call control of a phone call.
pub const CALL_END: u32 = 0xf96e6e;
/// The square behind the icon of a phone card.
pub const TILE: u32 = 0x2f3137;
/// Cards on the page, and sheets that rise over it.
pub const CARD: u32 = 0x1b1d22;
pub const SHEET: u32 = 0x33363f;

/// Additional literal accents used in a couple of views so light mode remaps them cleanly
/// while leaving the default Figma dark palette pixel-identical.
const EXPLORE_SUBTLE_TEXT: u32 = 0xc9cdd6;
const INVITE_BADGE_SURFACE: u32 = 0x363a43;
const TASK_RUNNING_ACCENT: u32 = 0x5799f5;
const TICKET_HALF_ACCENT: u32 = 0xc547ef;

/// The system font; Hangul falls back to the system's Korean face.
#[cfg(target_os = "windows")]
pub const FONT: &str = "Segoe UI";
#[cfg(not(target_os = "windows"))]
pub const FONT: &str = ".SystemUIFont";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemePalette {
    pub page: u32,
    pub surface: u32,
    pub surface_inset: u32,
    pub chrome: u32,
    pub chrome_selected: u32,
    pub hairline: u32,
    pub text: u32,
    pub text_muted: u32,
    pub text_faint: u32,
    pub placeholder: u32,
    pub link: u32,
    pub secondary_accent: u32,
    pub mine: u32,
    pub danger: u32,
    pub call_end: u32,
    pub tile: u32,
    pub card: u32,
    pub sheet: u32,
    pub overlay_fg: u32,
    pub light_mode: bool,
}

/// Built-in light palette used when the OS requests light mode.
const DEFAULT_LIGHT: ThemePalette = ThemePalette {
    page: 0xf4f5f7,
    surface: 0xe6e8ee,
    surface_inset: 0xdce0e8,
    chrome: 0xffffff,
    chrome_selected: 0xd8dce5,
    hairline: 0xd0d5df,
    text: 0x14161a,
    text_muted: 0x4f5563,
    text_faint: 0x686f80,
    placeholder: 0x7c8394,
    link: 0x2563eb,
    secondary_accent: 0x9333ea,
    mine: 0x8ee07b,
    danger: 0xc92a2a,
    call_end: 0xd93025,
    tile: 0xe2e6ee,
    card: 0xffffff,
    sheet: 0xffffff,
    overlay_fg: 0x000000,
    light_mode: true,
};

static SYSTEM_LIGHT: AtomicBool = AtomicBool::new(false);

impl ThemePalette {
    /// Returns the built-in light palette used when the OS requests light mode.
    pub const fn default_light() -> Self {
        DEFAULT_LIGHT
    }

    pub fn resolve_hex(&self, hex: u32) -> u32 {
        match hex {
            PAGE => self.page,
            SURFACE => self.surface,
            SURFACE_INSET => self.surface_inset,
            CHROME => self.chrome,
            CHROME_SELECTED => self.chrome_selected,
            HAIRLINE => self.hairline,
            TEXT => self.text,
            TEXT_MUTED | EXPLORE_SUBTLE_TEXT => self.text_muted,
            TEXT_FAINT => self.text_faint,
            PLACEHOLDER => self.placeholder,
            LINK | TASK_RUNNING_ACCENT => self.link,
            TICKET_HALF_ACCENT => self.secondary_accent,
            MINE => self.mine,
            DANGER => self.danger,
            CALL_END => self.call_end,
            TILE => self.tile,
            CARD => self.card,
            SHEET | INVITE_BADGE_SURFACE => self.sheet,
            0xffffff => self.overlay_fg,
            other => other,
        }
    }
}

/// Syncs the OS light/dark window appearance. Returns `true` when the light/dark mode flipped.
pub fn sync_system_appearance(appearance: WindowAppearance) -> bool {
    let light = matches!(
        appearance,
        WindowAppearance::Light | WindowAppearance::VibrantLight
    );
    SYSTEM_LIGHT.swap(light, Ordering::Relaxed) != light
}

/// Binds a window's initial OS light/dark appearance and subscribes to live OS theme changes.
pub fn attach_window_appearance(window: &Window) {
    sync_system_appearance(window.appearance());
    window
        .observe_window_appearance(|window, cx| {
            if sync_system_appearance(window.appearance()) {
                // Schedule the refresh on the next event loop turn: GPUI's Wayland backend holds
                // `client.borrow_mut()` across the XDG portal `WindowAppearance` callback, so a
                // synchronous `refresh_windows()` or `cx.defer()` re-entrantly borrows `client`.
                cx.spawn(async move |cx| {
                    cx.update(|cx| cx.refresh_windows());
                })
                .detach();
            }
        })
        .detach();
}

/// Returns `true` when the active OS appearance is light mode.
pub fn is_light_mode() -> bool {
    SYSTEM_LIGHT.load(Ordering::Relaxed)
}

fn resolve(hex: u32) -> u32 {
    if SYSTEM_LIGHT.load(Ordering::Relaxed) {
        return DEFAULT_LIGHT.resolve_hex(hex);
    }
    hex
}

pub fn color(hex: u32) -> Hsla {
    rgb(resolve(hex)).into()
}

pub fn alpha(hex: u32, alpha: f32) -> Rgba {
    rgba((resolve(hex) << 8) | (alpha.clamp(0., 1.) * 255.) as u32)
}

/// Body text: 15 pt on a 20 pt line.
pub const BODY: Pixels = px(15.);
pub const BODY_LINE: Pixels = px(20.);
/// Card labels and subtitles: 12 pt on a 16 pt line.
pub const SMALL: Pixels = px(12.);
pub const SMALL_LINE: Pixels = px(16.);
/// Header labels: 16 pt on a 22 pt line.
pub const LABEL: Pixels = px(16.);
pub const LABEL_LINE: Pixels = px(22.);

/// The design column. Wider windows keep the conversation this wide and centered.
pub const COLUMN_MAX: Pixels = px(720.);
pub const GUTTER: Pixels = px(16.);
pub const BUBBLE_RADIUS: Pixels = px(21.);
pub const CARD_RADIUS: Pixels = px(26.);
/// Corners where two bubbles of one group meet.
pub const JOINED_RADIUS: Pixels = px(6.);
/// Gap between bubbles of one group, and between groups.
pub const JOINED_GAP: Pixels = px(2.);
pub const GROUP_GAP: Pixels = px(12.);

/// Space the header and the bottom bar cover; the list scrolls underneath both.
pub const HEADER_HEIGHT: Pixels = px(132.);
pub const BOTTOM_BAR_HEIGHT: Pixels = px(146.);

#[cfg(test)]
mod tests {
    use super::*;

    fn relative_luminance(hex: u32) -> f32 {
        let linearize = |c: f32| {
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        let r = ((hex >> 16) & 0xff) as f32 / 255.0;
        let g = ((hex >> 8) & 0xff) as f32 / 255.0;
        let b = (hex & 0xff) as f32 / 255.0;
        0.2126 * linearize(r) + 0.7152 * linearize(g) + 0.0722 * linearize(b)
    }

    fn contrast_ratio(a: u32, b: u32) -> f32 {
        let l1 = relative_luminance(a);
        let l2 = relative_luminance(b);
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn default_light_palette_has_accessible_contrast_and_surface_separation() {
        let p = ThemePalette::default_light();
        assert!(p.light_mode);
        assert_ne!(p.surface, p.page);
        assert_ne!(p.card, p.page);
        assert_ne!(p.surface, p.card);
        assert_ne!(p.chrome, p.page);
        assert!(contrast_ratio(p.text, p.page) >= 12.0);
        assert!(contrast_ratio(p.text_muted, p.page) >= 5.0);
        assert!(contrast_ratio(p.text_faint, p.page) >= 4.0);
        assert!(contrast_ratio(p.link, p.page) >= 4.5);
        assert!(contrast_ratio(p.danger, p.page) >= 4.5);
        assert!(contrast_ratio(p.danger, p.card) >= 4.5);
        assert!(contrast_ratio(p.call_end, p.chrome) >= 4.5);
        assert!(relative_luminance(p.mine) >= 0.36);
        assert_eq!(p.resolve_hex(0xffffff), 0x000000);
        assert_eq!(p.resolve_hex(0x000000), 0x000000);
        assert_eq!(p.resolve_hex(TASK_RUNNING_ACCENT), p.link);
        assert_eq!(p.resolve_hex(TICKET_HALF_ACCENT), p.secondary_accent);
    }
}
