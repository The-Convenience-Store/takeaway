//! The contact avatar: initials on a muted tint. Neutral, so the screen keeps one accent.

use gpui::{div, prelude::*, px};

use crate::ui::theme::{Theme, radius};

pub fn initials(label: &str) -> String {
    label
        .split_whitespace()
        .filter_map(|part| part.chars().find(|character| character.is_alphanumeric()))
        .take(2)
        .flat_map(char::to_uppercase)
        .collect()
}

/// The avatar with the name's initials.
pub fn facehash(name: &str, size: f32, colors: &Theme) -> gpui::Div {
    div()
        .size(px(size))
        .rounded(radius::ROUND)
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(colors.muted)
        .border_1()
        .border_color(colors.border)
        .text_size(px((size * 0.38).max(7.)))
        .line_height(px((size * 0.38).max(7.)))
        .font_weight(crate::ui::theme::MEDIUM)
        .text_color(colors.muted_foreground)
        .child(initials(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initials_take_the_first_letter_of_two_words() {
        assert_eq!(initials("  maya   chen lee "), "MC");
        assert_eq!(initials("taylor@fabrikam.example.com"), "T");
        assert_eq!(initials("(alex) 김민"), "A김");
        assert_eq!(initials(""), "");
    }
}
