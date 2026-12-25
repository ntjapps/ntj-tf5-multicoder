//! The frame of the window: button and state on top, problems under it, health at the bottom, and the dialogs.

use egui::{Align, Button, CentralPanel, Color32, FontId, Frame, Id, Layout, Modal, Panel, RichText, Sense, Ui, vec2};

use crate::engine::{DeviceState, DiskState, DiskStatus, Health, Origin, START_FAILED, TakeStatus, Writing};
use crate::sink::{Format, TrackSpec};

use super::{App, Hidden, Phase, STOP_TIMEOUT, text, theme};

impl App {
    pub fn ui(&mut self, ui: &mut Ui) {
        Panel::top("header").show(ui, |ui| {
            ui.add_space(6.0);
            self.header(ui);
            self.banners(ui);
            ui.add_space(6.0);
        });
        Panel::bottom("health").show(ui, |ui| self.health(ui));
        Panel::right("settings").exact_size(350.0).resizable(false).show(ui, |ui| self.settings_panel(ui));
        CentralPanel::default().show(ui, |ui| {
            self.check_report(ui);
            self.strips(ui);
        });
        self.dialogs(ui.ctx());
    }

    fn header(&mut self, ui: &mut Ui) {
        let phase = self.phase();
        let reason = self.disabled_reason();
        ui.horizontal(|ui| {
            let (label, fill) = if phase.shows_stop() { ("STOP", theme::BRIGHT_RED) } else { ("RECORD", theme::RED) };
            let button = Button::new(RichText::new(label).size(38.0).strong().color(Color32::WHITE))
                .fill(fill)
                .min_size(vec2(250.0, 92.0));
            let enabled = match phase {
                Phase::Idle => reason.is_none(),
                Phase::Stopping => false,
                _ => true,
            };
            if ui.add_enabled(enabled, button).clicked() {
                self.press();
            }
            ui.add_space(12.0);

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let elapsed = self.status.take.as_ref().map(|take| take.elapsed);
                let colour = if elapsed.is_some() { Color32::WHITE } else { theme::GREY };
                let time = text::clock(elapsed.unwrap_or_default());
                ui.label(RichText::new(time).monospace().size(72.0).color(colour));
                ui.with_layout(Layout::top_down(Align::Min), |ui| self.state_words(ui, phase, reason));
            });
        });
    }

    /// The state in words, with a colour and a shape.
    fn state_words(&mut self, ui: &mut Ui, phase: Phase, reason: Option<String>) {
        let can = phase == Phase::Idle && reason.is_none();
        let check = self.check_words();
        let (word, colour, detail) = match phase {
            Phase::Idle => match (reason, check) {
                (None, Some(detail)) => ("CHECKING", theme::BLUE, detail),
                (None, None) => match self.one_disk_only() {
                    Some(why) => ("READY, BUT ONLY ONE DISK", theme::AMBER, format!("{}{why}", self.last_words())),
                    None => ("READY", theme::GREEN, format!("{}Press RECORD to start.", self.last_words())),
                },
                (Some(reason), _) => ("NOT READY", theme::AMBER, format!("{}{reason}", self.last_words())),
            },
            Phase::Starting(_) => ("STARTING...", theme::AMBER, "Creating the files.".to_owned()),
            Phase::Recording(_) if self.status.health == Health::Silent => (
                "THE RECORDER DOES NOT ANSWER",
                theme::AMBER,
                "The files may still be written. Start another recorder if you can, then restart this program."
                    .to_owned(),
            ),
            Phase::Recording(_) if self.status.writing == Writing::Losing => (
                "AUDIO IS BEING LOST",
                theme::BRIGHT_RED,
                "The disk does not answer or is too slow. Start another recorder if you can. The mixer is not to blame."
                    .to_owned(),
            ),
            Phase::Recording(_) if self.status.writing == Writing::Stalled => (
                "THE DISK DOES NOT ANSWER",
                theme::AMBER,
                "The audio is kept in memory for a few seconds more. If the disk is a USB disk, check its cable."
                    .to_owned(),
            ),
            Phase::Recording(origin) => {
                let take = self.status.take.as_ref();
                let tracks = take.map_or(0, |take| take.tracks);
                let disks = take.map_or(&[][..], |take| &take.disks);
                let written = |disk: &&DiskStatus| !matches!(disk.state, DiskState::Down { .. });
                let folder = disks.iter().find(written).and_then(|disk| disk.folder.as_ref());
                let folder = folder.or(take.map(|take| &take.folder));
                let name = folder.and_then(|folder| folder.file_name()).unwrap_or_default().to_string_lossy();
                let places = match (disks.len(), disks.iter().filter(written).count()) {
                    (0 | 1, _) => String::new(),
                    (_, 2) => " and in the safety copy".to_owned(),
                    _ if disks.iter().find(written).is_some_and(|disk| disk.copy) => {
                        " in the SAFETY COPY only".to_owned()
                    }
                    _ => " in the main folder only".to_owned(),
                };
                let by = if origin == Origin::Obs { " Started by OBS." } else { "" };
                let parts = if disks.iter().all(|disk| written(&disk)) { take.map(in_parts) } else { None };
                let parts = parts.unwrap_or_default();
                ("RECORDING", theme::BRIGHT_RED, format!("{tracks} files in \"{name}\"{places}.{parts}{by}"))
            }
            Phase::Stopping => {
                let lost = match &self.status.device {
                    DeviceState::Lost { reason, .. } if self.stopping.is_none() => format!("{reason}. "),
                    _ => String::new(),
                };
                let since = self.stopping.map(|t| (self.env.now)().saturating_duration_since(t)).unwrap_or_default();
                let detail = if since > STOP_TIMEOUT {
                    "Still finishing the files, the disk is slow. Do not switch off the computer."
                } else {
                    "Finishing the files."
                };
                let word = if self.stopping.is_some() { "STOPPING..." } else { "NOT RECORDING" };
                (word, theme::AMBER, format!("{lost}{detail}"))
            }
            Phase::Waiting(_) if self.status.health == Health::Silent => (
                "NOT RECORDING",
                theme::BRIGHT_RED,
                "The driver does not answer. Close this program and start it again.".to_owned(),
            ),
            Phase::Waiting(_) if matches!(self.status.device, DeviceState::Running(_)) => (
                "NOT RECORDING, TRYING AGAIN",
                theme::AMBER,
                "Recording goes on by itself as soon as it can. STOP gives up.".to_owned(),
            ),
            Phase::Waiting(_) => (
                "WAITING FOR THE MIXER",
                theme::AMBER,
                "Nothing is recorded now. Recording goes on when the mixer answers. STOP gives up.".to_owned(),
            ),
        };
        // The clock beside it stays free. A window without any room must not bring the size to zero or below, which panics.
        let size = {
            let room = ui.available_width() - 30.0 - ui.spacing().item_spacing.x;
            let galley = ui.painter().layout_no_wrap(word.to_owned(), FontId::proportional(30.0), colour);
            (30.0 * (room / galley.size().x).min(1.0)).floor().max(12.0)
        };
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::hover());
            match phase {
                Phase::Recording(_) if self.status.writing == Writing::Fine => {
                    ui.painter().circle_filled(rect.center(), 14.0, colour)
                }
                Phase::Idle if colour == theme::GREEN => {
                    ui.painter().circle_stroke(rect.center(), 12.0, egui::Stroke::new(4.0, colour))
                }
                _ => ui.painter().rect_filled(rect.shrink(4.0), 2.0, colour),
            };
            ui.label(RichText::new(word).size(size).strong().color(colour));
        });
        ui.horizontal_wrapped(|ui| {
            if phase == Phase::Idle {
                self.check_button(ui, can);
            }
            ui.label(detail);
        });
    }

    /// What became of the last take, before what is said about the next one.
    fn last_words(&self) -> String {
        let Some(last) = self.status.last_take.as_ref().filter(|_| self.finished) else { return String::new() };
        let files = if !last.unfinished.is_empty() {
            "Finished on one disk only."
        } else if !last.status.failed.is_empty() {
            "Finished, but some files have errors: see take.txt."
        } else {
            "The files are finished."
        };
        format!("{files}{} ", in_parts(&last.status))
    }

    fn banners(&mut self, ui: &mut Ui) {
        self.silence_banner(ui);
        if self.status.health == Health::Dead {
            let message = "THE RECORDER STOPPED because of an error inside it. Restart the program.";
            banner(ui, theme::RED, Color32::WHITE, message, None);
        }
        if self.uses_test_signal() {
            let message = "TEST SIGNAL: the mixer is NOT recorded. Choose the driver of the mixer under Settings.";
            banner(ui, theme::RED, Color32::WHITE, message, None);
        }
        if let (DeviceState::Running(info), Some(real)) = (&self.status.device, self.status.real_rate) {
            let message = format!(
                "The mixer runs at about {real} Hz but says {} Hz: check its sample rate. The recordings would have the \
                 wrong speed.",
                info.sample_rate
            );
            banner(ui, theme::AMBER, Color32::BLACK, &message, None);
        }
        if let Some(ended) = &self.ended {
            let message = format!(
                "A RECORDING ENDED UNEXPECTEDLY after {}: {}. Files are in {}",
                text::clock(ended.status.elapsed),
                ended.reason,
                ended.status.folder.display()
            );
            if banner(ui, theme::RED, Color32::WHITE, &message, Some("OK, I have seen it")) {
                self.ended = None;
                self.env.alerts.seen();
            }
        }
        if let Some(warning) = &self.start_failed {
            let why = warning.as_deref().unwrap_or("the reason is not known");
            let why = why.trim_start_matches(START_FAILED).trim_start_matches(": ");
            let message = format!("THE RECORDING DID NOT START: {why}");
            if banner(ui, theme::RED, Color32::WHITE, &message, Some("Close this")) {
                self.start_failed = None;
            }
        }
        if self.start_is_late() {
            let message = "NOT RECORDING YET: the recorder does not answer. The disk may be asleep, or the settings window \
                           of the driver is open.";
            banner(ui, theme::RED, Color32::WHITE, message, None);
        }
        if self.obs_wants && !self.busy() {
            let words = "Recording starts 5 seconds after the last tick, or press RECORD now.";
            let reason = self.disabled_reason().unwrap_or_else(|| words.to_owned());
            let message = format!("OBS is recording, but this program is NOT. {reason}");
            banner(ui, theme::RED, Color32::WHITE, &message, None);
        } else if self.obs_records() && !self.busy() {
            let message = "OBS is recording, but this program is not. Press RECORD if you want it to.";
            banner(ui, theme::AMBER, Color32::BLACK, message, None);
        }
        if let Some(take) = &self.status.take
            && !take.failed.is_empty()
        {
            let files: Vec<String> = take.failed.iter().take(3).map(|(file, why)| format!("{file} ({why})")).collect();
            let message = format!("{} files are NOT being written: {}", take.failed.len(), files.join(", "));
            banner(ui, theme::RED, Color32::WHITE, &message, None);
        }
        for disk in self.status.take.iter().flat_map(|take| &take.disks).filter(|_| self.in_two_folders()) {
            let name = folder_name(disk);
            match &disk.state {
                DiskState::Writing => {}
                DiskState::Behind => {
                    let message = format!(
                        "The disk of {name} does not answer or is too slow. If it is a USB disk, check its cable."
                    );
                    banner(ui, theme::AMBER, Color32::BLACK, &message, None);
                }
                DiskState::Down { reason } => {
                    let message = if self.phase() == Phase::Stopping {
                        format!("The recording is not complete in {name}: {reason}.")
                    } else {
                        format!(
                            "ONLY ONE DISK IS LEFT. Nothing is written to {name}: {reason}. The program keeps trying."
                        )
                    };
                    banner(ui, theme::RED, Color32::WHITE, &message, None);
                }
            }
        }
        for folder in &self.status.unfinished {
            let message = format!(
                "The files in {} may be unfinished: the disk does not answer. Use the other folder.",
                folder.display()
            );
            banner(ui, theme::RED, Color32::WHITE, &message, None);
        }
        if self.on_battery == Some(true) {
            let message =
                "The computer runs on its battery. Plug in the charger, or the recording ends when it is empty.";
            banner(ui, theme::AMBER, Color32::BLACK, message, None);
        }
        if self.folder_is_in_a_cloud() && !self.busy() {
            let message = "The folder for the recordings is copied to the internet (OneDrive, iCloud or the like). Choose \
                           another folder on this computer, or the upload disturbs the recording and fills your account.";
            banner(ui, theme::AMBER, Color32::BLACK, message, None);
        }
        let small =
            self.main_disk.disk.small_files || (self.copy_folder().is_some() && self.copy_disk.disk.small_files);
        if small && self.settings.format == Format::Wav {
            let message = "A disk is formatted as FAT32, which cannot hold a file above 4 GB. After about 8 hours a WAV \
                           recording goes on in a new folder, with a short gap. Use MP3 or another disk.";
            banner(ui, theme::AMBER, Color32::BLACK, message, None);
        }
        let list = |channels: &[usize]| channels.iter().map(usize::to_string).collect::<Vec<_>>().join(", ");
        let silent = self.silent_channels();
        if silent.iter().any(|n| !self.hidden_silent.contains(n)) {
            let message = format!(
                "Silent since the start: channel {}. Check Direct Out and the input source on the mixer.",
                list(&silent)
            );
            if banner(ui, theme::AMBER, Color32::BLACK, &message, Some("Hide")) {
                self.hidden_silent = silent;
            }
        }
        let (quiet, all) = self.quiet_channels();
        if all {
            let message = "NO SIGNAL ANY MORE on any channel. Check the mixer and the USB cable. A recalled scene can \
                           switch off Direct Out.";
            banner(ui, theme::RED, Color32::WHITE, message, None);
        } else if quiet.iter().any(|n| !self.hidden_quiet.contains(n)) {
            let message = format!(
                "No signal any more: channel {}. Was a scene recalled? Check Direct Out on the mixer.",
                list(&quiet)
            );
            if banner(ui, theme::AMBER, Color32::BLACK, &message, Some("Hide")) {
                self.hidden_quiet = quiet;
            }
        }
        if let Some(warning) = &self.status.warning
            && self.hidden_warning.is_none()
            && banner(ui, theme::AMBER, Color32::BLACK, warning, Some("Hide"))
        {
            let lost_frames = self.status.take.as_ref().map_or(0, |take| take.lost_frames);
            self.hidden_warning = Some(Hidden { text: warning.clone(), at: (self.env.now)(), lost_frames });
        }
        for message in [&mut self.load_warning, &mut self.save_error, &mut self.problem] {
            if let Some(words) = message
                && banner(ui, theme::AMBER, Color32::BLACK, words, Some("Hide"))
            {
                *message = None;
            }
        }
    }

    fn health(&self, ui: &mut Ui) {
        let rate = match &self.status.device {
            DeviceState::Running(info) => info.sample_rate,
            _ => 48_000,
        };
        let spec = TrackSpec { format: self.settings.format, bitrate: self.settings.bitrate, sample_rate: rate };
        let tracks = self.status.take.as_ref().map_or_else(|| self.ticked(), |take| take.tracks);
        let (disk, disk_colour) = match self.free() {
            Some(free) => match text::seconds_left(free, tracks * self.folders_on_one_disk(), spec) {
                Some(left) => {
                    let words = format!("Disk: room for {} ({} free)", text::span(left), text::gigabytes(free));
                    (words, (left < 30 * 60).then_some(theme::BRIGHT_RED))
                }
                None => (format!("Disk: {} free", text::gigabytes(free)), None),
            },
            None => ("Disk: free space unknown".to_owned(), None),
        };

        let take = self.status.take.as_ref().or(self.status.last_take.as_ref().map(|last| &last.status));
        let (lost_frames, gaps) = take.map_or((0, 0), |take| (take.lost_frames, take.gaps));
        let device = match &self.status.device {
            DeviceState::Closed => "Mixer: no driver is open".to_owned(),
            DeviceState::Opening { driver } => format!("Mixer: opening {driver}"),
            DeviceState::Running(info) => format!(
                "Mixer: {}, {} inputs, {} Hz, buffer {}",
                info.driver,
                info.inputs.len(),
                info.sample_rate,
                info.buffer_frames
            ),
            DeviceState::Lost { driver, .. } => format!("Mixer: {driver} is LOST"),
        };
        let fill = self.status.ring_fill;

        ui.horizontal_wrapped(|ui| {
            part(ui, disk, disk_colour);
            if self.in_two_folders() {
                let words = |disk: &DiskStatus| match (&disk.state, disk.copy) {
                    (DiskState::Down { .. }, true) => ("Safety copy: NOT written", Some(theme::BRIGHT_RED)),
                    (DiskState::Down { .. }, false) => ("Main folder: NOT written", Some(theme::BRIGHT_RED)),
                    (DiskState::Behind, true) => ("Safety copy: disk is slow", Some(theme::AMBER)),
                    (DiskState::Behind, false) => ("Main folder: disk is slow", Some(theme::AMBER)),
                    (DiskState::Writing, true) => ("Safety copy: written", None),
                    (DiskState::Writing, false) => ("Main folder: written", None),
                };
                for (words, colour) in self.status.take.iter().flat_map(|take| &take.disks).map(words) {
                    part(ui, words.to_owned(), colour);
                }
            }
            let lost = format!("Lost audio: {}", text::lost_audio(lost_frames, gaps, rate));
            part(ui, lost, (lost_frames > 0).then_some(theme::AMBER));
            let device_colour = matches!(self.status.device, DeviceState::Lost { .. }).then_some(theme::BRIGHT_RED);
            part(ui, device, device_colour);
            part(ui, format!("Buffer: {:.0}% full", fill * 100.0), (fill > 0.5).then_some(theme::BRIGHT_RED));
            let last = match &self.status.last_take {
                Some(last) => {
                    let failed = last.status.failed.len();
                    let failed = if failed > 0 { format!(", {failed} files with errors") } else { String::new() };
                    format!("Last take: {}, {}{failed}", text::clock(last.status.elapsed), last.reason)
                }
                None => "Last take: none yet".to_owned(),
            };
            part(ui, last, None);
            // Only problems get a colour here; the light in the settings shows the rest.
            if self.link.is_some() {
                let (words, colour) = self.obs_light();
                part(ui, words, (colour == theme::BRIGHT_RED || colour == theme::AMBER).then_some(colour));
            }
        });
    }

    /// The running take has a safety copy.
    fn in_two_folders(&self) -> bool {
        self.status.take.as_ref().is_some_and(|take| take.disks.len() > 1)
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if self.quitting && self.silent_since.is_some() {
            Modal::new(Id::unique("finishing")).show(ctx, |ui| {
                ui.heading("The recorder does not answer");
                ui.label("The program closes by itself within about a minute. What was recorded stays on the disk,");
                ui.label("except for the last seconds.");
            });
        } else if self.quitting && self.status.take.is_none() && !self.status.unfinished.is_empty() {
            Modal::new(Id::unique("unfinished")).show(ctx, |ui| {
                ui.heading("One disk does not answer");
                ui.label("The recording is finished on the other disk. These files may be unfinished:");
                for folder in &self.status.unfinished {
                    ui.label(folder.display().to_string());
                }
                if ui.button("Close the program").clicked() {
                    self.unfinished_seen = true;
                }
            });
        } else if self.quitting {
            Modal::new(Id::unique("finishing")).show(ctx, |ui| {
                ui.heading("Finishing the files...");
                ui.label("The program closes by itself. Do not switch off the computer.");
            });
        } else if self.ask_close {
            let modal = Modal::new(Id::unique("close")).show(ctx, |ui| {
                ui.heading("A recording is running");
                ui.label("Stop the recording and close the program?");
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Keep recording").clicked() {
                        self.ask_close = false;
                    }
                    if ui.button("Stop and close").clicked() {
                        self.ask_close = false;
                        self.quitting = true;
                        if self.busy() {
                            self.user_stop();
                        }
                    }
                });
            });
            if modal.should_close() {
                self.ask_close = false;
            }
        }
        if self.about {
            let modal = Modal::new(Id::unique("about")).show(ctx, |ui| {
                ui.set_max_width(520.0);
                ui.heading("ntj-tf5-multicoder");
                ui.label(format!("Version {} ({})", env!("CARGO_PKG_VERSION"), env!("MULTICODER_COMMIT")));
                ui.label("Records every input of the mixer to one file per channel. Licence: Apache-2.0.");
                ui.label("This program uses LAME (https://lame.sourceforge.io), covered by the LGPL.");
                if cfg!(windows) {
                    ui.label("ASIO is a registered trademark of Steinberg Media Technologies GmbH.");
                }
                ui.label("Independent project, not affiliated with Yamaha or Steinberg.");
                if ui.button("Close").clicked() {
                    self.about = false;
                }
            });
            if modal.should_close() {
                self.about = false;
            }
        }
    }
}

