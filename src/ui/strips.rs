//! One strip per input: tick, number, name, meter, and the clip or silence mark.

use egui::{Button, Color32, Layout, Rect, RichText, ScrollArea, Sense, Shape, TextEdit, Ui, UiBuilder};
use egui::{pos2, vec2};

use super::meter::{FLOOR, Meter};
use super::{App, theme};

const ROW: f32 = 27.0;
/// Narrower than this, a second column is not opened.
const COLUMN: f32 = 390.0;
const GAP: f32 = 14.0;
const TICK: f32 = 58.0;
const MARK: f32 = 66.0;

impl App {
    pub(super) fn strips(&mut self, ui: &mut Ui) {
        let locked = self.locked();
        ui.horizontal(|ui| {
            ui.add_enabled_ui(!locked, |ui| {
                for (label, ticked) in [("Tick all", true), ("Untick all", false)] {
                    if ui.button(label).clicked() {
                        self.settings.channels.iter_mut().take(self.inputs).for_each(|c| c.ticked = ticked);
                        self.changed();
                        self.ticks_changed = Some((self.env.now)());
                    }
                }
            });
            let count = format!("{} of {} channels will be recorded", self.ticked(), self.inputs);
            ui.label(RichText::new(count).heading());
        });
        ui.add_space(4.0);

        let mut silent = self.silent_channels();
        silent.extend(self.quiet_channels().0);
        ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let width = ui.available_width();
            let columns = (((width + GAP) / (COLUMN + GAP)) as usize).max(1);
            let rows = self.inputs.div_ceil(columns).max(1);
            let column = (width - GAP * (columns - 1) as f32) / columns as f32;
            let (area, _) = ui.allocate_exact_size(vec2(width, rows as f32 * ROW), Sense::hover());

            // All meters are painted in one go, after the widgets.
            let mut shapes = Vec::new();
            let mut changed = false;
            let mut ticks_changed = false;
            for input in 0..self.inputs {
                // Down the first column, then the next: channel 1 to 17 on the left of a TF5.
                let at = area.min + vec2((input / rows) as f32 * (column + GAP), (input % rows) as f32 * ROW);
                let strip = Rect::from_min_size(at, vec2(column, ROW - 3.0));
                let name_width = (column * 0.34).clamp(90.0, 190.0);
                let tick = Rect::from_min_size(at, vec2(TICK, strip.height()));
                let name = Rect::from_min_size(pos2(tick.right(), at.y), vec2(name_width, strip.height()));
                let mark = Rect::from_min_max(pos2(strip.right() - MARK, at.y), strip.max);
                let bar = Rect::from_min_max(
                    pos2(name.right() + 8.0, at.y + 4.0),
                    pos2(mark.left() - 6.0, strip.max.y - 4.0),
                );

                let channel = &mut self.settings.channels[input];
                ticks_changed |= cell(ui, tick, ("tick", input), |ui| {
                    if locked {
                        ui.disable();
                    }
                    ui.checkbox(&mut channel.ticked, format!("{:02}", input + 1)).changed()
                });
                changed |= cell(ui, name, ("name", input), |ui| {
                    if locked {
                        ui.disable();
                    }
                    name_field(ui, &mut channel.name, input)
                });

                let meter = &mut self.meters[input];
                if ui.is_rect_visible(bar) {
                    paint(&mut shapes, bar, meter, channel.ticked);
                }
                if meter.clipped {
                    let clip = Button::new(RichText::new("CLIP").strong().color(Color32::WHITE)).fill(theme::RED);
                    if cell(ui, mark, ("clip", input), |ui| ui.add(clip).clicked()) {
                        meter.clipped = false;
                    }
                } else if silent.contains(&(input + 1)) {
                    cell(ui, mark, ("silent", input), |ui| {
                        ui.label(RichText::new("SILENT").strong().color(theme::AMBER));
                    });
                }
            }
            ui.painter().extend(shapes);
            if ticks_changed {
                self.ticks_changed = Some((self.env.now)());
            }
            if changed || ticks_changed {
                self.changed();
            }
        });
    }
}

fn cell<R>(ui: &mut Ui, rect: Rect, salt: (&str, usize), add: impl FnOnce(&mut Ui) -> R) -> R {
    let layout = Layout::left_to_right(egui::Align::Center);
    let builder = UiBuilder::new().id_salt(salt).max_rect(rect).layout(layout);
    add(&mut ui.new_child(builder))
}

fn name_field(ui: &mut Ui, name: &mut String, input: usize) -> bool {
    let field = TextEdit::singleline(name)
        .id_salt(("name", input))
        .hint_text(format!("Name of channel {}", input + 1))
        .char_limit(40)
        .desired_width(f32::INFINITY);
    ui.add(field).changed()
}

/// Green below -20 dBFS, amber above, red from -3, with a mark at both borders.
fn paint(shapes: &mut Vec<Shape>, bar: Rect, meter: &Meter, ticked: bool) {
    let x = |db: f32| bar.left() + bar.width() * ((db - FLOOR) / -FLOOR).clamp(0.0, 1.0);
    let part = |from: f32, to: f32| Rect::from_min_max(pos2(x(from), bar.top()), pos2(x(to), bar.bottom()));
    let dim = |colour: Color32| if ticked { colour } else { colour.gamma_multiply(0.4) };
    let zones = [(FLOOR, -20.0, theme::GREEN), (-20.0, -3.0, theme::AMBER), (-3.0, 0.0, theme::BRIGHT_RED)];

    shapes.push(Shape::rect_filled(bar, 2.0, theme::METER_BACK));
    for (from, to, colour) in zones {
        if meter.level > from {
            shapes.push(Shape::rect_filled(part(from, meter.level.min(to)), 0.0, dim(colour)));
        }
        if meter.hold > from && meter.hold <= to {
            let at = x(meter.hold);
            let line = Rect::from_min_max(pos2(at - 1.5, bar.top()), pos2(at + 1.5, bar.bottom()));
            shapes.push(Shape::rect_filled(line, 0.0, dim(colour)));
        }
    }
    for border in [-20.0, -3.0] {
        let mark = Rect::from_min_max(pos2(x(border), bar.top() - 2.0), pos2(x(border) + 1.0, bar.bottom() + 2.0));
        shapes.push(Shape::rect_filled(mark, 0.0, theme::GREY));
    }
}
