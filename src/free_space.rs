//! Free disk space, asked on a thread of its own: a network drive that has gone answers only after many seconds.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread;

pub type Ask = Arc<dyn Fn(&Path) -> Option<u64> + Send + Sync>;

pub struct FreeSpace {
    ask: Ask,
    running: Option<(PathBuf, Receiver<Option<u64>>)>,
}

impl FreeSpace {
    pub fn new(ask: Ask) -> Self {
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

    /// The answer to the last question, once: the path and the free bytes, `None` when unknown.
    pub fn answer(&mut self) -> Option<(PathBuf, Option<u64>)> {
        let free = match self.running.as_ref()?.1.try_recv() {
            Ok(free) => free,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => None,
        };
        self.running.take().map(|(path, _)| (path, free))
    }
}