fn folder_name(disk: &DiskStatus) -> &'static str {
    if disk.copy { "the safety copy" } else { "the main folder" }
}

/// Which folders do not have the whole take in one piece.
fn in_parts(take: &TakeStatus) -> String {
    let parts: Vec<&str> = take.disks.iter().filter(|disk| !disk.whole).map(folder_name).collect();
    match parts[..] {
        [] => String::new(),
        ["the safety copy"] => " The safety copy is not complete: use the main folder.".to_owned(),
        [_] => " The main folder is not complete: use the safety copy.".to_owned(),
        _ => " No folder is complete: use both.".to_owned(),
    }
}

/// A coloured line across the window. True when its button was clicked.
pub(super) fn banner(ui: &mut Ui, fill: Color32, ink: Color32, message: &str, button: Option<&str>) -> bool {
    let frame = Frame::new().fill(fill).inner_margin(8.0).corner_radius(4.0);
    frame
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let clicked = button.is_some_and(|label| ui.button(label).clicked());
                ui.add(egui::Label::new(RichText::new(message).size(19.0).strong().color(ink)).wrap());
                clicked
            })
            .inner
        })
        .inner
}

fn part(ui: &mut Ui, words: String, colour: Option<Color32>) {
    match colour {
        Some(colour) => ui.label(RichText::new(words).strong().color(colour)),
        None => ui.label(words),
    };
    ui.separator();
}
