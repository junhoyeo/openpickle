//! Colors and sizes of the chat screen, read off the Figma frames (440 pt wide, dark).
//!
//! On Linux, read the active Omarchy theme under `$XDG_STATE_HOME/omarchy/current/theme/`,
//! falling back to `$XDG_CONFIG_HOME/omarchy/current/theme/`. Read `colors.toml` (including
//! `omarchy-theme-color` aliases and `light.mode`) and apply optional `openpickle.toml`
//! overrides generated from `~/.config/omarchy/themed/openpickle.toml.tpl`.
//! Otherwise, follow the OS light/dark appearance via [`attach_window_appearance`].

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::SystemTime,
};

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

/// Additional literal accents used in a couple of views so light & Omarchy themes remap cleanly
/// while leaving the default Figma dark palette pixel-identical.
const EXPLORE_SUBTLE_TEXT: u32 = 0xc9cdd6;
const INVITE_BADGE_SURFACE: u32 = 0x363a43;
const TASK_RUNNING_ACCENT: u32 = 0x5799f5;
const TICKET_HALF_ACCENT: u32 = 0xc547ef;

/// The system font; Hangul falls back to the system's Korean face.
#[cfg(target_os = "windows")]
pub const FONT: &str = "Segoe UI";
#[cfg(target_os = "macos")]
pub const FONT: &str = ".SystemUIFont";
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub const FONT: &str = "sans-serif";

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

/// Backward-compatible alias for [`ThemePalette`].
pub type OmarchyPalette = ThemePalette;

