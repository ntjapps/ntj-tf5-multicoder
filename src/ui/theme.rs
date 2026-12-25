//! Dark, large, and the same on every PC.

use egui::{Color32, FontFamily, FontId, TextStyle, Theme, vec2};

pub(super) const RED: Color32 = Color32::from_rgb(200, 36, 36);
pub(super) const BRIGHT_RED: Color32 = Color32::from_rgb(255, 82, 82);
pub(super) const AMBER: Color32 = Color32::from_rgb(255, 184, 28);
pub(super) const GREEN: Color32 = Color32::from_rgb(64, 196, 96);
/// Neither ready nor recording.
pub(super) const BLUE: Color32 = Color32::from_rgb(96, 170, 255);
pub(super) const GREY: Color32 = Color32::from_rgb(140, 140, 140);
pub(super) const METER_BACK: Color32 = Color32::from_rgb(40, 40, 40);

pub(super) fn apply(ctx: &egui::Context) {
    ctx.set_theme(Theme::Dark);
    ctx.all_styles_mut(|style| {
        for (text, size, family) in [
            (TextStyle::Small, 13.0, FontFamily::Proportional),
            (TextStyle::Body, 17.0, FontFamily::Proportional),
            (TextStyle::Button, 17.0, FontFamily::Proportional),
            (TextStyle::Heading, 21.0, FontFamily::Proportional),
            (TextStyle::Monospace, 16.0, FontFamily::Monospace),
        ] {
            style.text_styles.insert(text, FontId::new(size, family));
        }
        style.spacing.interact_size.y = 24.0;
        style.spacing.button_padding = vec2(10.0, 3.0);
        style.spacing.item_spacing = vec2(8.0, 5.0);
        style.interaction.selectable_labels = false;
    });
}
