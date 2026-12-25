//! Tells people who do not look at the window that something is wrong: through the system, with a tone, and on a phone.
//!
//! It only reads the state of the engine, on threads of its own: one watches, and each way has one, since each may hang.
//! Nothing here can reach the recording or the window, and it goes on when the window has failed.

mod judge;
mod phone;
mod system;
mod tone;

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::thread;
use std::time::{Duration, Instant};

pub use judge::{Facts, Level, Message, Watch};
pub use phone::{check as check_address, random_address};

use crate::engine::{DeviceState, Status};
use crate::settings::AlertSettings;

/// How often the threads look whether there is something to do.
const TICK: Duration = Duration::from_millis(200);
const POWER_EVERY: Duration = Duration::from_secs(5);
/// The window calls at least twice a second. If it does not for this long, it has failed or hangs.
const FACTS_VALID: Duration = Duration::from_secs(5);
const TONE_PAUSE: Duration = Duration::from_secs(1);
/// After a tone that could not be played.
const TONE_RETRY: Duration = Duration::from_secs(5);
/// Messages that wait for the network. The oldest go first.
const MOST_WAITING: usize = 5;
const TEST: Message = Message { level: Level::Notice, text: "This is a test. Alerts look like this." };

/// The ways to tell it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    System,
    Tone,
    Phone,
}

pub type Show = dyn FnMut(Option<&Message>) -> Result<(), String> + Send;
pub type Play = dyn FnMut(&str, &dyn Fn() -> bool) -> Result<(), String> + Send;

/// What the alerts get from outside, so that tests can stand in for it. Each error is a few words for the user.
pub struct Parts {
    pub on_battery: Box<dyn FnMut() -> bool + Send>,
    /// Shows a message of the system. `None`: all is over, take away what is left of it.
    pub show: Box<Show>,
    /// Plays the tone once, but not on the device with the given name. Ends early when the function says no.
    pub play: Box<Play>,
    pub timing: PhoneTiming,
}

#[derive(Debug, Clone, Copy)]
pub struct PhoneTiming {
    /// Pause after the first failure; it doubles up to `retry_max`.
    pub retry_first: Duration,
    pub retry_max: Duration,
    /// Nobody is helped by a message that is older.
    pub give_up: Duration,
}

impl Default for Parts {
    fn default() -> Self {
        Self {
            on_battery: Box::new(|| crate::platform::on_battery() == Some(true)),
            show: Box::new(|message| match message {
                Some(message) => system::show(message),
                None => {
                    system::clear();
                    Ok(())
                }
            }),
            play: Box::new(system::play),
            timing: PhoneTiming {
                retry_first: Duration::from_secs(2),
                retry_max: Duration::from_secs(60),
                give_up: Duration::from_secs(15 * 60),
            },
        }
    }
}

/// What the threads and the window share. Nobody holds the lock while waiting for anything.
#[derive(Default)]
struct Board {
    settings: AlertSettings,
    facts: Facts,
    facts_at: Option<Instant>,
    silence: bool,
    seen: bool,
    ringing: bool,
    /// The device that is recorded, as last known.
    recorded: String,
    to_show: VecDeque<Message>,
    /// A message was shown, and the trouble is not over.
    showing: bool,
    to_send: VecDeque<(Message, Instant)>,
    /// Messages that were taken out of the two lists and are on their way.
    under_way: usize,
    attention: Option<Level>,
    test_tone: bool,
    test_phone: bool,
    /// What came of the last try of each `Way`, in words.
    notes: [Option<String>; 3],
}

impl Board {
    fn tell(&mut self, message: Message, now: Instant) {
        if self.settings.system {
            self.to_show.push_back(message);
            if message.level != Level::Well {
                self.attention = Some(message.level);
            }
        }
        if self.settings.phone {
            self.to_send.push_back((message, now));
            while self.to_send.len() > MOST_WAITING {
                self.to_send.pop_front();
            }
        }
    }
}

/// A handle; every copy means the same alerts. The threads end when the last one is dropped.
#[derive(Clone, Default)]
pub struct Alerts(Arc<Mutex<Board>>);

