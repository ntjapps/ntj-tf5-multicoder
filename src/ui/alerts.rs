//! The alerts in the window: what it tells them, their settings, and the button that stops the tone.

use egui::{Color32, Label, RichText, TextEdit, Ui, UserAttentionType, ViewportCommand};

use crate::alert::{Facts, Level, Way, check_address, random_address};

use super::view::banner;
use super::{App, Phase, theme};

impl App {
    /// Called all the time, also while the window is minimised.
    pub(super) fn tell_the_alerts(&mut self, ctx: &egui::Context) {
        let (quiet, all_quiet) = self.quiet_channels();
        // One that came back is told again when it goes the next time.
        self.hidden_quiet.retain(|n| quiet.contains(n));
        let silent = self.silent_channels();
        let never_heard = silent.len() == self.ticked() && silent.iter().any(|n| !self.hidden_silent.contains(n));
        self.env.alerts.look(Facts {
            starting: matches!(self.phase(), Phase::Starting(_)),
            obs_alone: self.obs_wants && !self.busy(),
            no_signal: all_quiet || never_heard,
            // What the user has hidden is as it should be.
            quiet: quiet.iter().any(|n| !self.hidden_quiet.contains(n)),
            format: self.settings.format,
            bitrate: self.settings.bitrate,
        });
        if let Some(level) = self.env.alerts.take_attention() {
            // Until the user looks at the window.
            let how =
                if level == Level::Alarm { UserAttentionType::Critical } else { UserAttentionType::Informational };
            ctx.send_viewport_cmd(ViewportCommand::RequestUserAttention(how));
        }
    }

    pub(super) fn silence_banner(&self, ui: &mut Ui) {
        if self.env.alerts.ringing() && banner(ui, theme::RED, Color32::WHITE, "The alarm tone is on.", Some("SILENCE"))
        {
            self.env.alerts.silence();
        }
    }

    pub(super) fn alert_settings(&mut self, ui: &mut Ui) {
        ui.label("Alerts when something is wrong");
        let before = self.settings.alerts.clone();

        let alerts = &mut self.settings.alerts;
        let test = way(ui, &mut alerts.system, "Message on screen", "Test message");
        self.test_alert(ui, test, Way::System);

        let alerts = &mut self.settings.alerts;
        let test = way(ui, &mut alerts.sound, "Alarm tone", "Test tone");
        small(ui, "Everybody hears it if the sound of this computer goes to the loudspeakers of the room.");
        self.test_alert(ui, test, Way::Tone);

        let alerts = &mut self.settings.alerts;
        let test = way(ui, &mut alerts.phone, "Message to a phone", "Test phone");
        let label = ui.label("Address for the app ntfy");
        let address = TextEdit::singleline(&mut alerts.address).desired_width(f32::INFINITY);
        ui.add(address).labelled_by(label.id);
        if ui.button("Make a new address").clicked()
            && let Some(address) = random_address(&alerts.address)
        {
            alerts.address = address;
        }
        if (alerts.phone || !alerts.address.is_empty())
            && let Err(why) = check_address(&alerts.address)
        {
            ui.add(Label::new(RichText::new(why).color(theme::AMBER)).wrap());
        } else {
            small(ui, "Whoever knows the address can read the alerts. Enter it in the app too.");
        }
        self.test_alert(ui, test, Way::Phone);

        if self.settings.alerts != before {
            self.changed();
        }
    }

    fn test_alert(&mut self, ui: &mut Ui, clicked: bool, way: Way) {
        if clicked {
            // With what is in the fields now.
            self.env.alerts.set(self.settings.alerts.clone());
            self.env.alerts.test(way);
        }
        if let Some(note) = self.env.alerts.note(way) {
            ui.add(Label::new(RichText::new(note).color(theme::AMBER)).wrap());
        }
    }
}

/// The line of one way. True when its test button was clicked.
fn way(ui: &mut Ui, on: &mut bool, name: &str, test: &str) -> bool {
    ui.horizontal(|ui| {
        ui.checkbox(on, name);
        ui.button(test).clicked()
    })
    .inner
}

fn small(ui: &mut Ui, words: &str) {
    ui.add(Label::new(RichText::new(words).small()).wrap());
}
