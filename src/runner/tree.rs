//! One agent's tool and everything it starts (git, cargo, node, shells), so
//! that stopping the agent leaves nothing behind.
//!
//! - Windows: a job object. It also ends the tree when the app dies.
//! - macOS and Linux: a process group, plus the descendants that left it.
//!   Neither ends with a crashed app; the next start does (see `leftovers`).

use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::process::{Child, Command};

use super::leftovers;

#[cfg(unix)]
pub(super) use platform::end;

/// A handle shared by the app, which kills, and the turn, which spawns.
/// Dropping the last handle kills the tree too, unless it was released.
#[derive(Clone, Default)]
pub struct Tree(Arc<Mutex<Inner>>);

#[derive(Default)]
struct Inner {
    killed: bool,
    held: Option<platform::Held>,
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
        let name = command
            .as_std()
            .get_program()
            .to_string_lossy()
            .into_owned();
        let (child, held) = platform::spawn(command)?;
        inner.held = Some(held);
        inner.note = leftovers::note(child.id(), &name);
        Ok(child)
    }

    /// Ends the whole tree. Nothing can be spawned in it afterwards.
    pub fn kill(&self) {
        let mut inner = self.lock();
        inner.killed = true;
        // Dropping is what kills.
        inner.held = None;
        inner.note = None;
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

    /// The job. Dropping it kills every process in it.
    pub struct Held(Handle);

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
            // Ending takes a moment; a folder cannot be removed before.
            let until = Instant::now() + Duration::from_secs(2);
            while self.active() > 0 && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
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
    use std::collections::BTreeSet;
    use std::io;

    use tokio::process::{Child, Command};

    const SIGKILL: i32 = 9;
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

    /// The group's id, which is the tool's pid. Dropping it kills the tree.
    pub struct Held(i32);

    impl Held {
        pub fn release(self) {
            std::mem::forget(self);
        }
    }

    /// Every process as `(pid, parent)`.
    fn processes() -> Vec<(i32, i32)> {
        let Ok(output) = std::process::Command::new("ps")
            .args(["-A", "-o", "pid=,ppid="])
            .output()
        else {
            return Vec::new();
        };
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| {
                let mut words = line.split_whitespace().map(str::parse);
                Some((words.next()?.ok()?, words.next()?.ok()?))
            })
            .collect()
    }

    impl Drop for Held {
        fn drop(&mut self) {
            // Frozen first, so nothing new starts while the tree is read. A
            // shell the tool put in a group of its own is found by parent.
            signal(-self.0, SIGSTOP);
            let mut found = BTreeSet::from([self.0]);
            loop {
                let new: Vec<i32> = processes()
                    .into_iter()
                    .filter(|(pid, parent)| found.contains(parent) && !found.contains(pid))
                    .map(|(pid, _)| pid)
                    .collect();
                if new.is_empty() {
                    break;
                }
                for pid in new {
                    signal(pid, SIGSTOP);
                    found.insert(pid);
                }
            }
            signal(-self.0, SIGKILL);
            for pid in found {
                signal(pid, SIGKILL);
            }
        }
    }

    /// Ends the tree under `pid`, which the caller has proved is one of ours.
    pub fn end(pid: u32) {
        if let Some(pid) = i32::try_from(pid).ok().filter(|pid| *pid > 1) {
            drop(Held(pid));
        }
    }

    pub fn spawn(command: &mut Command) -> io::Result<(Child, Held)> {
        command.process_group(0);
        let child = command.spawn()?;
        let pid = child
            .id()
            .and_then(|pid| i32::try_from(pid).ok())
            // 0 and 1 would mean far more than this tree.
            .filter(|pid| *pid > 1)
            .ok_or_else(|| io::Error::other("the new process is already gone"))?;
        Ok((child, Held(pid)))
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