fn lock(board: &Mutex<Board>) -> MutexGuard<'_, Board> {
    board.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Alerts {
    /// `status` gives the state of the engine, and `None` when the program is ending.
    pub fn start(&self, status: impl Fn() -> Option<Status> + Send + 'static, parts: Parts) {
        let Parts { mut on_battery, mut show, mut play, timing } = parts;
        let board = Arc::downgrade(&self.0);
        let mut watcher = Watcher { watch: Watch::default(), battery: false, asked: None };
        self.spawn("alerts", Way::System, move || watcher.step(&board, &status, &mut on_battery));
        let board = Arc::downgrade(&self.0);
        let mut shown = None;
        self.spawn("alert message", Way::System, move || show_step(&board, &mut show, &mut shown));
        let board = Arc::downgrade(&self.0);
        self.spawn("alert tone", Way::Tone, move || tone_step(&board, &mut play));
        let board = Arc::downgrade(&self.0);
        let mut phone = PhoneQueue { pause: timing.retry_first, next: None, timing };
        self.spawn("alert phone", Way::Phone, move || phone.step(&board));
    }

    /// Calls `step` again and again, also after a panic in it, until it says that the alerts are gone.
    fn spawn(&self, name: &str, way: Way, mut step: impl FnMut() -> Option<()> + Send + 'static) {
        let board = Arc::downgrade(&self.0);
        let work = move || {
            loop {
                match catch_unwind(AssertUnwindSafe(&mut step)) {
                    Ok(Some(())) => {}
                    Ok(None) => return,
                    Err(_) => {
                        let Some(board) = board.upgrade() else { return };
                        lock(&board).notes[way as usize] = Some("Internal error.".to_owned());
                    }
                }
                thread::sleep(TICK);
            }
        };
        if let Err(error) = thread::Builder::new().name(name.to_owned()).spawn(work) {
            lock(&self.0).notes[way as usize] = Some(format!("Alerts do not work: {error}"));
        }
    }

    pub fn set(&self, settings: AlertSettings) {
        let mut board = lock(&self.0);
        if !settings.phone {
            board.to_send.clear();
        }
        if settings != board.settings {
            // They were about the settings before.
            board.notes = Default::default();
        }
        board.settings = settings;
    }

    /// The window calls this all the time; that it does shows that there is one.
    pub fn look(&self, facts: Facts) {
        let mut board = lock(&self.0);
        (board.facts, board.facts_at) = (facts, Some(Instant::now()));
    }

    pub fn facts(&self) -> Facts {
        lock(&self.0).facts.clone()
    }

    /// The tone is on, or would be if it could be played.
    pub fn ringing(&self) -> bool {
        let board = lock(&self.0);
        board.ringing && board.settings.sound
    }

    /// Stops the tone until something new happens, or the trouble is told again.
    pub fn silence(&self) {
        let mut board = lock(&self.0);
        (board.silence, board.ringing) = (true, false);
    }

    /// The user has read that a recording ended by itself.
    pub fn seen(&self) {
        lock(&self.0).seen = true;
    }

    /// Tries one way, also when it is switched off.
    pub fn test(&self, way: Way) {
        let mut board = lock(&self.0);
        board.notes[way as usize] = None;
        match way {
            Way::System => {
                board.to_show.push_back(TEST);
                board.attention = Some(TEST.level);
            }
            Way::Tone => board.test_tone = true,
            Way::Phone => board.test_phone = true,
        }
    }

    pub fn note(&self, way: Way) -> Option<String> {
        lock(&self.0).notes[way as usize].clone()
    }

    /// Before the program ends: waits until what there is to tell is told, but only so long.
    pub fn deliver(&self, limit: Duration) {
        let since = Instant::now();
        // The threads may not have looked at the latest state yet.
        thread::sleep((TICK * 3).min(limit));
        let waits = |board: &Board| board.under_way > 0 || !board.to_show.is_empty() || !board.to_send.is_empty();
        while waits(&lock(&self.0)) && since.elapsed() < limit {
            thread::sleep(TICK);
        }
    }

    /// Whether the icon of the window is to flash or bounce now. Only the window can do that.
    pub fn take_attention(&self) -> Option<Level> {
        lock(&self.0).attention.take()
    }
}

struct Watcher {
    watch: Watch,
    battery: bool,
    asked: Option<Instant>,
}

impl Watcher {
    fn step(
        &mut self,
        board: &Weak<Mutex<Board>>,
        status: &dyn Fn() -> Option<Status>,
        on_battery: &mut dyn FnMut() -> bool,
    ) -> Option<()> {
        let board = board.upgrade()?;
        let now = Instant::now();
        if self.asked.is_none_or(|at| now.saturating_duration_since(at) >= POWER_EVERY) {
            self.asked = Some(now);
            self.battery = on_battery();
        }
        // Not while the board is locked: the window needs both.
        let status = status().unwrap_or_default();
        let mut board = lock(&board);
        let with_window = board.facts_at.is_some_and(|at| now.saturating_duration_since(at) < FACTS_VALID);
        let facts = if with_window {
            board.facts.clone()
        } else {
            Facts { format: board.facts.format, bitrate: board.facts.bitrate, ..Facts::default() }
        };
        if let DeviceState::Opening { driver } | DeviceState::Lost { driver, .. } = &status.device {
            board.recorded.clone_from(driver);
        } else if let DeviceState::Running(info) = &status.device {
            board.recorded.clone_from(&info.driver);
        }
        // Before the look, which may find something new.
        if std::mem::take(&mut board.silence) {
            self.watch.silence();
        }
        if std::mem::take(&mut board.seen) {
            self.watch.seen();
        }
        for message in self.watch.look(&status, &facts, self.battery, now) {
            board.tell(message, now);
        }
        board.ringing = self.watch.ringing(with_window, now);
        board.showing = !self.watch.calm();
        Some(())
    }
}