/// Built-in light palette used when the OS requests light mode and no Omarchy theme is active.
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

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl FileStamp {
    fn of(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        #[cfg(unix)]
        let (dev, ino) = {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino())
        };
        Some(Self {
            path: path.to_path_buf(),
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            dev,
            #[cfg(unix)]
            ino,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ThemeFingerprint {
    colors: Option<FileStamp>,
    override_file: Option<FileStamp>,
    light_mode_marker: bool,
    generation: Option<FileStamp>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OmarchyState {
    fingerprint: ThemeFingerprint,
    palette: ThemePalette,
}

static OMARCHY: RwLock<Option<OmarchyState>> = RwLock::new(None);
static SYSTEM_LIGHT: AtomicBool = AtomicBool::new(false);

fn parse_kv_toml(content: &str) -> HashMap<String, String> {
    let mut raw_values = HashMap::<String, String>::new();
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('[') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        let value = strip_toml_comment(value.trim()).trim();
        let unquoted = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
            .unwrap_or(value);
        raw_values.insert(key, unquoted.trim().to_owned());
    }
    raw_values
}

impl ThemePalette {
    /// Returns the built-in light palette used on non-Omarchy systems in light mode.
    pub const fn default_light() -> Self {
        DEFAULT_LIGHT
    }

    /// Parses an Omarchy `colors.toml` string into a [`ThemePalette`].
    pub fn parse_toml(content: &str) -> Option<Self> {
        Self::parse_toml_in(content, None)
    }

    /// Parses an Omarchy `colors.toml` string with optional sibling directory context (for legacy
    /// `light.mode` marker files, matching `basecamp/omarchy/bin/omarchy-theme-color`).
    pub fn parse_toml_in(content: &str, theme_dir: Option<&Path>) -> Option<Self> {
        let raw_values = parse_kv_toml(content);
        let hex = |keys: &[&str]| {
            keys.iter()
                .find_map(|k| raw_values.get(*k).and_then(|v| parse_hex_color(v)))
        };

        // Canonical keys -> legacy short aliases -> ANSI colorN fallbacks (mirrors omarchy-theme-color).
        let background = hex(&["background", "bg", "color0"])?;
        let foreground = hex(&["foreground", "fg", "color7"])?;

        // Mode precedence: `mode` -> legacy `theme_type` -> sibling `light.mode` file -> luminance.
        let mode_str = raw_values
            .get("mode")
            .or_else(|| raw_values.get("theme_type"))
            .map(|s| s.to_ascii_lowercase());
        let has_light_marker = theme_dir.is_some_and(|dir| dir.join("light.mode").is_file());
        let light_mode = match mode_str.as_deref() {
            Some("light") => true,
            Some("dark") => false,
            _ if has_light_marker => true,
            _ => is_light_background(background),
        };

        let dark_bg = hex(&["dark_background", "dark_bg"]);
        let darker_bg = hex(&["darker_background", "darker_bg"]);
        let lighter_bg = hex(&["lighter_background", "lighter_bg"]);
        let selection = hex(&["selection", "selection_background"]);
        let muted = hex(&["muted", "color8"]);
        let dark_fg = hex(&["dark_foreground", "dark_fg", "color8"]);
        let light_fg = hex(&["light_foreground", "light_fg"]);
        let accent = hex(&["accent"]);
        let blue = hex(&["blue", "color4"]);
        let cyan = hex(&["cyan", "color6"]);
        let green = hex(&["green", "color2"]);
        let red = hex(&["red", "color1"]);
        let orange = hex(&["orange", "yellow", "color3"]);
        let magenta = hex(&["magenta", "purple", "color5"]);

        let page = background;
        let page_lum = relative_luminance(page);
        let text = ensure_contrast(
            foreground,
            page,
            if light_mode { 0x000000 } else { 0xffffff },
            6.5,
        );

        let (
            surface,
            surface_inset,
            chrome,
            chrome_selected,
            hairline,
            text_muted,
            text_faint,
            placeholder,
            tile,
            card,
            sheet,
            overlay_fg,
        ) = if light_mode {
            let is_near_white_page = page_lum >= 0.96;
            let surface = if is_near_white_page {
                darker_bg
                    .filter(|&c| contrast_ratio(c, page) >= 1.12)
                    .unwrap_or_else(|| blend(page, text, 0.08))
            } else {
                dark_bg
                    .filter(|&c| contrast_ratio(c, page) >= 1.05)
                    .unwrap_or_else(|| blend(page, text, 0.06))
            };
            let surface_inset = darker_bg
                .filter(|&c| contrast_ratio(c, surface) >= 1.04)
                .unwrap_or_else(|| blend(surface, text, 0.05));
            // On tinted light pages (Latte, Flexoki, Rose Pine, Lupine) floating pills and cards
            // elevate toward white; on a pure white page they step slightly darker to stay distinct
            // from both the pure white page and the slightly deeper `surface` tiles.
            // Omarchy's built-in light themes set `lighter_background` darker than `background`
            // (e.g. `#dce0e8` or `#c0c0c0`), so only use it when truly lighter.
            let elevated_lighter = lighter_bg.filter(|&c| relative_luminance(c) > page_lum + 0.015);
            let near_white_card = dark_bg
                .filter(|&c| c != surface && contrast_ratio(c, page) >= 1.05)
                .unwrap_or_else(|| blend(page, text, 0.04));
            let chrome = if is_near_white_page {
                near_white_card
            } else {
                elevated_lighter.unwrap_or_else(|| blend(page, 0xffffff, 0.85))
            };
            let chrome_selected = selection
                .filter(|&c| contrast_ratio(c, chrome) >= 1.12)
                .unwrap_or_else(|| blend(chrome, text, 0.12));
            let card = if is_near_white_page {
                near_white_card
            } else {
                elevated_lighter.unwrap_or_else(|| blend(page, 0xffffff, 0.72))
            };
            let sheet = if is_near_white_page {
                0xffffff
            } else {
                elevated_lighter.unwrap_or_else(|| blend(page, 0xffffff, 0.90))
            };
            let tile = darker_bg
                .filter(|&c| contrast_ratio(c, page) >= 1.08)
                .unwrap_or_else(|| blend(page, text, 0.10));
            let raw_hairline = blend(page, muted.unwrap_or(text), 0.30);
            let hairline = ensure_contrast(raw_hairline, chrome, text, 1.18);

            let raw_muted = light_fg
                .filter(|&c| c != foreground && contrast_ratio(c, foreground) >= 1.12)
                .unwrap_or_else(|| blend(text, page, 0.32));
            let text_muted = ensure_contrast_pair(raw_muted, page, surface, text, 4.5);

            let raw_faint = dark_fg.or(muted).unwrap_or_else(|| blend(text, page, 0.48));
            let text_faint = ensure_contrast_pair(raw_faint, page, surface, text, 3.2);

            let placeholder = ensure_contrast(blend(text, chrome, 0.56), chrome, text, 2.8);
            (
                surface,
                surface_inset,
                chrome,
                chrome_selected,
                hairline,
                text_muted,
                text_faint,
                placeholder,
                tile,
                card,
                sheet,
                0x000000,
            )
        } else {
            // Some dark themes (e.g. Solitude, Last Horizon) set `lighter_background == background`.
            let surface = lighter_bg
                .filter(|&c| {
                    relative_luminance(c) > page_lum + 0.006 && contrast_ratio(c, page) >= 1.10
                })
                .unwrap_or_else(|| blend(page, text, 0.10));
            let surface_inset = darker_bg
                .filter(|&c| contrast_ratio(c, surface) >= 1.08)
                .unwrap_or_else(|| blend(page, text, 0.04));
            let chrome = dark_bg
                .filter(|&c| contrast_ratio(c, page) >= 1.02)
                .unwrap_or_else(|| blend(page, 0x000000, 0.16));
            let chrome_selected = selection
                .filter(|&c| contrast_ratio(c, chrome) >= 1.15)
                .unwrap_or_else(|| blend(surface, text, 0.14));
            let card = blend(page, surface, 0.60);
            let sheet = blend(surface, text, 0.10);
            let tile = blend(surface, text, 0.06);
            let raw_hairline = blend(page, muted.unwrap_or(text), 0.42);
            let hairline = ensure_contrast(raw_hairline, chrome, text, 1.25);

            let raw_muted = light_fg
                .filter(|&c| relative_luminance(c) < relative_luminance(text))
                .unwrap_or_else(|| blend(text, page, 0.26));
            let text_muted = ensure_contrast_pair(raw_muted, page, surface, text, 4.5);

            let raw_faint = dark_fg.or(muted).unwrap_or_else(|| blend(text, page, 0.42));
            let text_faint = ensure_contrast_pair(raw_faint, page, surface, text, 3.2);

            let placeholder = ensure_contrast(blend(text, chrome, 0.56), chrome, text, 2.8);
            (
                surface,
                surface_inset,
                chrome,
                chrome_selected,
                hairline,
                text_muted,
                text_faint,
                placeholder,
                tile,
                card,
                sheet,
                0xffffff,
            )
        };

        let raw_link = accent.or(blue).or(cyan).unwrap_or(LINK);
        let link = ensure_contrast_pair(raw_link, page, surface, text, 4.0);
        let raw_secondary = magenta.or(accent).unwrap_or(TICKET_HALF_ACCENT);
        let secondary_accent = ensure_contrast_pair(raw_secondary, page, surface, text, 3.8);
        let raw_mine = green.or(accent).unwrap_or(MINE);
        // Outgoing chat bubbles draw black (`ON_MINE`) text; ensure >= 4.5:1 contrast.
        let mine = ensure_dark_text_contrast(raw_mine);
        let raw_danger = red.unwrap_or(DANGER);
        let danger = ensure_contrast_pair(
            ensure_contrast(raw_danger, page, text, 4.5),
            surface,
            card,
            text,
            4.5,
        );
        let raw_call_end = red.or(orange).unwrap_or(CALL_END);
        let call_end = ensure_contrast_pair(raw_call_end, chrome, page, text, 4.5);

        Some(Self {
            page,
            surface,
            surface_inset,
            chrome,
            chrome_selected,
            hairline,
            text,
            text_muted,
            text_faint,
            placeholder,
            link,
            secondary_accent,
            mine,
            danger,
            call_end,
            tile,
            card,
            sheet,
            overlay_fg,
            light_mode,
        })
    }

    /// Applies explicit semantic overrides from an `openpickle.toml` file (e.g. generated by
    /// Omarchy from `~/.config/omarchy/themed/openpickle.toml.tpl` or placed inside a theme dir).
    pub fn apply_override_toml(&mut self, content: &str) -> bool {
        let raw = parse_kv_toml(content);
        let hex = |key: &str| raw.get(key).and_then(|v| parse_hex_color(v));
        let mut applied = false;

        if let Some(mode) = raw
            .get("mode")
            .or_else(|| raw.get("theme_type"))
            .map(|s| s.to_ascii_lowercase())
        {
            match mode.as_str() {
                "light" => {
                    self.light_mode = true;
                    self.overlay_fg = 0x000000;
                    applied = true;
                }
                "dark" => {
                    self.light_mode = false;
                    self.overlay_fg = 0xffffff;
                    applied = true;
                }
                _ => {}
            }
        }
        macro_rules! set_hex {
            ($field:ident, $key:literal) => {
                if let Some(val) = hex($key) {
                    self.$field = val;
                    applied = true;
                }
            };
        }
        set_hex!(page, "page");
        set_hex!(surface, "surface");
        set_hex!(surface_inset, "surface_inset");
        set_hex!(chrome, "chrome");
        set_hex!(chrome_selected, "chrome_selected");
        set_hex!(hairline, "hairline");
        set_hex!(text, "text");
        set_hex!(text_muted, "text_muted");
        set_hex!(text_faint, "text_faint");
        set_hex!(placeholder, "placeholder");
        set_hex!(link, "link");
        set_hex!(secondary_accent, "secondary_accent");
        set_hex!(mine, "mine");
        set_hex!(danger, "danger");
        set_hex!(call_end, "call_end");
        set_hex!(tile, "tile");
        set_hex!(card, "card");
        set_hex!(sheet, "sheet");
        set_hex!(overlay_fg, "overlay_fg");
        applied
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

fn strip_toml_comment(value: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    for (idx, ch) in value.char_indices() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if !in_single && !in_double => return &value[..idx],
            _ => {}
        }
    }
    value
}

fn parse_hex_color(raw: &str) -> Option<u32> {
    let hex = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

fn split_rgb(hex: u32) -> (f32, f32, f32) {
    (
        ((hex >> 16) & 0xff) as f32 / 255.0,
        ((hex >> 8) & 0xff) as f32 / 255.0,
        (hex & 0xff) as f32 / 255.0,
    )
}

fn join_rgb(r: f32, g: f32, b: f32) -> u32 {
    let r = (r.clamp(0.0, 1.0) * 255.0).round() as u32;
    let g = (g.clamp(0.0, 1.0) * 255.0).round() as u32;
    let b = (b.clamp(0.0, 1.0) * 255.0).round() as u32;
    (r << 16) | (g << 8) | b
}

fn blend(base: u32, target: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let (r1, g1, b1) = split_rgb(base);
    let (r2, g2, b2) = split_rgb(target);
    join_rgb(r1 + (r2 - r1) * t, g1 + (g2 - g1) * t, b1 + (b2 - b1) * t)
}

fn is_light_background(hex: u32) -> bool {
    let r = (hex >> 16) & 0xff;
    let g = (hex >> 8) & 0xff;
    let b = hex & 0xff;
    // Matches `omarchy-theme-color` (`r + g + b > 382`) alongside perceptual luminance.
    (r + g + b) > 382 || relative_luminance(hex) > 0.45
}

fn relative_luminance(hex: u32) -> f32 {
    let linearize = |c: f32| {
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let (r, g, b) = split_rgb(hex);
    0.2126 * linearize(r) + 0.7152 * linearize(g) + 0.0722 * linearize(b)
}

fn contrast_ratio(a: u32, b: u32) -> f32 {
    let l1 = relative_luminance(a);
    let l2 = relative_luminance(b);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

fn ensure_contrast(color: u32, bg: u32, target: u32, min_ratio: f32) -> u32 {
    if contrast_ratio(color, bg) >= min_ratio {
        return color;
    }
    let mut current = color;
    for step in 1..=20 {
        let candidate = blend(color, target, step as f32 * 0.05);
        current = candidate;
        if contrast_ratio(candidate, bg) >= min_ratio {
            break;
        }
    }
    current
}

fn ensure_contrast_pair(color: u32, bg1: u32, bg2: u32, target: u32, min_ratio: f32) -> u32 {
    let c = ensure_contrast(color, bg1, target, min_ratio);
    ensure_contrast(c, bg2, target, min_ratio)
}

fn ensure_dark_text_contrast(hex: u32) -> u32 {
    if relative_luminance(hex) >= 0.36 {
        return hex;
    }
    let mut current = hex;
    for step in 1..=16 {
        let candidate = blend(hex, 0xffffff, step as f32 * 0.05);
        current = candidate;
        if relative_luminance(candidate) >= 0.38 {
            break;
        }
    }
    current
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OmarchyPaths {
    colors: PathBuf,
    override_file: PathBuf,
    theme_dir: PathBuf,
    generation: PathBuf,
}

fn omarchy_base_dirs() -> (Option<PathBuf>, Option<PathBuf>) {
    #[cfg(target_os = "linux")]
    {
        (
            dirs::state_dir().or_else(|| dirs::home_dir().map(|h| h.join(".local/state"))),
            dirs::config_dir(),
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        (None, None)
    }
}

fn omarchy_paths_from(state_dir: Option<&Path>, config_dir: Option<&Path>) -> Option<OmarchyPaths> {
    for base in [state_dir, config_dir].into_iter().flatten() {
        let current_dir = base.join("omarchy/current");
        let theme_dir = current_dir.join("theme");
        let colors = theme_dir.join("colors.toml");
        if colors.is_file() {
            return Some(OmarchyPaths {
                colors,
                override_file: theme_dir.join("openpickle.toml"),
                theme_dir,
                generation: current_dir.join("theme.generation"),
            });
        }
    }
    None
}

fn is_omarchy_swapping_in(state_dir: Option<&Path>, config_dir: Option<&Path>) -> bool {
    [state_dir, config_dir].into_iter().flatten().any(|base| {
        base.join("omarchy/current/next-theme/colors.toml")
            .is_file()
    })
}

/// Resolves the active Omarchy `colors.toml` path, if any.
pub fn omarchy_colors_path() -> Option<PathBuf> {
    let (state_dir, config_dir) = omarchy_base_dirs();
    omarchy_paths_from(state_dir.as_deref(), config_dir.as_deref()).map(|p| p.colors)
}

fn load_palette_from_paths(paths: &OmarchyPaths) -> Option<ThemePalette> {
    let colors = fs::read_to_string(&paths.colors).ok()?;
    let mut palette = ThemePalette::parse_toml_in(&colors, Some(&paths.theme_dir))?;
    if let Ok(overrides) = fs::read_to_string(&paths.override_file) {
        palette.apply_override_toml(&overrides);
    }
    Some(palette)
}

/// Reloads the Omarchy palette from disk if its metadata changed. Returns `true` when the active
/// palette changed so callers can repaint open windows.
pub fn reload_omarchy() -> bool {
    let (state_dir, config_dir) = omarchy_base_dirs();
    let paths = omarchy_paths_from(state_dir.as_deref(), config_dir.as_deref());
    let Some(paths) = paths else {
        // `omarchy-theme-set` swaps themes by `rm -rf current/theme && mv current/next-theme
        // current/theme`. If we wake right inside that window, keep the previous theme instead of
        // flashing back to the default palette.
        if is_omarchy_swapping_in(state_dir.as_deref(), config_dir.as_deref()) {
            return false;
        }
        let Ok(mut guard) = OMARCHY.write() else {
            return false;
        };
        if guard.is_none() {
            return false;
        }
        *guard = None;
        return true;
    };

    let fingerprint = ThemeFingerprint {
        colors: FileStamp::of(&paths.colors),
        override_file: FileStamp::of(&paths.override_file),
        light_mode_marker: paths.theme_dir.join("light.mode").is_file(),
        generation: FileStamp::of(&paths.generation),
    };

    if let Ok(guard) = OMARCHY.read()
        && guard.as_ref().map(|s| &s.fingerprint) == Some(&fingerprint)
    {
        return false;
    }

    let next = load_palette_from_paths(&paths).map(|palette| OmarchyState {
        fingerprint,
        palette,
    });

    let Ok(mut guard) = OMARCHY.write() else {
        return false;
    };
    let palette_changed = guard.as_ref().map(|s| &s.palette) != next.as_ref().map(|s| &s.palette);
    *guard = next;
    palette_changed
}

/// Syncs the OS light/dark window appearance. Returns `true` when the effective theme changed
/// (i.e. no Omarchy palette override is active and the light/dark mode flipped).
pub fn sync_system_appearance(appearance: WindowAppearance) -> bool {
    let light = matches!(
        appearance,
        WindowAppearance::Light | WindowAppearance::VibrantLight
    );
    let prev = SYSTEM_LIGHT.swap(light, Ordering::Relaxed);
    prev != light && !is_omarchy_active()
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

/// Spawns an event-driven Linux `inotify` watcher for Omarchy theme directory swaps so open
/// windows repaint immediately on `omarchy theme set` with zero idle disk reads.
#[cfg(target_os = "linux")]
pub fn spawn_theme_watcher(cx: &gpui::App) {
    use futures::StreamExt;

    let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
    std::thread::Builder::new()
        .name("openpickle-theme-watch".into())
        .spawn(move || linux_inotify_watch_loop(tx))
        .ok();

    cx.spawn(async move |cx| {
        while rx.next().await.is_some() {
            let changed = cx
                .background_executor()
                .spawn(async { reload_omarchy() })
                .await;
            if changed {
                cx.update(|cx| cx.refresh_windows());
            }
        }
    })
    .detach();
}

#[cfg(target_os = "linux")]
struct LinuxThemeWatch {
    child_dir: Option<&'static [u8]>,
    files: &'static [&'static [u8]],
}

#[cfg(target_os = "linux")]
struct LinuxThemeWatcher {
    fd: std::os::fd::OwnedFd,
    bases: [Option<PathBuf>; 2],
    watches: HashMap<i32, Vec<LinuxThemeWatch>>,
}

#[cfg(target_os = "linux")]
impl LinuxThemeWatcher {
    fn new(state_dir: Option<PathBuf>, config_dir: Option<PathBuf>) -> std::io::Result<Self> {
        use std::os::fd::FromRawFd;

        // SAFETY: inotify_init1 with standard flags returns a new fd or -1.
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut watcher = Self {
            // SAFETY: fd is newly opened and owned by the watcher.
            fd: unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) },
            bases: [state_dir, config_dir],
            watches: HashMap::new(),
        };
        watcher.sync_watches();
        Ok(watcher)
    }

    fn sync_watches(&mut self) {
        use std::{ffi::CString, os::fd::AsRawFd, os::unix::ffi::OsStrExt};

        let mask = libc::IN_ONLYDIR
            | libc::IN_MOVED_TO
            | libc::IN_MOVED_FROM
            | libc::IN_CREATE
            | libc::IN_CLOSE_WRITE
            | libc::IN_DELETE
            | libc::IN_DELETE_SELF
            | libc::IN_MOVE_SELF
            | libc::IN_ATTRIB;
        type WatchTarget = (
            &'static str,
            Option<&'static [u8]>,
            &'static [&'static [u8]],
        );
        let targets: [WatchTarget; 4] = [
            ("", Some(b"omarchy"), &[]),
            ("omarchy", Some(b"current"), &[]),
            (
                "omarchy/current",
                Some(b"theme"),
                &[b"theme.generation", b"next-theme"],
            ),
            (
                "omarchy/current/theme",
                None,
                &[b"colors.toml", b"openpickle.toml", b"light.mode"],
            ),
        ];
        let fd = self.fd.as_raw_fd();
        let mut next = HashMap::<i32, Vec<LinuxThemeWatch>>::new();
        for base in self.bases.iter().flatten() {
            for (rel, child_dir, files) in targets {
                let dir = base.join(rel);
                let Ok(path) = CString::new(dir.as_os_str().as_bytes()) else {
                    continue;
                };
                // SAFETY: fd is owned by self and path is NUL-terminated. Adding the same inode
                // returns its existing descriptor; a replacement directory gets a new one.
                let wd = unsafe { libc::inotify_add_watch(fd, path.as_ptr(), mask) };
                if wd >= 0 {
                    next.entry(wd)
                        .or_default()
                        .push(LinuxThemeWatch { child_dir, files });
                }
            }
        }
        for wd in self.watches.keys().filter(|wd| !next.contains_key(*wd)) {
            // SAFETY: wd was previously assigned by this fd and is no longer needed.
            unsafe { libc::inotify_rm_watch(fd, *wd) };
        }
        self.watches = next;
    }

    fn wait_for_change(&mut self, timeout_ms: i32) -> std::io::Result<bool> {
        use std::{io, os::fd::AsRawFd};

        let fd = self.fd.as_raw_fd();
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            // SAFETY: pfd points to a single valid pollfd.
            let ready = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
            if ready == 0 {
                return Ok(false);
            }
            if ready > 0 {
                if (pfd.revents & libc::POLLIN) == 0 {
                    return Err(io::Error::other("inotify descriptor is not readable"));
                }
                break;
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }

        let mut buf = [0u8; 4096];
        let mut changed = false;
        let mut sync = false;
        loop {
            // SAFETY: reading from the owned nonblocking fd into a valid buffer.
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n < 0 {
                let err = io::Error::last_os_error();
                match err.kind() {
                    io::ErrorKind::WouldBlock => break,
                    io::ErrorKind::Interrupted => continue,
                    _ => return Err(err),
                }
            }
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }

            let mut pending = &buf[..n as usize];
            let header_size = size_of::<libc::inotify_event>();
            while pending.len() >= header_size {
                // SAFETY: pending has a complete header but need not be aligned.
                let event = unsafe {
                    pending
                        .as_ptr()
                        .cast::<libc::inotify_event>()
                        .read_unaligned()
                };
                let (name, rest) = pending[header_size..].split_at(event.len as usize);
                pending = rest;

                // Removing a stale watch queues IN_IGNORED. It is not a filesystem change.
                if (event.mask & libc::IN_IGNORED) != 0 {
                    continue;
                }
                if (event.mask & libc::IN_Q_OVERFLOW) != 0 {
                    sync = true;
                    changed = true;
                    continue;
                }
                let Some(watches) = self.watches.get(&event.wd) else {
                    continue;
                };
                let name = name.split(|&byte| byte == 0).next().unwrap_or_default();
                if (event.mask & (libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_UNMOUNT))
                    != 0
                    || watches.iter().any(|watch| watch.child_dir == Some(name))
                {
                    sync = true;
                    changed = true;
                } else if watches.iter().any(|watch| watch.files.contains(&name)) {
                    changed = true;
                }
            }
        }
        if sync {
            self.sync_watches();
        }
        Ok(changed)
    }
}

#[cfg(target_os = "linux")]
fn linux_inotify_watch_loop(tx: futures::channel::mpsc::UnboundedSender<()>) {
    let (state_dir, config_dir) = omarchy_base_dirs();
    let Ok(mut watcher) = LinuxThemeWatcher::new(state_dir, config_dir) else {
        return;
    };
    if watcher.watches.is_empty() || tx.unbounded_send(()).is_err() {
        return;
    }
    while let Ok(changed) = watcher.wait_for_change(-1) {
        if changed && tx.unbounded_send(()).is_err() {
            break;
        }
    }
}

/// Returns `true` when an Omarchy palette override is active.
pub fn is_omarchy_active() -> bool {
    OMARCHY.read().ok().is_some_and(|guard| guard.is_some())
}

/// Returns `true` when the active theme (Omarchy or OS system appearance) is light mode.
pub fn is_light_mode() -> bool {
    if let Ok(guard) = OMARCHY.read()
        && let Some(state) = guard.as_ref()
    {
        return state.palette.light_mode;
    }
    SYSTEM_LIGHT.load(Ordering::Relaxed)
}

fn resolve(hex: u32) -> u32 {
    if let Ok(guard) = OMARCHY.read()
        && let Some(state) = guard.as_ref()
    {
        return state.palette.resolve_hex(hex);
    }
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

    const TOKYO_NIGHT: &str = r##"
# Omarchy Tokyo Night
mode = "dark"
accent = "#7aa2f7"
selection = "#33467c"
muted = "#565f89"
background = "#1a1b26"
dark_background = "#16161e"
darker_background = "#13131a"
lighter_background = "#24283b"
foreground = "#c0caf5"
dark_foreground = "#a9b1d6"
green = "#9ece6a"
red = "#f7768e"
"##;

    const CATPPUCCIN_LATTE: &str = r##"
mode = "light"
accent = "#1e66f5"
selection = "#ccd0da"
muted = "#9ca0b0"
background = "#eff1f5"
dark_background = "#e6e9ef"
darker_background = "#dce0e8"
lighter_background = "#ffffff"
foreground = "#4c4f69"
light_foreground = "#5c5f77"
green = "#40a02b"
red = "#d20f39"
"##;

    const OMARCHY_CATPPUCCIN_LATTE: &str = r##"
mode = "light"
accent = "#1e66f5"
selection = "#ccd0da"
muted = "#acb0be"
background = "#eff1f5"
dark_background = "#e3e4e8"
darker_background = "#d7d8dc"
lighter_background = "#dce0e8"
foreground = "#4c4f69"
dark_foreground = "#9ca0b0"
light_foreground = "#5c5f77"
bright_foreground = "#4c4f69"
red = "#d20f39"
green = "#40a02b"
blue = "#1e66f5"
magenta = "#ea76cb"
"##;

    const OMARCHY_WHITE: &str = r##"
mode = "light"
accent = "#6e6e6e"
selection = "#c0c0c0"
muted = "#808080"
background = "#ffffff"
dark_background = "#f5f5f5"
darker_background = "#e8e8e8"
lighter_background = "#c0c0c0"
foreground = "#000000"
dark_foreground = "#c0c0c0"
light_foreground = "#000000"
bright_foreground = "#000000"
red = "#2a2a2a"
green = "#3a3a3a"
blue = "#1a1a1a"
magenta = "#2e2e2e"
"##;

    const OMARCHY_EVERFOREST: &str = r##"
mode = "dark"
accent = "#7fbbb3"
selection = "#3d484d"
muted = "#475258"
background = "#2d353b"
dark_background = "#21272c"
darker_background = "#181d20"
lighter_background = "#343f44"
foreground = "#d3c6aa"
dark_foreground = "#4f585e"
light_foreground = "#9da9a0"
bright_foreground = "#d3c6aa"
red = "#e67e80"
green = "#a7c080"
blue = "#7fbbb3"
magenta = "#d699b6"
"##;

    const OMARCHY_SOLITUDE: &str = r##"
mode = "dark"
accent = "#798186"
selection = "#343d41"
muted = "#4b4e55"
background = "#101315"
dark_background = "#0c0e10"
darker_background = "#080a0b"
lighter_background = "#101315"
foreground = "#cacccc"
dark_foreground = "#4b4e55"
light_foreground = "#cbc2be"
bright_foreground = "#a5aeb4"
red = "#565d60"
green = "#9fa5a9"
blue = "#798186"
magenta = "#aeaeae"
"##;

    const OMARCHY_FLEXOKI_LIGHT: &str = r##"
mode = "light"
accent = "#205EA6"
selection = "#CECDC3"
muted = "#B7B5AC"
background = "#FFFCF0"
dark_background = "#f2efe4"
darker_background = "#e5e2d8"
lighter_background = "#E6E4D9"
foreground = "#100F0F"
dark_foreground = "#878580"
light_foreground = "#403E3C"
bright_foreground = "#100F0F"
red = "#D14D41"
green = "#879A39"
blue = "#205EA6"
magenta = "#CE5D97"
"##;

    #[test]
    fn parses_dark_omarchy_theme() {
        let palette = ThemePalette::parse_toml(TOKYO_NIGHT).expect("tokyo night");
        assert!(!palette.light_mode);
        assert_eq!(palette.resolve_hex(PAGE), 0x1a1b26);
        assert_eq!(palette.resolve_hex(CHROME), 0x16161e);
        assert_eq!(palette.resolve_hex(SURFACE), 0x24283b);
        assert_eq!(palette.resolve_hex(TEXT), 0xc0caf5);
        assert_eq!(palette.resolve_hex(LINK), 0x7aa2f7);
        assert_eq!(palette.resolve_hex(MINE), 0x9ece6a);
        assert_eq!(palette.resolve_hex(DANGER), 0xf7768e);
        assert_eq!(palette.resolve_hex(0xffffff), 0xffffff);
        assert_eq!(palette.resolve_hex(ON_MINE), 0x000000);
    }

    #[test]
    fn parses_light_omarchy_theme_and_flips_overlay_and_contrast() {
        let palette = ThemePalette::parse_toml(CATPPUCCIN_LATTE).expect("catppuccin latte");
        assert!(palette.light_mode);
        assert_eq!(palette.resolve_hex(PAGE), 0xeff1f5);
        assert_eq!(palette.resolve_hex(TEXT), 0x4c4f69);
        assert_eq!(palette.resolve_hex(CARD), 0xffffff);
        assert_eq!(palette.resolve_hex(LINK), 0x1e66f5);
        assert_eq!(palette.resolve_hex(0xffffff), 0x000000);
        assert_eq!(palette.resolve_hex(0x000000), 0x000000);
        assert!(relative_luminance(palette.resolve_hex(MINE)) >= 0.36);
    }

    #[test]
    fn supports_legacy_short_keys_ansi_keys_theme_type_and_light_mode_file() {
        let legacy_short = r##"
theme_type = "light"
bg = "#faf4ed"
dark_bg = "#ede7e1"
fg = "#575279"
purple = "#907aa9"
"##;
        let p = ThemePalette::parse_toml(legacy_short).expect("legacy short keys");
        assert!(p.light_mode);
        assert_eq!(p.page, 0xfaf4ed);
        assert_eq!(p.surface, 0xede7e1);
        assert_eq!(p.text, 0x575279);

        let ansi_only = r##"
color0 = "#202020"
color7 = "#e6e6e6"
color1 = "#ff5555"
color2 = "#50fa7b"
color4 = "#8be9fd"
"##;
        let root =
            std::env::temp_dir().join(format!("openpickle-light-marker-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let dark_ansi = ThemePalette::parse_toml_in(ansi_only, Some(&root)).expect("ansi dark");
        assert!(!dark_ansi.light_mode);
        assert_eq!(dark_ansi.page, 0x202020);
        assert_eq!(dark_ansi.link, 0x8be9fd);

        // Dropping a `light.mode` marker beside `colors.toml` forces light mode even without `mode`.
        fs::write(root.join("light.mode"), "").unwrap();
        let light_marker =
            ThemePalette::parse_toml_in(ansi_only, Some(&root)).expect("light.mode marker");
        assert!(light_marker.light_mode);
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn applies_openpickle_toml_overrides_over_colors_toml() {
        let mut p = ThemePalette::parse_toml(OMARCHY_CATPPUCCIN_LATTE).unwrap();
        let override_toml = r##"
page = "#fdf6e3"
mine = "#b5e853"
link = "#268bd2"
"##;
        assert!(p.apply_override_toml(override_toml));
        assert_eq!(p.page, 0xfdf6e3);
        assert_eq!(p.mine, 0xb5e853);
        assert_eq!(p.link, 0x268bd2);
        // Unspecified fields keep their `colors.toml` values.
        assert_eq!(p.text, 0x4c4f69);
    }

    #[test]
    fn default_light_palette_has_accessible_contrast() {
        let p = ThemePalette::default_light();
        assert!(p.light_mode);
        assert_ne!(p.surface, p.page);
        assert_ne!(p.card, p.page);
        assert_ne!(p.chrome, p.page);
        assert!(contrast_ratio(p.text, p.page) >= 12.0);
        assert!(contrast_ratio(p.text_muted, p.page) >= 5.0);
        assert!(contrast_ratio(p.text_faint, p.page) >= 4.0);
        assert!(contrast_ratio(p.link, p.page) >= 4.5);
        assert!(contrast_ratio(p.danger, p.page) >= 4.5);
        assert!(relative_luminance(p.mine) >= 0.36);
        assert_eq!(p.resolve_hex(0xffffff), 0x000000);
        assert_eq!(p.resolve_hex(TASK_RUNNING_ACCENT), p.link);
        assert_eq!(p.resolve_hex(TICKET_HALF_ACCENT), p.secondary_accent);
    }

    #[test]
    fn real_omarchy_themes_preserve_contrast_and_surface_separation() {
        for (name, toml, expect_light) in [
            ("tokyo-night", TOKYO_NIGHT, false),
            ("everforest", OMARCHY_EVERFOREST, false),
            ("solitude", OMARCHY_SOLITUDE, false),
            ("catppuccin-latte", OMARCHY_CATPPUCCIN_LATTE, true),
            ("flexoki-light", OMARCHY_FLEXOKI_LIGHT, true),
            ("white", OMARCHY_WHITE, true),
        ] {
            let p = ThemePalette::parse_toml(toml).expect(name);
            assert_eq!(p.light_mode, expect_light, "{name} light_mode");
            assert_ne!(p.surface, p.page, "{name} surface must differ from page");
            assert_ne!(p.card, p.page, "{name} card must differ from page");
            assert_ne!(p.surface, p.card, "{name} surface must differ from card");
            assert_ne!(p.chrome, p.page, "{name} chrome must differ from page");
            assert!(
                contrast_ratio(p.text, p.page) >= 7.0,
                "{name} text contrast too low: {}",
                contrast_ratio(p.text, p.page)
            );
            assert!(
                contrast_ratio(p.text_muted, p.page) >= 4.5,
                "{name} text_muted/page contrast too low: {}",
                contrast_ratio(p.text_muted, p.page)
            );
            assert!(
                contrast_ratio(p.text_muted, p.surface) >= 4.5,
                "{name} text_muted/surface contrast too low: {}",
                contrast_ratio(p.text_muted, p.surface)
            );
            assert!(
                contrast_ratio(p.text_faint, p.page) >= 3.2,
                "{name} text_faint/page contrast too low: {}",
                contrast_ratio(p.text_faint, p.page)
            );
            assert!(
                contrast_ratio(p.link, p.page) >= 4.0,
                "{name} link/page contrast too low: {}",
                contrast_ratio(p.link, p.page)
            );
            assert!(
                contrast_ratio(p.danger, p.page) >= 4.5,
                "{name} danger/page contrast too low: {}",
                contrast_ratio(p.danger, p.page)
            );
            assert!(
                contrast_ratio(p.danger, p.card) >= 4.5,
                "{name} danger/card contrast too low: {}",
                contrast_ratio(p.danger, p.card)
            );
            assert!(
                contrast_ratio(p.call_end, p.chrome) >= 4.5,
                "{name} call_end/chrome contrast too low: {}",
                contrast_ratio(p.call_end, p.chrome)
            );
            assert!(
                relative_luminance(p.mine) >= 0.36,
                "{name} mine luminance too low for black ON_MINE text"
            );
            assert_eq!(p.resolve_hex(TASK_RUNNING_ACCENT), p.link);
        }

        let latte = ThemePalette::parse_toml(OMARCHY_CATPPUCCIN_LATTE).unwrap();
        assert!(relative_luminance(latte.card) > relative_luminance(latte.page));
        assert!(relative_luminance(latte.chrome) > relative_luminance(latte.page));

        let white = ThemePalette::parse_toml(OMARCHY_WHITE).unwrap();
        assert_eq!(white.card, 0xf5f5f5);
        assert_eq!(white.chrome, 0xf5f5f5);
        assert_eq!(white.sheet, 0xffffff);
    }

    #[test]
    fn detects_omarchy_mid_swap_staging_dir() {
        let root = std::env::temp_dir().join(format!("openpickle-swap-{}", uuid::Uuid::new_v4()));
        let state = root.join("state");
        assert!(!is_omarchy_swapping_in(Some(&state), None));

        let next_file = state.join("omarchy/current/next-theme/colors.toml");
        fs::create_dir_all(next_file.parent().unwrap()).unwrap();
        fs::write(&next_file, OMARCHY_CATPPUCCIN_LATTE).unwrap();
        assert!(is_omarchy_swapping_in(Some(&state), None));

        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn rejects_incomplete_theme_files() {
        assert!(ThemePalette::parse_toml("accent = \"#7aa2f7\"\n").is_none());
    }

    #[test]
    fn resolves_standard_omarchy_paths_in_order() {
        let root =
            std::env::temp_dir().join(format!("openpickle-omarchy-{}", uuid::Uuid::new_v4()));
        let state = root.join("state");
        let config = root.join("config");
        let state_file = state.join("omarchy/current/theme/colors.toml");
        let config_file = config.join("omarchy/current/theme/colors.toml");
        let resolve = || omarchy_paths_from(Some(&state), Some(&config)).map(|p| p.colors);

        let theme_dir = state_file.parent().unwrap();
        fs::create_dir_all(theme_dir).unwrap();
        fs::write(theme_dir.join("openpickle.toml"), "mode = \"dark\"\n").unwrap();
        assert_eq!(resolve(), None);

        fs::create_dir_all(config_file.parent().unwrap()).unwrap();
        fs::write(&config_file, TOKYO_NIGHT).unwrap();
        assert_eq!(resolve(), Some(config_file.clone()));

        fs::write(&state_file, TOKYO_NIGHT).unwrap();
        assert_eq!(resolve(), Some(state_file.clone()));

        fs::write(&state_file, "# Incomplete palette").unwrap();
        let paths = omarchy_paths_from(Some(&state), Some(&config)).unwrap();
        assert!(load_palette_from_paths(&paths).is_none());

        fs::remove_file(&state_file).unwrap();
        assert_eq!(resolve(), Some(config_file));
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn inotify_follows_theme_swaps_without_notifying_on_removed_watches() {
        let root =
            std::env::temp_dir().join(format!("openpickle-inotify-{}", uuid::Uuid::new_v4()));
        let current = root.join("omarchy/current");
        let theme = current.join("theme");
        let next_theme = current.join("next-theme");
        let old_theme = current.join("old-theme");
        fs::create_dir_all(&theme).unwrap();
        fs::create_dir(&next_theme).unwrap();
        fs::write(theme.join("colors.toml"), TOKYO_NIGHT).unwrap();
        fs::write(next_theme.join("colors.toml"), CATPPUCCIN_LATTE).unwrap();

        let mut watcher = LinuxThemeWatcher::new(Some(root.clone()), None).unwrap();
        fs::write(theme.join("colors.toml"), OMARCHY_EVERFOREST).unwrap();
        assert!(watcher.wait_for_change(1000).unwrap());
        assert!(!watcher.wait_for_change(0).unwrap());

        // Move the old directory rather than deleting it so its watch must be removed explicitly.
        fs::rename(&theme, &old_theme).unwrap();
        fs::rename(&next_theme, &theme).unwrap();
        assert!(watcher.wait_for_change(1000).unwrap());
        assert!(!watcher.wait_for_change(0).unwrap());

        fs::write(old_theme.join("colors.toml"), OMARCHY_WHITE).unwrap();
        fs::write(theme.join("unrelated"), "").unwrap();
        assert!(!watcher.wait_for_change(0).unwrap());

        fs::write(theme.join("colors.toml"), OMARCHY_FLEXOKI_LIGHT).unwrap();
        assert!(watcher.wait_for_change(1000).unwrap());
        assert!(!watcher.wait_for_change(0).unwrap());
        fs::remove_dir_all(root).unwrap();
    }
}
