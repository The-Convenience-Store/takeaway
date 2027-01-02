# Design

How to change Takeaway's interface so it still looks like Takeaway. These are rules, not history.

## Use the design values

- Colours, surfaces and borders come from the generated theme. `packages/design-system/src/tokens.css` is compiled by `apps/desktop-gpui/build.rs` into `Theme` (`apps/desktop-gpui/src/ui/theme.rs`). Read `colors.foreground`, `colors.muted_foreground`, `colors.border`, `colors.primary` and the rest; never type a hex value or an `hsla(...)`.
- Corner radii come from `crate::ui::theme::radius` (`XS`, `SM`, `MD`, `LG`, `XL`, `CONTROL`, `ROUND`); never type a radius.
- Durations come from `crate::ui::motion`; never type a duration.
- Spacing and sizes follow the component you are in. Reuse its `px(...)` steps instead of inventing a new one.
- Both themes: every token has a light and a dark value. Check both.

## Reuse the components

- `apps/desktop-gpui/src/product/controls.rs`: `page_title`, `section_title`, `description`, `setting_row`, `switch`, `outline_button`, `select_trigger`, `dropdown`, `menu_panel`, `select_item`, `menu_item`, `command_item`, `info`.
- `apps/desktop-gpui/src/ui/input.rs`: `TextInput`.
- `apps/desktop-gpui/src/ui/scroll.rs`: `BottomAnchor`, `edge_fade`.
- `apps/desktop-gpui/src/ui/selectable_text.rs`: selectable text and its selection.
- `apps/desktop-gpui/src/ui/a11y.rs`: accessibility roles and labels.
- Add a variant to an existing component before writing a new one.

## Words

- Sentence case, short words: "Choose a plan", not "Choose A Plan".
- Strings go through `apps/desktop-gpui/src/i18n.rs` and `apps/desktop-gpui/locales/en/messages.po`; a test fails on an unused entry.
- Say what the person can do, not what the code does.

## Keyboard and VoiceOver

- Every control is reachable with Tab and works with Return or Space.
- The Tab key shows a soft fill behind a control's words, never after a click. Use `keyboard_stop` (`ui/a11y.rs`).
- Give a control a `FocusHandle` and a role and label from `ui/a11y.rs` (`a11y_button`, `a11y_switch`, `a11y_menu_item`, ...).
- A new shortcut goes in the app's shortcut table, not only in one handler.

## Motion

- 120 ms for small things (menus, popovers, a small change), 200 ms for pages and panels, with the shared easing.
- Respect Reduce motion: use `motion::enter` or `motion::fade`, which already stop when macOS asks.

## One look everywhere

- Every platform shows the same look. Only system-owned parts (the title bar and the menus and dialogs the system draws) differ.

## Before you build it

- A new screen, a new component or a new style needs a maintainer's yes in the issue first.

## Screenshots

From `apps/desktop-gpui`:

```bash
TAKEAWAY_SCREENS_DIR=screens cargo test --locked --test screens
```

- Dark theme: add `TAKEAWAY_SCREENS_DARK=1`.
- One group: add `TAKEAWAY_SCREENS_ONLY=settings` (or `notes`, `meeting`, `onboarding`, `chat-edits`, `ai-features`, `art`, `zoom`).
- Compare: open the PNGs in `screens/` beside the same files from before your change, in light and dark. Attach both to the pull request.
