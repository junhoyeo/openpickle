# Optional Omarchy theme template for OpenPickle.
# Copy to ~/.config/omarchy/themed/openpickle.toml.tpl to customize OpenPickle's
# semantic palette across all Omarchy themes, or place a hand-written openpickle.toml
# inside ~/.config/omarchy/themes/<name>/openpickle.toml for one theme.
#
# OpenPickle already derives a contrast-checked palette automatically from
# ~/.local/state/omarchy/current/theme/colors.toml; any keys defined here override
# the auto-derived values.

mode = "{{ mode }}"
page = "{{ background }}"
surface = "{{ mix background foreground 8% }}"
surface_inset = "{{ dark_background }}"
chrome = "{{ mix background foreground 4% }}"
chrome_selected = "{{ selection }}"
hairline = "{{ mix background foreground 14% }}"
text = "{{ foreground }}"
text_muted = "{{ mix foreground background 28% }}"
text_faint = "{{ mix foreground background 44% }}"
placeholder = "{{ mix foreground background 56% }}"
link = "{{ accent }}"
secondary_accent = "{{ magenta }}"
mine = "{{ green }}"
danger = "{{ red }}"
call_end = "{{ red }}"
tile = "{{ mix background foreground 10% }}"
card = "{{ mix background foreground 5% }}"
sheet = "{{ mix background foreground 10% }}"
