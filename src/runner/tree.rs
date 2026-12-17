//! One agent's tool and everything it starts (git, cargo, node, shells), so
//! that stopping the agent leaves nothing behind.
//!
//! - Windows: a job object. It also ends the tree when the app dies.
//! - macOS and Linux: a process group, plus the descendants that left it.
//!   Neither ends with a crashed app; the next start does (see `leftovers`).
//!
//! Stopping on macOS and Linux is gentle first: the tree gets SIGTERM and is
//! killed only if it is still there after `GRACE`. That wait happens on a
//! thread of its own. Windows has no such signal for a process without a
//! window or a console of ours, and a tool given a grace would only keep
//! writing files, so there the job is terminated at once.

use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::process::{Child, Command};

use super::leftovers;

#[cfg(unix)]
pub(super) use platform::end;

/// How long a tool has to end by itself before it is killed.
const GRACE: Duration = Duration::from_secs(2);

#[cfg_attr(windows, allow(dead_code))]
struct ReadingOver(std::sync::Weak<Mutex<Inner>>);

#[cfg_attr(windows, allow(dead_code))]
impl Drop for ReadingOver {
    /// Frees the slot for the next reading; a no-op after `update`.
    fn drop(&mut self) {
        if let Some(tree) = self.0.upgrade() {
            tree.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .cpu
                .fail();
        }
    }
}

/// How seldom the process list is read for CPU time (macOS and Linux).
#[cfg(unix)]
const CPU_EVERY: Duration = Duration::from_secs(30);

/// How long closing the app waits for stopped trees.
const EXIT_CAP: Duration = Duration::from_secs(5);

/// Trees that were dropped alive and are being killed on a thread of their own.
static DETACHED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The trees that are being stopped right now.
static STOPPING: Mutex<Vec<Tree>> = Mutex::new(Vec::new());

fn stopping() -> MutexGuard<'static, Vec<Tree>> {
    STOPPING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Waits until none of these trees has anything running.
