//! Changes on their way to Google. A change shows on screen right away; here it waits for its
//! turn, so a later one can't overtake an earlier one. Without a connection the changes wait
//! until it's back, and when Google wants a new sign-in, until there is one.
//!
//! What was read from Google while a change was on its way may be from before it. So that isn't
//! shown, and is read again afterwards (`fresh`).

use crate::app::{Msg, Wait};
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

/// Stands for the list of calendars, where a calendar's id would be.
pub const LIST: &str = "";

/// How long to wait before trying again without a connection: this at first, then longer.
const WAIT: Duration = if cfg!(test) { Duration::from_millis(20) } else { Duration::from_secs(3) };
const WAIT_MOST: Duration = if cfg!(test) { Duration::from_millis(100) } else { Duration::from_secs(30) };
/// A new sign-in rings the bell; asking before that is no use.
const WAIT_FOR_SIGN_IN: Duration = Duration::from_secs(24 * 3600);

pub type Run = Box<dyn Fn() -> Msg + Send>;

struct Job {
    nr: u64,
    what: Vec<String>,
    run: Run,
}

/// Something that changes: a calendar, the tasks, or the list of calendars.
#[derive(Default)]
struct Place {
    on_the_way: usize,
    /// How many changes were done (or failed) so far.
    done: u64,
}

/// Wakes the thread that waits for a connection.
#[derive(Default)]
struct Bell {
    state: Mutex<Ring>,
    rung: Condvar,
}

#[derive(Default)]
struct Ring {
    again: bool,
    stop: bool,
}

impl Bell {
    fn ring(&self, stop: bool) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.again = true;
        s.stop |= stop;
        self.rung.notify_all();
    }

    /// Waits a while, or until someone rings. False: stop altogether.
    fn wait(&self, most: Duration) -> bool {
        let until = Instant::now() + most;
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while !s.again && !s.stop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            s = self.rung.wait_timeout(s, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        s.again = false;
        !s.stop
    }

    fn stopped(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).stop
    }
}

#[derive(Default)]
pub struct Changes {
    places: HashMap<String, Place>,
    queue: Option<mpsc::Sender<Job>>,
    bell: Arc<Bell>,
    /// So many were sent since the app was started.
    sent: u64,
    on_the_way: usize,
    /// They wait for a connection, or a sign-in.
    pub waiting: bool,
}

impl Changes {
    /// Sends one when those before it are done. It's about `what` (calendars). `run` can be
    /// called more than once, if it had to wait. Gives its number: the answer has it, too.
    pub fn add(&mut self, what: Vec<String>, tx: &mpsc::Sender<Msg>, ctx: &egui::Context, run: Run) -> u64 {
        for w in &what {
            self.places.entry(w.clone()).or_default().on_the_way += 1;
        }
        self.on_the_way += 1;
        self.sent += 1;
        let queue = self.queue.get_or_insert_with(|| {
            let (queue, jobs) = mpsc::channel();
            let (bell, tx, ctx) = (self.bell.clone(), tx.clone(), ctx.clone());
            crate::config::in_background(move || work(jobs, &bell, &tx, &ctx, WAIT));
            queue
        });
        let _ = queue.send(Job { nr: self.sent, what, run });
        self.sent
    }

    /// One is done, or failed.
    pub fn done(&mut self, what: &[String]) {
        for w in what {
            let p = self.places.entry(w.clone()).or_default();
            p.on_the_way = p.on_the_way.saturating_sub(1);
            p.done += 1;
        }
        self.on_the_way = self.on_the_way.saturating_sub(1);
        self.waiting = false;
    }

    /// How many are on their way.
    pub fn count(&self) -> usize {
        self.on_the_way
    }

    /// Some are about this one.
    pub fn busy(&self, what: &str) -> bool {
        self.places.get(what).is_some_and(|p| p.on_the_way > 0)
    }

    /// To be kept when something is read from Google, for `fresh`.
    pub fn mark(&self, what: &str) -> u64 {
        self.places.get(what).map_or(0, |p| p.done)
    }

    /// What was read is up to date: nothing was changed since `mark`.
    pub fn fresh(&self, what: &str, mark: u64) -> bool {
        !self.busy(what) && self.mark(what) == mark
    }

    /// There may be a connection again, or someone has signed in.
    pub fn try_again(&self) {
        self.bell.ring(false);
    }

    /// Forgets those that aren't done yet.
    pub fn stop(&mut self) {
        self.bell.ring(true);
        self.bell = Arc::default();
        self.queue = None;
        for p in self.places.values_mut().filter(|p| p.on_the_way > 0) {
            p.on_the_way = 0;
            p.done += 1;
        }
        self.on_the_way = 0;
        self.waiting = false;
    }
}

