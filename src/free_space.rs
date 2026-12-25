//! What is asked about a disk, on a thread of its own: a network drive that has gone answers only after many seconds.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread;

pub type Ask<T> = Arc<dyn Fn(&Path) -> T + Send + Sync>;

pub struct FreeSpace<T> {
    ask: Ask<T>,
    running: Option<(PathBuf, Receiver<T>)>,
}

impl<T: Default + Send + 'static> FreeSpace<T> {
    pub fn new(ask: Ask<T>) -> Self {
        Self { ask, running: None }
    }

    /// Asks for the disk of `path`, unless an earlier question is still open.
    pub fn check(&mut self, path: &Path) {
        if self.running.is_some() {
            return;
        }
        let (send, receive) = channel();
        let (ask, asked) = (self.ask.clone(), path.to_owned());
        let thread = thread::Builder::new().name("free space".into()).spawn(move || {
            // Fails only when nobody waits any more.
            let _ = send.send(ask(&asked));
        });
        if thread.is_ok() {
            self.running = Some((path.to_owned(), receive));
        }
    }

    /// The answer to the last question, once, with its path. A question that failed has the default answer.
    pub fn answer(&mut self) -> Option<(PathBuf, T)> {
        let answer = match self.running.as_ref()?.1.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => T::default(),
        };
        self.running.take().map(|(path, _)| (path, answer))
    }
}
