//! The check before the service: its button, what is said while it runs, and its report.

use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Button, Color32, Frame, RichText, ScrollArea, Ui};

use super::{App, DOUBLE_CLICK_GUARD, theme};
use crate::check::{Around, Checker, Grade, LENGTH, Report, WHAT_TO_DO};
use crate::engine::{CheckTake, Command, Origin, Status, TakeConfig, Track};

/// What the window knows about checks.
#[derive(Default)]
pub(super) struct Check {
    /// The last one of the engine that was looked at.
    seen: Option<Arc<CheckTake>>,
    asked: Option<Instant>,
    /// Reads the files back.
    checker: Option<Checker>,
    /// And when it was ready.
    report: Option<(Report, Instant)>,
}

impl Check {
    pub fn new(status: &Status) -> Self {
        Self { seen: status.last_check.clone(), ..Self::default() }
    }

    /// A take begins: a check that is not over is given up, and a report is about the time before.
    pub fn forget(&mut self) {
        self.checker = None;
        self.report = None;
    }
}

impl App {
    /// The engine runs a check. Its recording can be broken off at any time.
    pub(super) fn checking(&self) -> bool {
        self.status.check.is_some()
    }

    /// What is ticked and set now.
    pub(super) fn config(&self) -> Option<TakeConfig> {
        let tracks = (self.settings.channels.iter().take(self.inputs).enumerate())
            .filter(|(_, channel)| channel.ticked)
            .map(|(input, channel)| Track { input, name: channel.name.clone() })
            .collect();
        let (format, bitrate) = (self.settings.format, self.settings.bitrate);
        Some(TakeConfig { folder: self.folder()?, copy: self.settings.copy_folder.clone(), tracks, format, bitrate })
    }

    /// Takes over what became of a check.
    pub(super) fn observe_check(&mut self, now: Instant) {
        if let Some(take) = &self.status.last_check
            && !self.check.seen.as_ref().is_some_and(|seen| Arc::ptr_eq(seen, take))
        {
            let around =
                Around { on_battery: (self.env.on_battery)(), obs: self.link.as_ref().map(|link| link.state()) };
            // A take that was asked for meanwhile gives it up below, which deletes its files.
            self.check.checker = Some(Checker::start(take.clone(), around, self.env.disk.clone()));
            self.check.seen = Some(take.clone());
        }
        if self.busy() {
            self.check.forget();
        }
        if let Some(report) = self.check.checker.as_ref().and_then(Checker::answer) {
            self.check.checker = None;
            self.check.report = Some((report, now));
        }
    }

    /// Before the words under the state. `can` says that a recording could start.
    pub(super) fn check_button(&mut self, ui: &mut Ui, can: bool) {
        let now = (self.env.now)();
        if self.checking() {
            // The second click of a double click on the button that was here.
            let twice = self.check.asked.is_some_and(|t| now.saturating_duration_since(t) < DOUBLE_CLICK_GUARD);
            if ui.button("End the check").clicked() && !twice {
                self.recorder.send(Command::Stop { origin: Origin::User });
            }
        } else if can
            && self.check.checker.is_none()
            && ui.button("Check (1 minute)").clicked()
            && let Some(config) = self.config()
        {
            self.check.forget();
            self.check.asked = Some(now);
            // The names in the report are those that are found again.
            self.flush();
            self.recorder.send(Command::Check { config, length: LENGTH });
        }
    }

    /// The state words during a check.
    pub(super) fn check_words(&self) -> Option<String> {
        if let Some(check) = &self.status.check
            && !check.finishing
        {
            let left = check.length.saturating_sub(check.elapsed).as_secs_f64().ceil();
            return Some(format!("{left} s left. {WHAT_TO_DO} RECORD starts a recording at any time."));
        }
        let reads = self.checking() || self.check.checker.is_some();
        reads.then(|| "Reading the files back. RECORD starts a recording at any time.".to_owned())
    }

    /// The report stays until it is closed or a take starts.
    pub(super) fn check_report(&mut self, ui: &mut Ui) {
        let Some((report, at)) = &self.check.report else { return };
        let age = (self.env.now)().saturating_duration_since(*at);
        let current = self.config().as_ref() == Some(&report.config) && self.driver == report.driver;
        let mut close = false;
        Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                let headline = RichText::new(report.headline()).size(24.0).strong();
                ui.label(headline.color(colour(report.overall())));
                ui.label(format!("Checked {}.", ago(age)));
                close = ui.add(Button::new("Close the report")).clicked();
            });
            if !current {
                let words = "The settings have changed since then: check again.";
                ui.label(RichText::new(words).strong().color(theme::AMBER));
            }
            if !report.kept.is_empty() {
                let folders: Vec<String> = report.kept.iter().map(|f| f.display().to_string()).collect();
                let words = format!("The files of the check are in {}. Delete them later.", folders.join(" and "));
                ui.add(egui::Label::new(words).wrap());
            }
            // The strips stay in sight.
            let height = (ui.available_height() * 0.6).max(120.0);
            ScrollArea::vertical().id_salt("report").max_height(height).show(ui, |ui| {
                for point in &report.points {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(point.grade.word()).strong().color(colour(point.grade)));
                        ui.label(RichText::new(format!("{}:", point.title)).strong());
                        ui.label(&point.text);
                    });
                }
            });
        });
        if close {
            self.check.report = None;
        }
    }
}

fn colour(grade: Grade) -> Color32 {
    match grade {
        Grade::Good => theme::GREEN,
        Grade::Unknown | Grade::Look => theme::AMBER,
        Grade::Bad => theme::BRIGHT_RED,
    }
}

fn ago(age: Duration) -> String {
    match (age.as_secs() / 3600, age.as_secs() / 60) {
        (0, 0) => "just now".to_owned(),
        (0, 1) => "1 minute ago".to_owned(),
        (0, minutes) => format!("{minutes} minutes ago"),
        (1, _) => "1 hour ago".to_owned(),
        (hours, _) => format!("{hours} hours ago"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_age_is_written_for_people() {
        let ago = |seconds| super::ago(Duration::from_secs(seconds));
        assert_eq!(ago(59), "just now");
        assert_eq!(ago(119), "1 minute ago");
        assert_eq!(ago(25 * 60), "25 minutes ago");
        assert_eq!(ago(2 * 3600 - 1), "1 hour ago");
        assert_eq!(ago(30 * 3600), "30 hours ago");
    }
}
