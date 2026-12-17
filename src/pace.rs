//! When the slow tick reaches the app (#526).
//!
//! Every message rebuilds, lays out and draws the whole window, even one
//! that changed nothing. So a tick once a second costs a full frame once a
//! second, while agents work for hours. Instead the app says when it next
//! needs a tick (`Pace::set`): soon while a shown time counts seconds or
//! something just changed, later when only minutes show. A timer off the UI
//! thread wakes once a second and lets a beat through only when it is due,
//! or when another thread left news for the app (`Sender`).

use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use iced::Subscription;

use crate::Message;

/// A beat this close to its due time goes through: the timer and the app
/// each run a little late now and then.
const SLACK: Duration = Duration::from_millis(400);

/// When the next tick must reach the app.
pub struct Pace {
    due: Mutex<Instant>,
    /// Another thread left something for the tick to read.
    news: AtomicBool,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            due: Mutex::new(Instant::now()),
            news: AtomicBool::new(false),
        }
    }
}

impl Pace {
    /// The next tick is needed at `due`, not before.
    pub fn set(&self, due: Instant) {
        *self.due.lock().unwrap_or_else(|e| e.into_inner()) = due;
    }

    /// Lets the next beat through, whenever it is due.
    pub fn wake(&self) {
        self.news.store(true, Ordering::Release);
    }

    /// Does the beat at `now` reach the app?
    pub fn take(&self, now: Instant) -> bool {
        let due = *self.due.lock().unwrap_or_else(|e| e.into_inner());
        let news = self.news.swap(false, Ordering::AcqRel);
        news || now + SLACK >= due
    }
}

/// One app has one pace: it names the timer, so the timer keeps running
/// across rebuilds.
#[derive(Clone)]
struct Handle(Arc<Pace>, Duration);

impl Hash for Handle {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (Arc::as_ptr(&self.0) as usize).hash(state);
        self.1.hash(state);
    }
}

/// A `Message::Beat` every `every`, but only when `pace` lets it through.
pub fn beats(pace: &Arc<Pace>, every: Duration) -> Subscription<Message> {
    Subscription::run_with(Handle(pace.clone(), every), |handle| {
        use iced::futures::stream::{self, StreamExt};

        let Handle(pace, every) = handle.clone();
        let mut timer = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        stream::unfold((timer, pace), |(mut timer, pace)| async move {
            loop {
                let now = timer.tick().await.into_std();
                if pace.take(now) {
                    return Some((Message::Beat, (timer, pace)));
                }
            }
        })
        .boxed()
    })
}

/// Like `mpsc::Sender`, and each message wakes the tick, so the app reads
/// it within a second as before.
pub struct Sender<T> {
    inner: mpsc::Sender<T>,
    pace: Arc<Pace>,
}

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            pace: self.pace.clone(),
        }
    }
}

impl<T> Sender<T> {
    pub fn send(&self, value: T) -> Result<(), mpsc::SendError<T>> {
        let sent = self.inner.send(value);
        self.pace.wake();
        sent
    }
}

/// A channel whose messages wake the tick of `pace`.
pub fn channel<T>(pace: &Arc<Pace>) -> (Sender<T>, mpsc::Receiver<T>) {
    let (inner, receiver) = mpsc::channel();
    let sender = Sender {
        inner,
        pace: pace.clone(),
    };
    (sender, receiver)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_beat_goes_through_only_when_due_or_woken() {
        let pace = Arc::new(Pace::default());
        let now = Instant::now();
        pace.set(now + Duration::from_secs(10));
        assert!(!pace.take(now));
        assert!(!pace.take(now + Duration::from_secs(9)));
        // The timer is a little early: still on time, but not much earlier
        // than the slack.
        assert!(!pace.take(now + Duration::from_millis(9_599)));
        assert!(pace.take(now + Duration::from_millis(9_600)));
        assert!(pace.take(now + Duration::from_millis(9_700)));
        assert!(pace.take(now + Duration::from_secs(11)));

        // News from another thread: the next beat goes through, once.
        let (tx, rx) = channel::<u8>(&pace);
        tx.clone().send(7).unwrap();
        assert!(pace.take(now));
        assert!(!pace.take(now));
        assert_eq!(rx.try_recv(), Ok(7));
    }
}
