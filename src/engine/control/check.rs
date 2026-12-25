//! A check: recorded like a take, but never shown or remembered as one. It gives way to a take at once, so nothing here
//! waits.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::super::pump::PumpCmd;
use super::super::take::{Beginning, Losses, Take};
use super::super::{CheckStatus, CheckTake, MIN_FREE_TO_START, Meters, Origin, TakeConfig, lock};
use super::{Control, Session};
use crate::platform::KeepAwake;
use crate::sink::TrackSpec;

/// A device that is too slow, or a disk that takes nothing, must not make a check go on for ever.
const GRACE: Duration = Duration::from_secs(15);

pub(super) struct Check {
    stage: Stage,
    begun: Begun,
    pub found: CheckTake,
}

/// The stream when the check began: frames that had arrived, and those that were lost.
#[derive(Clone, Copy)]
struct Begun {
    at: Instant,
    frames: u64,
    losses: Losses,
}

impl Begun {
    fn now(session: &Session) -> Self {
        Self { at: Instant::now(), frames: session.stats.frames.load(Ordering::Relaxed), losses: session.losses() }
    }

    /// Takes over what the device has delivered since then.
    fn measure(self, found: &mut CheckTake, session: &Session, meters: &Meters) {
        let now = Self::now(session);
        let lost = |losses: Losses| losses.0 + losses.1;
        found.took = now.at - self.at;
        found.lost = lost(now.losses).saturating_sub(lost(self.losses));
        found.delivered = now.frames.saturating_sub(self.frames) + found.lost;
        found.real_rate = session.pace.real_rate;
        found.peaks = found.config.tracks.iter().map(|track| meters.highest(track.input)).collect();
    }
}

enum Stage {
    Opening(Beginning),
    Running(Take),
    /// Since then.
    Finishing(Take, Instant),
}

impl Check {
    pub fn status(&self) -> CheckStatus {
        let length = self.found.length;
        let (elapsed, finishing) = match &self.stage {
            Stage::Opening(_) => (Duration::ZERO, false),
            Stage::Running(take) => (take.progress.elapsed().min(length), false),
            Stage::Finishing(..) => (length, true),
        };
        CheckStatus { length, elapsed, finishing }
    }

    pub fn take(&mut self) -> Option<&mut Take> {
        if let Stage::Running(take) = &mut self.stage { Some(take) } else { None }
    }
}

impl Control {
    pub(super) fn start_check(&mut self, config: TakeConfig, length: Duration) {
        if self.take.is_some() || self.waiting.is_some() || self.check.is_some() {
            return;
        }
        let mut found = CheckTake {
            length,
            driver: self.driver.clone(),
            no_audio: None,
            not_written: None,
            sample_rate: 0,
            real_rate: None,
            delivered: 0,
            took: Duration::ZERO,
            lost: 0,
            stumbled: false,
            peaks: vec![None; config.tracks.len()],
            frames: 0,
            folders: Vec::new(),
            awake: None,
            warnings: Vec::new(),
            config: config.clone(),
        };
        let Some(session) = self.session.as_ref().filter(|session| session.blocks > 0) else {
            found.no_audio = Some("the device delivers no audio".into());
            return self.check_is_over(found);
        };
        found.sample_rate = session.info.sample_rate;
        // What the check writes must not be missing for the start of a take. Both folders may be on one disk.
        let (format, bitrate) = (config.format, config.bitrate);
        let spec = TrackSpec { format, bitrate, sample_rate: found.sample_rate };
        let files = config.tracks.len() * if config.copy.is_some() { 2 } else { 1 };
        let min_free = MIN_FREE_TO_START + (length + GRACE).as_secs() * spec.bytes_per_second() * files as u64;
        match Beginning::new(config, Origin::User, &session.info, &self.parts, min_free, &self.left, true) {
            Ok(beginning) => {
                self.check = Some(Check { stage: Stage::Opening(beginning), begun: Begun::now(session), found });
            }
            Err(e) => {
                found.not_written = Some(e);
                self.check_is_over(found);
            }
        }
    }

    fn check_is_over(&mut self, mut found: CheckTake) {
        found.awake = self.awake.as_ref().and_then(KeepAwake::works);
        self.last_check = Some(Arc::new(found));
    }

