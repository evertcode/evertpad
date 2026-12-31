//! The size of the text in logs and editors.

use gpui_kit::{
    App, Pixels,
    component::{ActiveTheme as _, Theme},
    px,
};

const DEFAULT: f32 = 13.;
const SIZES: std::ops::RangeInclusive<f32> = 8. ..=40.;

pub fn size(cx: &App) -> f32 {
    cx.theme().mono_font_size.as_f32()
}

pub fn set_size(size: f32, cx: &mut App) {
    let size = size.clamp(*SIZES.start(), *SIZES.end());
    Theme::update(cx, |theme| theme.mono_font_size = px(size));
}

/// Make the text bigger (`steps` = 1) or smaller (-1).
pub fn change(steps: f32, cx: &mut App) {
    // Bigger steps for big text.
    let size = size(cx);
    set_size(size + steps * if size >= 20. { 2. } else { 1. }, cx);
}

pub fn reset(cx: &mut App) {
    set_size(DEFAULT, cx);
}

/// "100%" is the default size.
pub fn percent(cx: &App) -> String {
    format!("{}%", (size(cx) / DEFAULT * 100.).round())
}

/// The height of a line of text.
pub fn row_height(cx: &App) -> Pixels {
    px((size(cx) * 1.54).round())
}
