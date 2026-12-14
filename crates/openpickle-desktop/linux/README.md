# OpenPickle on Linux & Omarchy

OpenPickle supports Linux (Wayland / X11) and [Omarchy](https://omarchy.org) (Arch Linux + Hyprland + Wayland) with the native GPUI desktop app (`openpickle`).

## What works on Linux / Omarchy

- **Native GPUI desktop app (`openpickle`)**:
  - Uses Linux system sans-serif / Korean fallback fonts (instead of macOS `.SystemUIFont`).
  - Sets Wayland `app_id = "openpickle"` for Hyprland window rules and dock grouping.
  - **Live Omarchy theme sync**:
    - Automatically reads `~/.local/state/omarchy/current/theme/colors.toml` (falling back to `~/.config/omarchy/current/theme/colors.toml`) with full `omarchy-theme-color` compatibility (`mode`, legacy `theme_type`, sibling `light.mode` marker, short `bg`/`fg` and ANSI `color0..color15` aliases) for both dark and light Omarchy themes (`tokyo-night`, `catppuccin-latte`, `gruvbox`, `everforest`, `flexoki-light`, `rose-pine`, `solitude`, `white`, etc.).
    - Watches Omarchy's active theme directory via Linux `inotify` for instant live repaints on `omarchy theme set` (no hook required), plus optional `theme-set` hook IPC (`openpickle --reload-theme`).
    - With a valid `colors.toml`, supports optional per-theme overrides via `current/theme/openpickle.toml` (see `omarchy/openpickle.toml.tpl` for `~/.config/omarchy/themed/openpickle.toml.tpl`).
    - Falls back to the OS light/dark appearance when no valid Omarchy palette is installed.
  - **Kakao OAuth single-instance handoff**: registers `openpickle.desktop` with `xdg-mime` for `kakao41aae57a320049f89503212f8452b399://oauth` and forwards callbacks over a private `0600` Unix domain socket (`$XDG_RUNTIME_DIR/openpickle-kakao.sock`) to the running desktop instance — plus an in-app paste fallback if a browser blocks custom schemes.

## Quick install (source)

```sh
cargo build --release -p openpickle-desktop
./crates/openpickle-desktop/linux/install-omarchy.sh
```

## Arch Linux / Omarchy (`PKGBUILD`)

Run `makepkg` inside a Git checkout. This local recipe builds the checked-out commit, not
uncommitted changes or a previous release archive.

```sh
cd crates/openpickle-desktop/linux
makepkg -si
```
