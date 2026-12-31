---
name: warp-ui-guidelines
description: Rules for button colors and themes in Uncaged's UI. Read before adding a button, changing how one looks, or editing a shared button theme.
---

# Button themes

**Use an existing theme unchanged.** If it looks wrong, you probably need a different theme.

| Buttons | Themes are in | Names |
|---|---|---|
| `ActionButton` | `crates/uncaged_app_widgets/src/view_components/action_button.rs` | `PrimaryTheme`, `SecondaryTheme`, `NakedTheme`, `DangerPrimaryTheme`, … |
| `ui_components` buttons | `crates/ui_components/src/button/themes.rs` | `Primary`, `Secondary`, `Naked`, `Disabled` |

**Don't edit a shared theme unless the user agrees.** It changes every button that uses it. If no theme fits, explain why and ask, instead of adding a one-off.

Signs that you're about to make buttons inconsistent:

- A new theme that copies `PrimaryTheme` and changes one method, usually `text_color`
- A theme named after a feature (`FooPrimaryTheme`) instead of a role
- `ColorU::new(...)` instead of a color from `appearance.theme()`, such as `accent`, `font_color(bg)` or `foreground`
- `should_opt_out_of_contrast_adjustment` returning `true` to force a label color

Some views already have their own button themes. Don't take them as a pattern to follow.