fn work(jobs: mpsc::Receiver<Job>, bell: &Bell, tx: &mpsc::Sender<Msg>, ctx: &egui::Context, first_wait: Duration) {
    for job in jobs {
        let mut wait = first_wait;
        let msg = loop {
            if bell.stopped() {
                return;
            }
            let msg = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (job.run)())).unwrap_or(Msg::Panicked);
            let Some(why) = msg.waits_for() else { break msg };
            let _ = tx.send(Msg::Waiting(why));
            ctx.request_repaint();
            if !bell.wait(if why == Wait::SignIn { WAIT_FOR_SIGN_IN } else { wait }) {
                return;
            }
            wait = (wait * 2).min(WAIT_MOST);
        };
        if bell.stopped() {
            return;
        }
        let _ = tx.send(Msg::Changed { nr: job.nr, what: job.what, msg: Box::new(msg) });
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn next(rx: &mpsc::Receiver<Msg>) -> Msg {
        rx.recv_timeout(Duration::from_secs(10)).expect("an answer")
    }

    fn offline() -> Msg {
        Msg::CalendarsChanged(Err(format!("{}: dns", crate::api::NO_CONNECTION)))
    }

    #[test]
    fn in_order_and_not_without_a_connection() {
        let (tx, rx) = mpsc::channel();
        let ctx = egui::Context::default();
        let bell = Arc::new(Bell::default());
        let (queue, jobs) = mpsc::channel();
        let b2 = bell.clone();
        let t = std::thread::spawn(move || work(jobs, &b2, &tx, &ctx, Duration::from_millis(5)));
        let log = Arc::new(Mutex::new(vec![]));
        let tries = Arc::new(AtomicUsize::new(0));
        for i in 0..5 {
            let (log, tries) = (log.clone(), tries.clone());
            let run = move || {
                // the connection is gone for a while in the middle
                if i == 2 && tries.fetch_add(1, Ordering::SeqCst) < 3 {
                    return offline();
                }
                log.lock().unwrap().push(i);
                if i == 3 { panic!("a bug") }
                if i == 4 { Msg::CalendarsChanged(Err("no".into())) } else { Msg::CalendarsChanged(Ok(String::new())) }
            };
            queue.send(Job { nr: i, what: vec!["a".into()], run: Box::new(run) }).unwrap();
        }
        let mut waits = 0;
        let mut done: Vec<&str> = vec![];
        while done.len() < 5 {
            match next(&rx) {
                Msg::Waiting(Wait::Connection) => waits += 1,
                Msg::Changed { nr, what, msg } => {
                    assert_eq!((nr, what), (done.len() as u64, vec!["a".to_string()]));
                    done.push(match *msg {
                        Msg::CalendarsChanged(Ok(_)) => "done",
                        Msg::CalendarsChanged(Err(_)) => "failed",
                        Msg::Panicked => "panicked",
                        _ => "?",
                    });
                }
                _ => panic!(),
            }
        }
        assert_eq!((waits, done), (3, vec!["done", "done", "done", "panicked", "failed"]));
        assert_eq!(*log.lock().unwrap(), [0, 1, 2, 3, 4]);
        // nobody waits for it any more
        queue.send(Job { nr: 5, what: vec![], run: Box::new(offline) }).unwrap();
        assert!(matches!(next(&rx), Msg::Waiting(_)));
        bell.ring(true);
        t.join().unwrap();
        assert!(rx.iter().all(|m| matches!(m, Msg::Waiting(_))));
    }

    #[test]
    fn what_was_read_before_a_change_is_old() {
        let (tx, rx) = mpsc::channel();
        let ctx = egui::Context::default();
        let mut c = Changes::default();
        let (a, b) = (c.mark("a"), c.mark("b"));
        assert!(c.fresh("a", a));
        c.add(vec!["a".into()], &tx, &ctx, Box::new(|| Msg::CalendarsChanged(Ok(String::new()))));
        assert!(c.busy("a") && !c.fresh("a", a) && c.fresh("b", b));
        assert_eq!(c.count(), 1);
        // read while it's on its way: also from before it, maybe
        let during = c.mark("a");
        let Msg::Changed { what, .. } = next(&rx) else { panic!() };
        c.done(&what);
        assert!(!c.busy("a") && !c.fresh("a", a) && !c.fresh("a", during));
        assert!(c.fresh("a", c.mark("a")));
        assert_eq!(c.count(), 0);
        c.add(vec!["b".into()], &tx, &ctx, Box::new(|| Msg::CalendarsChanged(Ok(String::new()))));
        c.stop();
        assert!(!c.busy("b") && !c.fresh("b", b) && c.count() == 0);
    }
}