pub async fn ended(trees: Vec<Tree>) {
    while !trees.iter().all(Tree::gone) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// For tests: the tree counts as being stopped until this is dropped.
#[cfg(test)]
pub(crate) fn pretend_stopping(tree: &Tree) -> impl Sized + use<> {
    Stopping::new(tree.clone(), None)
}

/// A stream that starts `next` only once these trees are gone.
pub fn after<S>(
    earlier: Vec<Tree>,
    next: impl FnOnce() -> S + Send + 'static,
) -> impl iced::futures::Stream<Item = S::Item>
where
    S: iced::futures::Stream + Send + 'static,
{
    use iced::futures::StreamExt;
    iced::futures::stream::once(async move {
        ended(earlier).await;
        next()
    })
    .flatten()
}

/// Waits until every tree being stopped is gone, but never longer than
/// `EXIT_CAP`: what still runs then is killed.
pub async fn all_ended() {
    all_ended_within(EXIT_CAP).await;
}

/// One deadline for both waits: the stopping trees, then the kills that
/// run on threads of their own.
async fn all_ended_within(longest: Duration) {
    let until = tokio::time::Instant::now() + longest;
    let trees = stopping().clone();
    ended_until(trees, until).await;
    while DETACHED.load(std::sync::atomic::Ordering::SeqCst) > 0
        && tokio::time::Instant::now() < until
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn ended_within(trees: Vec<Tree>, longest: Duration) {
    ended_until(trees, tokio::time::Instant::now() + longest).await;
}

async fn ended_until(trees: Vec<Tree>, until: tokio::time::Instant) {
    if tokio::time::timeout_at(until, ended(trees.clone()))
        .await
        .is_err()
    {
        trees.iter().for_each(Tree::force);
    }
}

/// Marks a tree as being stopped for as long as it lives, so the mark goes
/// away also when the stop panics or never starts.
struct Stopping(Tree);

impl Stopping {
    fn new(tree: Tree, root: Option<platform::Root>) -> Stopping {
        let mut inner = tree.lock();
        inner.stopping = true;
        inner.root = root;
        drop(inner);
        stopping().push(tree.clone());
        Stopping(tree)
    }
}

impl Drop for Stopping {
    fn drop(&mut self) {
        let mut inner = self.0.lock();
        // The next start no longer has to end this tree.
        inner.note = None;
        inner.stopping = false;
        inner.root = None;
        drop(inner);
        stopping().retain(|tree| !Arc::ptr_eq(&tree.0, &self.0.0));
    }
}

/// A handle shared by the app, which kills, and the turn, which spawns.
/// Dropping the last handle kills the tree too, unless it was released.
#[derive(Clone, Default)]
pub struct Tree(Arc<Mutex<Inner>>);

#[derive(Default)]
struct Inner {
    killed: bool,
    /// Killed, but not all of it has ended yet.
    stopping: bool,
    /// What `force` needs while the stop runs.
    root: Option<platform::Root>,
    held: Option<platform::Held>,
    /// Adds up the CPU time of processes that come and go (macOS and Linux).
    #[cfg_attr(windows, allow(dead_code))]
    cpu: cpu::Counter,
    /// For the next start, should the app die now. Dropped after `held`.
    note: Option<leftovers::Note>,
}

impl Tree {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts the tool as the root of this tree. The lock is held meanwhile,
    /// so a `kill` that comes during the spawn waits and then ends it.
    pub fn spawn(&self, command: &mut Command) -> io::Result<Child> {
        let mut inner = self.lock();
        if inner.killed {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped"));
        }
        let (child, held) = platform::spawn(command)?;
        inner.held = Some(held);
        inner.note = leftovers::note(child.id());
        Ok(child)
    }

    /// Whether both handles are the same tree.
    pub fn same(&self, other: &Tree) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Ends the whole tree and returns at once; `ended` tells when it is
    /// gone. Nothing can be spawned in it afterwards.
    pub fn kill(&self) {
        self.kill_on(std::thread::Builder::new());
    }

    fn kill_on(&self, thread: std::thread::Builder) {
        let mut inner = self.lock();
        inner.killed = true;
        let Some(mut held) = inner.held.take() else {
            return;
        };
        drop(inner);
        let done = Stopping::new(self.clone(), Some(held.root()));
        // If no thread can be had, the closure is dropped: that kills the
        // tree at once and clears the mark.
        let _ = thread.spawn(move || {
            let _done = done;
            held.stop(GRACE);
        });
    }

    /// Kills without grace what a stop has not finished with yet.
    fn force(&self) {
        let root = self.lock().root.clone();
        if let Some(root) = root {
            platform::force(&root);
        }
    }

    /// Whether nothing is left of a kill still to finish.
    pub fn gone(&self) -> bool {
        !self.lock().stopping
    }

    /// How much CPU the tree has used so far, where the system tells. Only
    /// a rise matters: it shows something in the tree is working. Never
    /// waits: no reading this time if the tree is busy being spawned.
    #[cfg(windows)]
    pub fn cpu_time(&self) -> Option<Duration> {
        self.try_lock()?.held.as_ref()?.cpu_time()
    }

    /// The same on macOS and Linux, from the process list. The reading is
    /// made on a thread of its own, at most once per `CPU_EVERY`, and this
    /// returns the last one; the tree's lock is not held while `ps` runs.
    #[cfg(unix)]
    pub fn cpu_time(&self) -> Option<Duration> {
        let mut inner = self.try_lock()?;
        let total = inner.cpu.total();
        let now = std::time::Instant::now();
        if inner.cpu.due(now, CPU_EVERY)
            && let Some(group) = inner.held.as_ref().map(platform::Held::group)
        {
            inner.cpu.begin(now);
            drop(inner);
            let weak = Arc::downgrade(&self.0);
            let job = move || {
                // However this ends, even in a panic, the reading is over.
                let _over = ReadingOver(weak.clone());
                let list = platform::read_cpu(group);
                // The tree may be gone by now: then nobody wants the answer.
                if let Some(tree) = weak.upgrade() {
                    let mut inner = tree.lock().unwrap_or_else(PoisonError::into_inner);
                    if let Some(list) = list {
                        inner.cpu.update(&list);
                    }
                }
            };
            if std::thread::Builder::new().spawn(job).is_err() {
                self.lock().cpu.fail();
            }
        }
        total
    }

    /// The lock, unless someone holds it.
    fn try_lock(&self) -> Option<MutexGuard<'_, Inner>> {
        match self.0.try_lock() {
            Ok(guard) => Some(guard),
            Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    }

    /// The tool ended by itself: what it left running on purpose stays.
    pub fn release(&self) {
        let mut inner = self.lock();
        if let Some(held) = inner.held.take() {
            held.release();
        }
        inner.note = None;
    }
}

/// CPU time of a tree from the process list (macOS and Linux). The pieces
/// are plain functions so that they are tested on every system.
#[cfg_attr(windows, allow(dead_code))]
mod cpu {
    use std::collections::BTreeMap;
    use std::time::{Duration, Instant};

    /// Adds up how much each process rose between two readings. A process
    /// counts only if both readings have it, so one missed for a reading and
    /// seen again does not count twice, and a new one starts at no rise.
    #[derive(Default)]
    pub struct Counter {
        /// By pid and start time: a pid that a new process took over is
        /// another process.
        last: BTreeMap<(i32, String), Duration>,
        rises: Duration,
        read_at: Option<Instant>,
        reading: bool,
        any: bool,
    }

    impl Counter {
        /// The total rise so far; none before the first reading is in.
        pub fn total(&self) -> Option<Duration> {
            self.any.then_some(self.rises)
        }

        /// A new reading may start: none runs (each one ends by itself, as
        /// `ps` is killed after its deadline), and the last is old enough.
        pub fn due(&self, now: Instant, every: Duration) -> bool {
            !self.reading
                && self
                    .read_at
                    .is_none_or(|at| now.saturating_duration_since(at) >= every)
        }

        pub fn begin(&mut self, now: Instant) {
            self.reading = true;
            self.read_at = Some(now);
        }

        /// The reading failed: what is known stays as it was.
        pub fn fail(&mut self) {
            self.reading = false;
        }

        pub fn update(&mut self, now: &[(i32, String, Duration)]) {
            for (pid, started, time) in now {
                if let Some(old) = self.last.get(&(*pid, started.clone())) {
                    self.rises += time.saturating_sub(*old);
                }
            }
            self.last = now
                .iter()
                .map(|(pid, started, time)| ((*pid, started.clone()), *time))
                .collect();
            self.reading = false;
            self.any = true;
        }
    }

    /// `[[dd-]hh:]mm:ss[.ff]`, as `ps` writes CPU time.
    pub fn parse_time(text: &str) -> Option<Duration> {
        let (days, rest) = match text.split_once('-') {
            Some((days, rest)) => (days.parse::<u64>().ok()?, rest),
            None => (0, text),
        };
        let mut seconds = 0.0_f64;
        for part in rest.split(':') {
            seconds = seconds * 60.0 + part.parse::<f64>().ok()?;
        }
        Some(Duration::from_secs_f64(seconds + (days * 86_400) as f64))
    }

    /// One line of the process list.
    pub type Line = (i32, i32, i32, Duration, String);

    /// The pid and CPU time of the group's members and all they started,
    /// from `(pid, parent, group, cpu, start)` lines.
    pub fn of_tree(list: &[Line], group: i32) -> Vec<(i32, String, Duration)> {
        let mut ours: Vec<i32> = list.iter().filter(|p| p.2 == group).map(|p| p.0).collect();
        loop {
            let before = ours.len();
            for p in list {
                if ours.contains(&p.1) && !ours.contains(&p.0) {
                    ours.push(p.0);
                }
            }
            if ours.len() == before {
                break;
            }
        }
        list.iter()
            .filter(|p| ours.contains(&p.0))
            .map(|p| (p.0, p.4.clone(), p.3))
            .collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const SECOND: Duration = Duration::from_secs(1);

        #[test]
        fn ps_times_are_read() {
            assert_eq!(parse_time("00:00:12"), Some(12 * SECOND));
            assert_eq!(parse_time("1:02.50"), Some(Duration::from_millis(62_500)));
            assert_eq!(parse_time("1-02:03:04"), Some(Duration::from_secs(93_784)));
            assert_eq!(parse_time("x"), None);
        }

        fn line(pid: i32, parent: i32, group: i32, cpu: Duration, start: &str) -> Line {
            (pid, parent, group, cpu, start.to_owned())
        }

        fn at(pid: i32, start: &str, cpu: Duration) -> (i32, String, Duration) {
            (pid, start.to_owned(), cpu)
        }

        #[test]
        fn the_tree_is_the_group_and_what_it_started() {
            let list = [
                line(10, 1, 10, SECOND, "a"),
                line(11, 10, 10, SECOND, "b"),
                line(12, 11, 12, 2 * SECOND, "c"),
                line(20, 1, 20, 9 * SECOND, "d"),
            ];
            let found = of_tree(&list, 10);
            assert_eq!(
                found,
                vec![
                    at(10, "a", SECOND),
                    at(11, "b", SECOND),
                    at(12, "c", 2 * SECOND)
                ]
            );
        }

        #[test]
        fn a_process_seen_again_after_a_miss_is_no_rise() {
            let mut counter = Counter::default();
            assert_eq!(counter.total(), None);
            counter.update(&[at(1, "a", 10 * SECOND), at(2, "b", 5 * SECOND)]);
            assert_eq!(counter.total(), Some(Duration::ZERO));
            // Process 2 is missed once.
            counter.update(&[at(1, "a", 12 * SECOND)]);
            assert_eq!(counter.total(), Some(2 * SECOND));
            // It is back with the same CPU time: nothing rose.
            counter.update(&[at(1, "a", 12 * SECOND), at(2, "b", 5 * SECOND)]);
            assert_eq!(counter.total(), Some(2 * SECOND));
            // A new process is no rise; a real rise is.
            counter.update(&[
                at(1, "a", 12 * SECOND),
                at(2, "b", 6 * SECOND),
                at(3, "c", 30 * SECOND),
            ]);
            assert_eq!(counter.total(), Some(3 * SECOND));
        }

        #[test]
        fn a_reused_pid_is_another_process() {
            let mut counter = Counter::default();
            counter.update(&[at(7, "Mon 10:00:00", 2 * SECOND)]);
            // Pid 7 ended and a new process took it; it already used more.
            counter.update(&[at(7, "Mon 10:05:00", 40 * SECOND)]);
            assert_eq!(counter.total(), Some(Duration::ZERO));
            // The new one then really works.
            counter.update(&[at(7, "Mon 10:05:00", 43 * SECOND)]);
            assert_eq!(counter.total(), Some(3 * SECOND));
        }

        #[test]
        fn the_guard_frees_the_slot_also_in_a_panic() {
            use super::super::{ReadingOver, Tree};
            use std::sync::Arc;
            let tree = Tree::default();
            let start = Instant::now();
            tree.lock().cpu.begin(start);
            assert!(!tree.lock().cpu.due(start + 60 * SECOND, 30 * SECOND));
            let weak = Arc::downgrade(&tree.0);
            let result = std::panic::catch_unwind(move || {
                let _over = ReadingOver(weak);
                panic!("ps broke");
            });
            assert!(result.is_err());
            assert!(tree.lock().cpu.due(start + 60 * SECOND, 30 * SECOND));
            // A guard of a tree that is gone does nothing.
            let weak = Arc::downgrade(&Tree::default().0);
            drop(ReadingOver(weak));
        }

        #[test]
        fn a_reading_runs_alone_and_not_too_often() {
            let mut counter = Counter::default();
            let start = Instant::now();
            let every = 30 * SECOND;
            assert!(counter.due(start, every));
            counter.begin(start);
            assert!(!counter.due(start + 60 * SECOND, every));
            counter.fail();
            assert!(!counter.due(start + 10 * SECOND, every));
            assert!(counter.due(start + 30 * SECOND, every));
            // A failed reading leaves what was known.
            counter.update(&[at(1, "a", SECOND)]);
            counter.fail();
            assert_eq!(counter.total(), Some(Duration::ZERO));
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::ffi::c_void;
    use std::io;
    use std::time::{Duration, Instant};

    use tokio::process::{Child, Command};

    type Handle = *mut c_void;

    const CREATE_SUSPENDED: u32 = 0x0000_0004;
    /// No black console window for each agent.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
    const BASIC_ACCOUNTING: i32 = 1;
    const EXTENDED_LIMITS: i32 = 9;

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimits {
        process_time: i64,
        job_time: i64,
        flags: u32,
        min_working_set: usize,
        max_working_set: usize,
        active_limit: u32,
        affinity: usize,
        priority: u32,
        scheduling: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimits {
        basic: BasicLimits,
        io: [u64; 6],
        memory: [usize; 4],
    }

    #[repr(C)]
    #[derive(Default)]
    struct Accounting {
        times: [i64; 4],
        page_faults: u32,
        total: u32,
        active: u32,
        terminated: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(security: *const c_void, name: *const u16) -> Handle;
        fn SetInformationJobObject(job: Handle, class: i32, info: *const c_void, size: u32) -> i32;
        fn QueryInformationJobObject(
            job: Handle,
            class: i32,
            info: *mut c_void,
            size: u32,
            written: *mut u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
        fn TerminateJobObject(job: Handle, code: u32) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        /// Wakes a process made with `CREATE_SUSPENDED`; the standard library
        /// does not give out its first thread.
        fn NtResumeProcess(process: Handle) -> i32;
    }

    /// The job. Dropping it kills every process in it, without waiting.
    pub struct Held(Handle);

    /// Nothing: when the app exits, the job closes and its processes die.
    #[derive(Clone)]
    pub struct Root;

    pub fn force(_: &Root) {}

    // SAFETY: a job handle may be used from any thread.
    unsafe impl Send for Held {}

    impl Held {
        fn new() -> io::Result<Held> {
            // SAFETY: no security attributes and no name.
            let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            let held = Held(job);
            held.limit(KILL_ON_JOB_CLOSE)?;
            Ok(held)
        }

        fn limit(&self, flags: u32) -> io::Result<()> {
            let mut limits = ExtendedLimits::default();
            limits.basic.flags = flags;
            // SAFETY: the pointer and size describe `limits`.
            let done = unsafe {
                SetInformationJobObject(
                    self.0,
                    EXTENDED_LIMITS,
                    (&raw const limits).cast(),
                    size_of::<ExtendedLimits>() as u32,
                )
            };
            if done == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        /// User and kernel time of every process the job ever had.
        pub fn cpu_time(&self) -> Option<Duration> {
            let mut info = Accounting::default();
            // SAFETY: the pointer and size describe `info`.
            let done = unsafe {
                QueryInformationJobObject(
                    self.0,
                    BASIC_ACCOUNTING,
                    (&raw mut info).cast(),
                    size_of::<Accounting>() as u32,
                    std::ptr::null_mut(),
                )
            };
            // Units of 100 nanoseconds.
            let ticks = info.times[0].saturating_add(info.times[1]).max(0) as u64;
            (done != 0).then(|| Duration::from_nanos(ticks.saturating_mul(100)))
        }

        fn active(&self) -> u32 {
            let mut info = Accounting::default();
            // SAFETY: the pointer and size describe `info`.
            let done = unsafe {
                QueryInformationJobObject(
                    self.0,
                    BASIC_ACCOUNTING,
                    (&raw mut info).cast(),
                    size_of::<Accounting>() as u32,
                    std::ptr::null_mut(),
                )
            };
            if done == 0 { 0 } else { info.active }
        }

        pub fn root(&mut self) -> Root {
            Root
        }

        fn wait(&self, longest: Duration) {
            let until = Instant::now() + longest;
            while self.active() > 0 && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        /// Windows has no gentle signal, so a stopped tool would only keep
        /// working during a grace: the processes are killed at once, and
        /// this waits until they are gone.
        pub fn stop(self, _grace: Duration) {
            // SAFETY: the handle is ours until it is dropped.
            unsafe { TerminateJobObject(self.0, 1) };
            // Ending takes a moment; a folder cannot be removed before.
            self.wait(Duration::from_secs(2));
        }

        pub fn release(self) {
            // Without the limit, closing the handle leaves the processes be.
            // If that fails they are killed, the safe way round.
            let _ = self.limit(0);
            // SAFETY: the handle is ours and closed once.
            unsafe { CloseHandle(self.0) };
            std::mem::forget(self);
        }
    }

    impl Drop for Held {
        fn drop(&mut self) {
            // SAFETY: the handle is ours until it is closed here.
            unsafe { TerminateJobObject(self.0, 1) };
            // SAFETY: closed once.
            unsafe { CloseHandle(self.0) };
        }
    }

    pub fn spawn(command: &mut Command) -> io::Result<(Child, Held)> {
        let held = Held::new()?;
        // Suspended, so it cannot start anything before it is in the job.
        command.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
        let mut child = command.spawn()?;
        let started = match child.raw_handle() {
            // SAFETY: both handles are live; the child owns the process one.
            Some(process) => unsafe {
                if AssignProcessToJobObject(held.0, process) == 0 {
                    Err(io::Error::last_os_error())
                } else if NtResumeProcess(process) < 0 {
                    Err(io::Error::other("the new process could not be resumed"))
                } else {
                    Ok(())
                }
            },
            None => Err(io::Error::other("the new process is already gone")),
        };
        if let Err(error) = started {
            let _ = child.start_kill();
            return Err(error);
        }
        Ok((child, held))
    }
}

#[cfg(unix)]
mod platform {
    use std::collections::BTreeMap;
    use std::io;
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
    use std::time::{Duration, Instant};

    use tokio::process::{Child, Command};

    const SIGKILL: i32 = 9;
    const SIGTERM: i32 = 15;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    const SIGCONT: i32 = 18;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    const SIGCONT: i32 = 19;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    const SIGSTOP: i32 = 19;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    const SIGSTOP: i32 = 17;

    unsafe extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }

    fn signal(pid: i32, number: i32) {
        // SAFETY: takes two numbers and touches no memory of ours.
        unsafe { kill(pid, number) };
    }

    impl Held {
        /// The process group of the tool.
        pub fn group(&self) -> i32 {
            self.group
        }
    }

    /// How long `ps` has to answer before it is killed.
    const PS_DEADLINE: Duration = Duration::from_secs(10);

    /// The pid and CPU time of the group and all it started. A missing or
    /// failing `ps` gives nothing.
    pub fn read_cpu(group: i32) -> Option<Vec<(i32, String, Duration)>> {
        let mut child = std::process::Command::new("ps")
            .args(["-A", "-o", "pid=,ppid=,pgid=,time=,lstart="])
            .env("LC_ALL", "C")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()?;
        // Read on a thread of its own, so a full pipe cannot block `ps`
        // while this one waits for it.
        let mut stdout = child.stdout.take()?;
        let (send, receive) = std::sync::mpsc::channel();
        let reader = std::thread::Builder::new().spawn(move || {
            let mut bytes = Vec::new();
            let done = std::io::Read::read_to_end(&mut stdout, &mut bytes);
            let _ = send.send(done.map(|_| bytes));
        });
        let bytes = reader
            .ok()
            .and_then(|_| receive.recv_timeout(PS_DEADLINE).ok())
            .and_then(Result::ok);
        // Always ended here: killed if it is still running, then collected.
        let _ = child.kill();
        let status = child.wait().ok();
        let bytes = bytes.filter(|_| status.is_some_and(|status| status.success()))?;
        let output = String::from_utf8_lossy(&bytes).into_owned();
        let list: Vec<super::cpu::Line> = output
            .lines()
            .filter_map(|line| {
                let mut words = line.split_whitespace();
                Some((
                    words.next()?.parse().ok()?,
                    words.next()?.parse().ok()?,
                    words.next()?.parse().ok()?,
                    super::cpu::parse_time(words.next()?)?,
                    words.collect::<Vec<_>>().join(" "),
                ))
            })
            .collect();
        Some(super::cpu::of_tree(&list, group))
    }

    /// Dropping it kills the tree.
    pub struct Held {
        /// The group's id, which is the tool's pid.
        group: i32,
        /// Set once a stop began, for `force` to read.
        shared: Option<Root>,
    }

    pub type Root = Arc<Mutex<Members>>;

    fn lock(root: &Root) -> MutexGuard<'_, Members> {
        root.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One line of the process list.
    pub(super) struct Process {
        pub(super) pid: i32,
        pub(super) parent: i32,
        pub(super) group: i32,
        /// Ended, and only waiting to be collected.
        pub(super) zombie: bool,
        /// Tells this process from a later one with the same pid.
        pub(super) started: String,
    }

    fn processes() -> Vec<Process> {
        let Ok(output) = std::process::Command::new("ps")
            .args(["-A", "-o", "pid=,ppid=,pgid=,stat=,lstart="])
            .env("LC_ALL", "C")
            .output()
        else {
            return Vec::new();
        };
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| {
                let mut words = line.split_whitespace();
                Some(Process {
                    pid: words.next()?.parse().ok()?,
                    parent: words.next()?.parse().ok()?,
                    group: words.next()?.parse().ok()?,
                    zombie: words.next()?.starts_with('Z'),
                    started: words.collect::<Vec<_>>().join(" "),
                })
            })
            .collect()
    }

    /// What is known to belong to a tree.
    #[derive(Clone)]
    pub struct Members {
        group: i32,
        looked: bool,
        /// When the tool itself started.
        leader: Option<String>,
        /// Each pid and when that process started.
        pub(super) seen: BTreeMap<i32, String>,
    }

    impl Members {
        pub(super) fn new(group: i32) -> Members {
            Members {
                group,
                looked: false,
                leader: None,
                seen: BTreeMap::new(),
            }
        }

        /// A group id is not given out again while the group has members, so
        /// only a new process with the tool's pid shows it is another group.
        pub(super) fn owns_group(&self, list: &[Process]) -> bool {
            list.iter()
                .find(|p| p.pid == self.group)
                .is_none_or(|p| !self.looked || self.leader.as_ref() == Some(&p.started))
        }

        /// Forgets what ended, also if its pid is in use again, and adds the
        /// members of the group and the children of what is known. Returns
        /// the new ones.
        pub(super) fn refresh(&mut self, list: &[Process]) -> Vec<i32> {
            let owns = self.owns_group(list);
            if !self.looked {
                let leader = list.iter().find(|p| p.pid == self.group);
                self.leader = leader.map(|p| p.started.clone());
                self.looked = true;
            }
            self.seen
                .retain(|pid, started| list.iter().any(|p| p.pid == *pid && p.started == *started));
            let mut added = Vec::new();
            loop {
                let before = added.len();
                for p in list {
                    let ours = (owns && p.group == self.group) || self.seen.contains_key(&p.parent);
                    if ours && !self.seen.contains_key(&p.pid) {
                        self.seen.insert(p.pid, p.started.clone());
                        added.push(p.pid);
                    }
                }
                if added.len() == before {
                    return added;
                }
            }
        }

        /// Signals what `list`, just read, shows is still ours.
        fn signal_all(&self, list: &[Process], number: i32) {
            if self.owns_group(list) {
                signal(-self.group, number);
            }
            for &pid in self.seen.keys() {
                signal(pid, number);
            }
        }

        /// Freezes the group and every descendant, so nothing new starts
        /// while the tree is read. A shell the tool put in a group of its own
        /// is found by parent. Returns the last list read.
        fn freeze(&mut self) -> Vec<Process> {
            let mut list = processes();
            self.refresh(&list);
            self.signal_all(&list, SIGSTOP);
            loop {
                list = processes();
                let new = self.refresh(&list);
                if new.is_empty() {
                    return list;
                }
                for pid in new {
                    signal(pid, SIGSTOP);
                }
            }
        }

        fn kill_all(&mut self) {
            let list = self.freeze();
            self.signal_all(&list, SIGKILL);
        }
    }

    pub fn force(root: &Root) {
        let mut members = lock(root).clone();
        members.kill_all();
    }

    impl Held {
        pub fn release(self) {
            std::mem::forget(self);
        }

        pub fn root(&mut self) -> Root {
            let group = self.group;
            self.shared
                .get_or_insert_with(|| Arc::new(Mutex::new(Members::new(group))))
                .clone()
        }

        /// Asks the tree to end, gives it `grace`, then kills what is left.
        pub fn stop(mut self, grace: Duration) {
            let root = self.root();
            let mut members = lock(&root).clone();
            // Read before asking: a child that outlives its parent can no
            // longer be found through it.
            let list = members.freeze();
            *lock(&root) = members.clone();
            members.signal_all(&list, SIGTERM);
            members.signal_all(&list, SIGCONT);
            let until = Instant::now() + grace;
            while Instant::now() < until {
                std::thread::sleep(Duration::from_millis(50));
                let list = processes();
                members.refresh(&list);
                *lock(&root) = members.clone();
                let runs = |p: &Process| !p.zombie && members.seen.contains_key(&p.pid);
                if !list.iter().any(runs) {
                    break;
                }
            }
            members.kill_all();
            self.shared = None;
            std::mem::forget(self);
        }
    }

    impl Drop for Held {
        fn drop(&mut self) {
            // Reading the process list takes a moment: not on this thread.
            let root = self.root();
            super::DETACHED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let job = {
                let root = root.clone();
                move || {
                    force(&root);
                    super::DETACHED.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                }
            };
            if std::thread::Builder::new().spawn(job.clone()).is_err() {
                job();
            }
        }
    }

    /// Ends the tree under `pid`, which the caller has proved is one of ours.
    pub fn end(pid: u32) {
        if let Some(pid) = i32::try_from(pid).ok().filter(|pid| *pid > 1) {
            drop(Held {
                group: pid,
                shared: None,
            });
        }
    }

    pub fn spawn(command: &mut Command) -> io::Result<(Child, Held)> {
        command.process_group(0);
        let mut child = command.spawn()?;
        let pid = child
            .id()
            .and_then(|pid| i32::try_from(pid).ok())
            // 0 and 1 would mean far more than this tree.
            .filter(|pid| *pid > 1);
        let Some(pid) = pid else {
            // Nothing kills a dropped child any more.
            let _ = child.start_kill();
            return Err(io::Error::other("the new process is already gone"));
        };
        let held = Held {
            group: pid,
            shared: None,
        };
        Ok((child, held))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::process::Stdio;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
    use tokio::process::ChildStdout;

    pub(crate) fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    /// A shell that starts sleeping grandchildren, which all hold its output
    /// pipe: the pipe ends only when every one of them is gone.
    pub(crate) fn sleeper() -> Command {
        let mut command = if cfg!(windows) {
            let mut command = Command::new("cmd");
            command.args(["/C", "echo ready& ping -n 60 127.0.0.1"]);
            command
        } else {
            // `set -m` gives the second one a group of its own.
            let mut command = Command::new("bash");
            command.args(["-c", "sleep 60 & set -m; sleep 60 & echo ready; wait"]);
            command
        };
        command
            .current_dir(std::env::temp_dir())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        command
    }

    /// Spawns a sleeper in `tree` and waits until its grandchildren run.
    pub(crate) async fn started(tree: &Tree) -> (Child, BufReader<ChildStdout>) {
        let mut child = tree.spawn(&mut sleeper()).unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        output.read_line(&mut line).await.unwrap();
        assert!(line.starts_with("ready"));
        // On Windows the grandchild starts just after the line.
        tokio::time::sleep(Duration::from_millis(500)).await;
        (child, output)
    }

    /// Whether every process holding the pipe is gone.
    pub(crate) async fn ended(output: &mut BufReader<ChildStdout>) -> bool {
        let mut rest = Vec::new();
        tokio::time::timeout(Duration::from_secs(10), output.read_to_end(&mut rest))
            .await
            .is_ok()
    }

    #[test]
    fn kill_ends_the_grandchildren_too() {
        runtime().block_on(async {
            let tree = Tree::default();
            let (mut child, mut output) = started(&tree).await;
            tree.kill();
            assert!(ended(&mut output).await);
            assert!(!child.wait().await.unwrap().success());
        });
    }

    #[test]
    fn kill_does_not_wait_for_the_tree() {
        runtime().block_on(async {
            let tree = Tree::default();
            let (_child, mut output) = started(&tree).await;
            let asked = std::time::Instant::now();
            tree.kill();
            assert!(asked.elapsed() < GRACE / 2);
            super::ended(vec![tree.clone()]).await;
            assert!(tree.gone());
            assert!(ended(&mut output).await);
        });
    }

    /// On Windows nothing gets a grace: right after a stop the tree is gone.
    #[cfg(windows)]
    #[test]
    fn a_stop_on_windows_kills_at_once() {
        runtime().block_on(async {
            let tree = Tree::default();
            let (mut child, mut output) = started(&tree).await;
            let asked = std::time::Instant::now();
            tree.kill();
            super::ended(vec![tree.clone()]).await;
            assert!(asked.elapsed() < GRACE / 2);
            assert!(tree.gone());
            assert!(ended(&mut output).await);
            assert!(!child.wait().await.unwrap().success());
        });
    }

    /// A tool that ends by itself in time is not killed.
    #[cfg(unix)]
    #[test]
    fn a_stopped_tool_may_finish_what_it_does() {
        runtime().block_on(async {
            let tree = Tree::default();
            let mut command = if cfg!(windows) {
                // No signal reaches it: it ends by itself after a second.
                let mut command = Command::new("cmd");
                command.args(["/C", "echo ready& ping -n 2 127.0.0.1 >nul& echo bye"]);
                command
            } else {
                let mut command = Command::new("bash");
                let script = "trap 'echo bye; exit 0' TERM; echo ready; sleep 60 & wait";
                command.args(["-c", script]);
                command
            };
            command.stdout(Stdio::piped()).kill_on_drop(true);
            let mut child = tree.spawn(&mut command).unwrap();
            let mut output = BufReader::new(child.stdout.take().unwrap());
            let mut line = String::new();
            output.read_line(&mut line).await.unwrap();
            tree.kill();
            let mut rest = String::new();
            output.read_to_string(&mut rest).await.unwrap();
            assert_eq!(rest.trim(), "bye");
            assert!(child.wait().await.unwrap().success());
        });
    }

    /// One that does not listen is killed after the grace, with what it put
    /// in a group of its own.
    #[cfg(unix)]
    #[test]
    fn a_tool_that_ignores_the_request_is_killed() {
        runtime().block_on(async {
            let tree = Tree::default();
            let mut command = Command::new("bash");
            let script = "trap '' TERM; set -m; sleep 60 & echo ready; wait";
            command
                .args(["-c", script])
                .stdout(Stdio::piped())
                .kill_on_drop(true);
            let mut child = tree.spawn(&mut command).unwrap();
            let mut output = BufReader::new(child.stdout.take().unwrap());
            let mut line = String::new();
            output.read_line(&mut line).await.unwrap();
            tree.kill();
            assert!(ended(&mut output).await);
            assert!(!child.wait().await.unwrap().success());
        });
    }

    #[test]
    fn a_stop_without_a_thread_still_kills_and_ends_the_wait() {
        runtime().block_on(async {
            let tree = Tree::default();
            let (_child, mut output) = started(&tree).await;
            // No system gives a thread a stack this big.
            tree.kill_on(std::thread::Builder::new().stack_size(usize::MAX / 4));
            assert!(tree.gone());
            assert!(ended(&mut output).await);
        });
    }

    #[test]
    fn a_new_turn_starts_after_the_earlier_tree() {
        use iced::futures::StreamExt;
        use std::sync::atomic::{AtomicBool, Ordering};
        runtime().block_on(async {
            let tree = Tree::default();
            let (_child, mut output) = started(&tree).await;
            // Stuck in its stop, like a tool in its grace.
            let stuck = Stopping::new(tree.clone(), None);
            let began = Arc::new(AtomicBool::new(false));
            let flag = began.clone();
            let mut events = Box::pin(super::after(vec![tree.clone()], move || {
                flag.store(true, Ordering::SeqCst);
                iced::futures::stream::iter([1])
            }));
            let waiting = tokio::time::timeout(Duration::from_millis(300), events.next()).await;
            assert!(waiting.is_err());
            assert!(!began.load(Ordering::SeqCst));
            // The stop ends: the tree is killed and the new turn goes on.
            tree.kill();
            drop(stuck);
            assert_eq!(events.next().await, Some(1));
            assert!(began.load(Ordering::SeqCst));
            assert!(ended(&mut output).await);
        });
    }

    /// The window may not hang on a tree that never ends, nor on a kill
    /// that never finishes: both waits share one deadline.
    #[test]
    fn closing_waits_five_seconds_at_most() {
        runtime().block_on(async {
            let tree = Tree::default();
            let _stuck = Stopping::new(tree.clone(), None);
            super::DETACHED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let asked = std::time::Instant::now();
            super::all_ended().await;
            super::DETACHED.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            let took = asked.elapsed();
            assert!(took >= super::EXIT_CAP);
            assert!(took < super::EXIT_CAP + Duration::from_secs(2));
        });
    }

    #[test]
    fn a_stop_that_panics_ends_the_wait() {
        let tree = Tree::default();
        let done = Stopping::new(tree.clone(), None);
        assert!(!tree.gone());
        let thread = std::thread::spawn(move || {
            let _done = done;
            panic!("the stop failed");
        });
        assert!(thread.join().is_err());
        assert!(tree.gone());
    }

    #[test]
    fn a_stuck_stop_does_not_hold_up_closing() {
        runtime().block_on(async {
            let tree = Tree::default();
            let _stuck = Stopping::new(tree.clone(), None);
            // Returns after its own limit although the stop never ends. The
            // outer cap only turns a wait that held on into a failure, not a
            // hang; no load stretches a 100 ms limit to it.
            tokio::time::timeout(
                Duration::from_secs(60),
                ended_within(vec![tree.clone()], Duration::from_millis(100)),
            )
            .await
            .expect("held on past its limit");
            assert!(!tree.gone());
        });
    }

    #[cfg(unix)]
    #[test]
    fn closing_kills_what_is_still_in_its_grace() {
        runtime().block_on(async {
            let tree = Tree::default();
            let mut command = Command::new("bash");
            command
                .args(["-c", "trap '' TERM; echo ready; sleep 60 & wait"])
                .stdout(Stdio::piped())
                .kill_on_drop(true);
            let mut child = tree.spawn(&mut command).unwrap();
            let mut output = BufReader::new(child.stdout.take().unwrap());
            let mut line = String::new();
            output.read_line(&mut line).await.unwrap();
            let asked = std::time::Instant::now();
            tree.kill();
            ended_within(vec![tree.clone()], Duration::from_millis(100)).await;
            assert!(ended(&mut output).await);
            assert!(asked.elapsed() < GRACE);
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_pid_in_use_again_is_not_part_of_the_tree() {
        use super::platform::{Members, Process};
        let process = |pid, parent, group, started: &str| Process {
            pid,
            parent,
            group,
            zombie: false,
            started: started.to_owned(),
        };
        let mut members = Members::new(100);
        members.refresh(&[process(100, 1, 100, "a"), process(101, 100, 101, "a")]);
        assert_eq!(members.seen.len(), 2);
        // Both ended and their pids went to strangers, who have children.
        let later = [
            process(100, 1, 100, "b"),
            process(101, 1, 7, "b"),
            process(102, 101, 7, "b"),
        ];
        assert!(!members.owns_group(&later));
        assert!(members.refresh(&later).is_empty());
        assert!(members.seen.is_empty());
    }

    #[test]
    fn dropping_the_last_handle_kills_the_tree() {
        runtime().block_on(async {
            let tree = Tree::default();
            let (_child, mut output) = started(&tree).await;
            drop(tree);
            assert!(ended(&mut output).await);
        });
    }

    #[test]
    fn nothing_starts_in_a_killed_tree() {
        runtime().block_on(async {
            let tree = Tree::default();
            tree.kill();
            let error = tree.spawn(&mut sleeper()).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        });
    }

    #[test]
    fn a_released_tree_is_left_running() {
        runtime().block_on(async {
            let tree = Tree::default();
            let mut command = if cfg!(windows) {
                let mut command = Command::new("ping");
                command.args(["-n", "60", "127.0.0.1"]);
                command
            } else {
                let mut command = Command::new("sleep");
                command.arg("60");
                command
            };
            command.stdout(Stdio::null()).kill_on_drop(true);
            let mut child = tree.spawn(&mut command).unwrap();
            tree.release();
            tree.kill();
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(child.try_wait().unwrap().is_none());
            child.kill().await.unwrap();
        });
    }
}