/// Takes back the count of `Board::under_way`, also after a panic. Not to be dropped while the board is locked.
struct UnderWay<'a>(&'a Mutex<Board>);

impl Drop for UnderWay<'_> {
    fn drop(&mut self) {
        lock(self.0).under_way -= 1;
    }
}

/// `shown` is when the last message was shown, unless it was taken away.
fn show_step(board: &Weak<Mutex<Board>>, show: &mut Show, shown: &mut Option<Instant>) -> Option<()> {
    /// The last message, that all is well or a test, stays for so long.
    const STAYS: Duration = Duration::from_secs(60);
    let board = board.upgrade()?;
    let (message, showing) = {
        let mut board = lock(&board);
        let message = board.to_show.pop_front();
        board.under_way += usize::from(message.is_some());
        (message, board.showing)
    };
    if let Some(message) = message {
        let _under_way = UnderWay(&board);
        let result = show(Some(&message));
        *shown = Some(Instant::now());
        lock(&board).notes[Way::System as usize] = result.err().map(|why| format!("No message was shown: {why}."));
    } else if !showing && shown.is_some_and(|at| at.elapsed() >= STAYS) {
        *shown = None;
        let _ = show(None);
    }
    Some(())
}

fn tone_step(board: &Weak<Mutex<Board>>, play: &mut Play) -> Option<()> {
    let board = board.upgrade()?;
    let wanted = |board: &Board| board.test_tone || (board.ringing && board.settings.sound);
    let recorded = {
        let board = lock(&board);
        if !wanted(&board) {
            return Some(());
        }
        board.recorded.clone()
    };
    let result = play(&recorded, &|| wanted(&lock(&board)));
    let pause = if result.is_ok() { TONE_PAUSE } else { TONE_RETRY };
    {
        let mut board = lock(&board);
        board.test_tone = false;
        board.notes[Way::Tone as usize] = result.err().map(|why| format!("The tone was not played: {why}."));
    }
    drop(board);
    thread::sleep(pause);
    Some(())
}

struct PhoneQueue {
    timing: PhoneTiming,
    pause: Duration,
    next: Option<Instant>,
}

impl PhoneQueue {
    fn step(&mut self, board: &Weak<Mutex<Board>>) -> Option<()> {
        let board = board.upgrade()?;
        let (test, address) = {
            let mut board = lock(&board);
            (std::mem::take(&mut board.test_phone), board.settings.address.clone())
        };
        let note = |words: Option<String>| lock(&board).notes[Way::Phone as usize] = words;
        if test {
            note(Some("Sending...".to_owned()));
            let result = phone::send(&address, &TEST, Duration::ZERO);
            if result.is_ok() {
                // What waits may go now.
                (self.pause, self.next) = (self.timing.retry_first, None);
            }
            note(Some(match result {
                Ok(()) => "The server has taken the test. Look at the phone.".to_owned(),
                Err(why) => format!("The test was not sent: {why}."),
            }));
        }
        if self.next.is_some_and(|at| Instant::now() < at) {
            return Some(());
        }
        let (message, since) = {
            let mut board = lock(&board);
            let Some(next) = board.to_send.pop_front() else { return Some(()) };
            board.under_way += 1;
            next
        };
        let _under_way = UnderWay(&board);
        if since.elapsed() >= self.timing.give_up {
            return Some(());
        }
        match phone::send(&address, &message, since.elapsed()) {
            Ok(()) => {
                (self.pause, self.next) = (self.timing.retry_first, None);
                note(None);
            }
            Err(why) => {
                self.next = Some(Instant::now() + self.pause);
                self.pause = (self.pause * 2).min(self.timing.retry_max);
                let mut board = lock(&board);
                // It may have been switched off, or newer ones may have taken its place.
                if board.settings.phone && board.to_send.len() < MOST_WAITING {
                    board.to_send.push_front((message, since));
                }
                board.notes[Way::Phone as usize] = Some(format!("An alert was not sent: {why}. Trying again."));
            }
        }
        Some(())
    }
}
