//! The settings at the right side.

use egui::{Button, Color32, ComboBox, DragValue, RichText, ScrollArea, Sense, TextEdit, Ui, vec2};

use crate::engine::{Command, DeviceState};
use crate::obs::ObsState;
use crate::sink::{Format, MP3_BITRATES};

use super::{Action, App, theme};

impl App {
    pub(super) fn settings_panel(&mut self, ui: &mut Ui) {
        let locked = self.locked();
        ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.heading("Settings");
            if locked {
                let words = if self.busy() { "Locked while recording." } else { "Locked during the check." };
                ui.label(RichText::new(words).color(theme::AMBER));
            }
            ui.add_enabled_ui(!locked, |ui| {
                self.mixer_settings(ui);
                ui.separator();
                self.file_settings(ui);
                ui.separator();
                self.obs_settings(ui);
            });
            // Looking at the folder and at the texts is harmless at any time, and so are the alerts.
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                let folder = self.folder();
                if ui.add_enabled(folder.is_some(), Button::new("Open folder")).clicked()
                    && let Some(folder) = folder
                {
                    self.actions.push(Action::OpenFolder(folder));
                }
                if let Some(folder) = self.copy_folder()
                    && ui.button("Open safety copy").clicked()
                {
                    self.actions.push(Action::OpenFolder(folder));
                }
                if ui.button("About").clicked() {
                    self.about = true;
                }
            });
            ui.separator();
            self.alert_settings(ui);
        });
    }

    /// The state of the OBS link, in words and as a colour.
    pub(super) fn obs_light(&self) -> (String, Color32) {
        match self.link.as_ref().map(|link| link.state()) {
            None => ("OBS link is off".to_owned(), theme::GREY),
            Some(ObsState::Connecting) => ("Connecting to OBS...".to_owned(), theme::AMBER),
            Some(ObsState::Connected { recording: false }) => ("Connected to OBS".to_owned(), theme::GREEN),
            Some(ObsState::Connected { recording: true }) => {
                ("Connected, OBS is recording".to_owned(), theme::BRIGHT_RED)
            }
            Some(ObsState::Failed { reason }) => (format!("OBS not connected: {reason}"), theme::BRIGHT_RED),
        }
    }

    fn mixer_settings(&mut self, ui: &mut Ui) {
        let label = ui.label("Driver of the mixer");
        let mut chosen = None;
        ui.horizontal(|ui| {
            let selected = self.driver.clone().unwrap_or_else(|| "Choose a driver".to_owned());
            let combo = ComboBox::from_id_salt("driver").width(240.0).truncate().selected_text(selected);
            let response = combo.show_ui(ui, |ui| {
                for name in &self.drivers {
                    if ui.selectable_label(self.driver.as_ref() == Some(name), name).clicked() {
                        chosen = Some(name.clone());
                    }
                }
            });
            response.response.labelled_by(label.id);
            if ui.button("Refresh").clicked() {
                self.drivers = (self.env.list_drivers)();
            }
        });
        if let Some(driver) = chosen {
            self.select_driver(driver);
        }
        // Also for a driver that gives no audio: its settings may be the reason.
        let chosen = self.status.device != DeviceState::Closed;
        if ui.add_enabled(chosen, Button::new("Driver settings")).clicked() {
            self.recorder.send(Command::OpenControlPanel);
        }
    }

    fn file_settings(&mut self, ui: &mut Ui) {
        let before = (self.settings.format, self.settings.bitrate);
        ui.horizontal(|ui| {
            ui.label("Files");
            ui.radio_value(&mut self.settings.format, Format::Mp3, "MP3");
            ui.radio_value(&mut self.settings.format, Format::Wav, "WAV");
        });
        let mp3 = self.settings.format == Format::Mp3;
        ui.add_enabled_ui(mp3, |ui| {
            ui.horizontal(|ui| {
                let label = ui.label("MP3 quality");
                let combo =
                    ComboBox::from_id_salt("bitrate").selected_text(format!("{} kbit/s", self.settings.bitrate));
                let response = combo.show_ui(ui, |ui| {
                    for bitrate in MP3_BITRATES {
                        ui.selectable_value(&mut self.settings.bitrate, bitrate, format!("{bitrate} kbit/s"));
                    }
                });
                response.response.labelled_by(label.id);
            });
        });
        if self.locked() {
            // A list that was open when a recording started can still be clicked.
            (self.settings.format, self.settings.bitrate) = before;
        } else if before != (self.settings.format, self.settings.bitrate) {
            self.changed();
        }

        ui.label("Folder for the recordings");
        let folder = self.folder();
        match &folder {
            Some(folder) => ui.add(egui::Label::new(folder.display().to_string()).wrap()),
            None => ui.label(RichText::new("not set").color(theme::AMBER)),
        };
        if ui.button("Choose folder").clicked() {
            self.actions.push(Action::ChooseFolder(folder));
        }

        ui.add_space(6.0);
        ui.label("Safety copy to a second disk");
        match self.settings.copy_folder.clone() {
            Some(copy) => {
                ui.add(egui::Label::new(copy.display().to_string()).wrap());
                let warning = if self.copy_folder().is_none() {
                    Some("This is the folder of the recordings: NO safety copy is made. Choose another one.")
                } else if self.copy_on_the_same_disk() {
                    Some("Both folders are on the same disk. When it fails, both are lost. Choose another disk.")
                } else {
                    None
                };
                if let Some(warning) = warning {
                    ui.add(egui::Label::new(RichText::new(warning).color(theme::AMBER)).wrap());
                }
            }
            None => {
                ui.label("off");
            }
        }
        ui.horizontal(|ui| {
            if ui.button("Choose second folder").clicked() {
                self.actions.push(Action::ChooseCopyFolder(self.settings.copy_folder.clone()));
            }
            let on = self.settings.copy_folder.is_some();
            if ui.add_enabled(on, Button::new("Turn off")).clicked() && !self.locked() {
                self.settings.copy_folder = None;
                self.changed();
            }
        });
    }

    fn obs_settings(&mut self, ui: &mut Ui) {
        if ui.checkbox(&mut self.settings.obs.enabled, "Follow OBS recording").changed() {
            self.changed();
            self.restart_obs();
        }
        let (word, colour) = self.obs_light();
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
            ui.painter().circle_filled(rect.center(), 7.0, colour);
            ui.add(egui::Label::new(word).wrap());
        });

        let mut edited = false;
        egui::Grid::new("obs").num_columns(2).show(ui, |ui| {
            let label = ui.label("Host");
            let host = TextEdit::singleline(&mut self.settings.obs.host).desired_width(200.0);
            edited |= ui.add(host).labelled_by(label.id).changed();
            ui.end_row();
            let label = ui.label("Port");
            let port = DragValue::new(&mut self.settings.obs.port).range(1..=u16::MAX).speed(0.0);
            edited |= ui.add(port).labelled_by(label.id).changed();
            ui.end_row();
            let label = ui.label("Password");
            let password = TextEdit::singleline(&mut self.settings.obs.password).password(true).desired_width(200.0);
            edited |= ui.add(password).labelled_by(label.id).changed();
            ui.end_row();
        });
        if edited {
            self.obs_changed();
        }
    }
}