    /// Leaves everything as it is and throws it away. Returns at once, whatever the disks do.
    pub(super) fn break_off_check(&mut self) {
        let Some(check) = self.check.take() else { return };
        match check.stage {
            Stage::Opening(beginning) => beginning.abandon(&mut self.left),
            Stage::Running(take) => take.throw_away(false, &mut self.left),
            Stage::Finishing(take, since) => {
                take.throw_away(since.elapsed() >= self.parts.timing.stuck, &mut self.left);
            }
        }
        if let Some(session) = &self.session {
            // A pump that is gone has nothing to end.
            let _ = session.pump.send(PumpCmd::Stop { until: 0, lost: 0 });
        }
    }

    /// Before the device is closed, which waits for the pump: that must not wait for a disk.
    pub(super) fn check_loses_the_device(&mut self, reason: &str) {
        let Some(Check { stage, begun, mut found }) = self.check.take() else { return };
        let stage = match stage {
            Stage::Opening(beginning) => {
                beginning.abandon(&mut self.left);
                found.no_audio = Some(reason.to_owned());
                return self.check_is_over(found);
            }
            Stage::Running(take) => {
                found.no_audio = Some(reason.to_owned());
                self.end_of_audio(&take, begun, &mut found);
                Stage::Finishing(take, Instant::now())
            }
            finishing => finishing,
        };
        if let Stage::Finishing(take, _) = &stage {
            take.let_go();
        }
        self.check = Some(Check { stage, begun, found });
    }

    /// Asks for the end of the files. Nothing waits for them.
    fn end_of_audio(&self, take: &Take, begun: Begun, found: &mut CheckTake) {
        let Some(session) = &self.session else { return };
        begun.measure(found, session, &lock(&self.shared.meters));
        let (until, losses) = (session.stats.frames.load(Ordering::Relaxed), session.losses());
        take.end("the check is over", losses);
        // A pump that is gone has dropped its end already.
        let _ = session.pump.send(PumpCmd::Stop { until, lost: losses.0 + losses.1 });
    }

    pub(super) fn watch_check(&mut self) {
        let Some(Check { stage, mut begun, mut found }) = self.check.take() else { return };
        let leave = self.parts.timing.leave;
        let stage = match stage {
            Stage::Opening(mut beginning) => {
                if beginning.ready() {
                    match self.begin_check(beginning) {
                        Ok((take, now)) => {
                            begun = now;
                            Stage::Running(take)
                        }
                        Err(e) => {
                            found.not_written = Some(e);
                            return self.check_is_over(found);
                        }
                    }
                } else if begun.at.elapsed() >= leave {
                    beginning.abandon(&mut self.left);
                    found.not_written = Some("the disk does not answer".into());
                    return self.check_is_over(found);
                } else {
                    Stage::Opening(beginning)
                }
            }
            Stage::Running(mut take) => {
                take.sample();
                found.warnings.extend(take.take_warning());
                let losses = self.session.as_ref().map(Session::losses).unwrap_or_default();
                let fault = take.watch(&self.parts, losses, &mut self.left, &mut None);
                found.not_written = fault.map(|fault| fault.text().to_owned());
                let over = take.progress.elapsed() >= found.length || begun.at.elapsed() >= found.length + GRACE;
                if over || fault.is_some() {
                    self.end_of_audio(&take, begun, &mut found);
                    Stage::Finishing(take, Instant::now())
                } else {
                    Stage::Running(take)
                }
            }
            Stage::Finishing(mut take, since) => {
                if take.look_at_the_end(since) || since.elapsed() >= leave {
                    take.let_go();
                    found.warnings.extend(take.take_warning());
                    found.frames = take.progress.frames.load(Ordering::Relaxed);
                    found.folders = take.check_over(since, &mut self.left);
                    return self.check_is_over(found);
                }
                Stage::Finishing(take, since)
            }
        };
        self.check = Some(Check { stage, begun, found });
    }

    fn begin_check(&self, beginning: Beginning) -> Result<(Take, Begun), String> {
        let (mut take, feed) = beginning.finish()?;
        let Some(session) = &self.session else { return Err("the device is gone".into()) };
        lock(&self.shared.meters).start_of_check();
        let begun = Begun::now(session);
        take.count_from(begun.losses);
        session.pump.send(PumpCmd::Start(feed)).map_err(|_| "internal error in the audio thread")?;
        Ok((take, begun))
    }
}
