//! Last-chance Windows crash records. No first-chance handler: libraries can
//! recover from exceptions, including stack overflow, before they reach us.
//!
//! No single layer sees every end, so there are three:
//! - `unhandled` writes one fixed line to crash.log and asks the watcher for
//!   a minidump.
//! - The watcher, this exe started again with `--crash-watch`, waits for the
//!   app to end and logs its exit code. That is the only trace of a fast fail
//!   (no handler of ours runs) or a forced end when Windows Error Reporting
//!   is off. It also writes the dump: `MiniDumpWriteDump` inside the
//!   crashing process can block on a heap or loader lock that a thread it
//!   suspended holds, and a separate process is what Microsoft recommends.
//! - WER's per-user LocalDumps key sends WER's own dump of a fast fail or
//!   stack overflow to the same folder, on machines where WER is on.
//!
//! A copy without the folder lock (`--demo`, a second copy) gets the filter
//! and the watcher's dump too, but its watcher leaves the owner's `exit.log`
//! alone and it keeps the error mode it was started with (#491).
use std::ffi::{OsStr, OsString, c_void};
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Once, OnceLock};
use windows_sys::Win32::Foundation::{DuplicateHandle, ERROR_SUCCESS, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::Storage::FileSystem::WriteFile;
use windows_sys::Win32::System::Diagnostics::Debug::{
    EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS, GetErrorMode, MINIDUMP_EXCEPTION_INFORMATION,
    MiniDumpNormal, MiniDumpWriteDump, ReadProcessMemory, SEM_NOGPFAULTERRORBOX, SetErrorMode,
    SetUnhandledExceptionFilter,
};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, KEY_SET_VALUE, REG_CREATED_NEW_KEY, REG_DWORD, REG_EXPAND_SZ,
    REG_OPTION_NON_VOLATILE, RegCloseKey, RegCreateKeyExW, RegSetValueExW,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateEventW, EVENT_MODIFY_STATE, GetCurrentProcess, GetCurrentProcessId,
    GetCurrentThreadId, GetExitCodeProcess, GetProcessId, INFINITE, PROCESS_DUP_HANDLE,
    PROCESS_QUERY_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_VM_READ, SYNCHRONIZATION_SYNCHRONIZE,
    SetEvent, SetThreadStackGuarantee, WaitForMultipleObjects, WaitForSingleObject,
};

use crate::last_run::{DUMPS, KEEP_DUMPS, ended_line};

/// The first argument that makes this exe the crash watcher.
pub const WATCH: &str = "--crash-watch";
/// The watcher's last argument: whether it adds the exit code to `exit.log`.
/// Only the run that holds the folder lock owns that log.
const LOG_EXIT: &str = "log-exit";
const NO_EXIT_LOG: &str = "no-exit-log";
/// How long a crashing thread waits for its dump. After that the crash goes
/// on to Windows, dump or not.
const DUMP_WAIT_MS: u32 = 10_000;

static LOG: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
/// Set by a crashing thread: the watcher writes a dump now.
static ASK: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
/// Set by the watcher when the dump is written. Manual reset, so every
/// crashing thread is let go.
static DONE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

/// What the watcher reads from this process for the dump. Its address is
/// passed on the watcher's command line.
#[repr(C)]
#[derive(Clone, Copy)]
struct Fault {
    thread: u32,
    pointers: u64,
}
static mut FAULT: Fault = Fault {
    thread: 0,
    pointers: 0,
};

const TEMPLATE: &[u8] = concat!(
    "code=0x00000000 address=0x0000000000000000 base=0x0000000000000000 tid=0x00000000 pid=0x00000000 version=",
    env!("CARGO_PKG_VERSION"),
    "\n"
)
.as_bytes();
static mut LINE: [u8; TEMPLATE.len()] = [0; TEMPLATE.len()];

unsafe extern "C" {
    // The PE linker defines this symbol at the loaded executable's base.
    static __ImageBase: u8;
    fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
}

/// `owner`: this run holds the data folder lock. Every run gets the crash
/// line and the dump; only the owner logs its exit and changes WER settings.
pub fn install(owner: bool) {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| install_once(owner));
}

fn install_once(owner: bool) {
    let Some(folder) = crate::store::folder() else {
        return;
    };
    // A parent such as a Node-based terminal passes down an error mode that
    // turns WER off for its children: no event, no LocalDumps dump. A copy
    // an agent starts keeps it, so a crash leaves no modal box behind.
    if owner {
        unsafe { SetErrorMode(GetErrorMode() & !SEM_NOGPFAULTERRORBOX) };
    }
    let dumps = folder.join(DUMPS);
    // Even a small dump can contain secrets from a thread's stack.
    let available = crate::mcp::private::folder(&dumps).is_ok();
    if available {
        prune(&dumps);
    }
    // WER reads LocalDumps per exe name. A dev build (and its crash test)
    // must not point the installed app's key at its own folder.
    if available && owner && !cfg!(any(debug_assertions, test)) {
        register_local_dumps(&dumps);
    }
    if let Some(watcher) = start_watcher(&folder, owner) {
        let _ = WATCHER.set(watcher);
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(folder.join("crash.log"));
    // SAFETY: called once before publishing the buffer. Rust also reserves
    // emergency stack space on threads created by std::thread.
    unsafe {
        let mut line = [0; TEMPLATE.len()];
        line.copy_from_slice(TEMPLATE);
        hex(&mut line[50..66], &raw const __ImageBase as usize);
        hex(&mut line[88..96], GetCurrentProcessId() as usize);
        LINE = line;
        if let Ok(file) = file {
            LOG.store(file.into_raw_handle(), Ordering::Release);
        }
        let mut reserve = 32 * 1024;
        SetThreadStackGuarantee(&mut reserve);
        SetUnhandledExceptionFilter(Some(unhandled));
        signal(22, aborted); // UCRT SIGABRT
    }
}

fn hex(field: &mut [u8], mut value: usize) {
    for digit in field.iter_mut().rev() {
        *digit = b"0123456789abcdef"[value & 15];
        value >>= 4;
    }
}

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

/// The dump's file name, the same one WER's LocalDumps uses, so a crash
/// both write leaves one file.
fn dump_name(pid: u32) -> String {
    format!("{}.{pid}.dmp", exe_name())
}

fn exe_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.file_name()?.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "sugento.exe".into())
}

/// Initialize only a new per-user key. Even a partially configured key
/// may intentionally inherit other values from the global WER settings.
fn register_local_dumps(dumps: &Path) {
    let key = wide(format!(
        "Software\\Microsoft\\Windows\\Windows Error Reporting\\LocalDumps\\{}",
        exe_name()
    ));
    let folder: Vec<u8> = wide(dumps)
        .iter()
        .flat_map(|unit| unit.to_le_bytes())
        .collect();
    let count = (KEEP_DUMPS as u32).to_le_bytes();
    let mini = 1u32.to_le_bytes();
    let mut handle = null_mut();
    let mut disposition = 0;
    unsafe {
        if RegCreateKeyExW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            0,
            null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            null(),
            &mut handle,
            &mut disposition,
        ) != ERROR_SUCCESS
        {
            return;
        }
        let set = |name: &str, kind, data: &[u8]| {
            RegSetValueExW(
                handle,
                wide(name).as_ptr(),
                0,
                kind,
                data.as_ptr(),
                data.len() as u32,
            )
        };
        if disposition == REG_CREATED_NEW_KEY {
            set("DumpFolder", REG_EXPAND_SZ, &folder);
            set("DumpCount", REG_DWORD, &count);
            set("DumpType", REG_DWORD, &mini);
        }
        RegCloseKey(handle);
    }
}

struct Watcher {
    child: std::process::Child,
    stop: OwnedHandle,
}

static WATCHER: OnceLock<Watcher> = OnceLock::new();

fn event(manual: bool) -> Option<OwnedHandle> {
    // SAFETY: an unnamed event with one owner on success.
    let handle = unsafe { CreateEventW(null(), manual.into(), 0, null()) };
    (!handle.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn start_watcher(folder: &Path, owner: bool) -> Option<Watcher> {
    let ask = event(false)?;
    let done = event(true)?;
    let stop = event(true)?;
    let mut child = std::process::Command::new(std::env::current_exe().ok()?)
        .arg(WATCH)
        .arg(std::process::id().to_string())
        .arg((&raw const FAULT as usize).to_string())
        .arg(folder)
        .arg(if owner { LOG_EXIT } else { NO_EXIT_LOG })
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .ok()?;

    // Give the child handles directly. Opening our PID later can miss an
    // immediate fast fail or wait forever on a different process reusing it.
    // No inheritable handles leak into other children. EOF aborts a partial setup.
    let mut pipe = child.stdin.take()?;
    let me = unsafe { GetCurrentProcess() };
    let access =
        PROCESS_SYNCHRONIZE | PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_DUP_HANDLE;
    for (source, rights) in [
        (me, access),
        (stop.as_raw_handle(), SYNCHRONIZATION_SYNCHRONIZE),
        (ask.as_raw_handle(), SYNCHRONIZATION_SYNCHRONIZE),
        (done.as_raw_handle(), EVENT_MODIFY_STATE),
    ] {
        let mut remote = null_mut();
        // SAFETY: both processes and each source handle are live. Only
        // the child uses the returned handle value, until it exits.
        if unsafe { DuplicateHandle(me, source, child.as_raw_handle(), &mut remote, rights, 0, 0) }
            == 0
        {
            return None;
        }
        pipe.write_all(&(remote as usize).to_ne_bytes()).ok()?;
    }
    ASK.store(ask.into_raw_handle(), Ordering::Release);
    DONE.store(done.into_raw_handle(), Ordering::Release);
    Some(Watcher { child, stop })
}

/// The app already recorded a normal end. Release the installer's second
/// image mapping before giving up the folder lock or returning to Windows.
pub fn stop_watcher() -> bool {
    WATCHER.get().is_some_and(|watcher| unsafe {
        SetEvent(watcher.stop.as_raw_handle());
        WaitForSingleObject(watcher.child.as_raw_handle(), 2000) == WAIT_OBJECT_0
    })
}

/// Windows can terminate the app without returning from the event loop
/// on sign-out, shutdown or an installer restart. Only a confirmed end
/// counts: WM_QUERYENDSESSION can still be cancelled.
pub fn observe_session_end(hwnd: std::num::NonZeroIsize) {
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{WM_ENDSESSION, WM_NCDESTROY};

    unsafe extern "system" fn session(
        hwnd: HWND,
        msg: u32,
        w: WPARAM,
        l: LPARAM,
        id: usize,
        _: usize,
    ) -> LRESULT {
        if msg == WM_ENDSESSION && w != 0 {
            crate::store::log_exit("Windows session ended");
            // Windows may end the app as soon as this returns: the newest
            // save waits on the writer thread (#525), so let it finish.
            crate::store::finish_within(std::time::Duration::from_secs(3));
            stop_watcher();
        } else if msg == WM_NCDESTROY {
            // Remove only this callback, then pass destruction down the chain.
            unsafe { RemoveWindowSubclass(hwnd, Some(session), id) };
        }
        unsafe { DefSubclassProc(hwnd, msg, w, l) }
    }

    // Called on the window thread with iced's live HWND. The callback
    // has process lifetime and owns no per-window data.
    unsafe {
        SetWindowSubclass(hwnd.get() as HWND, Some(session), 1, 0);
    }
}

extern "C" fn aborted(_: i32) {
    // STATUS_FATAL_APP_EXIT. SIGABRT supplies no exception address.
    record(0x40000015, 0);
}

unsafe extern "system" fn unhandled(p: *const EXCEPTION_POINTERS) -> i32 {
    let fault = unsafe { &*(*p).ExceptionRecord };
    record(fault.ExceptionCode as u32, fault.ExceptionAddress as usize);
    ask_for_dump(p);
    EXCEPTION_CONTINUE_SEARCH
}

fn record(code: u32, address: usize) {
    // Exactly one thread takes the process-lifetime handle and buffer.
    let file = LOG.swap(null_mut(), Ordering::Acquire);
    if file.is_null() {
        return;
    }
    unsafe {
        let line = &mut *(&raw mut LINE);
        hex(&mut line[7..15], code as usize);
        hex(&mut line[26..42], address);
        hex(&mut line[73..81], GetCurrentThreadId() as usize);
        let mut written = 0;
        WriteFile(
            file,
            line.as_ptr(),
            line.len() as u32,
            &mut written,
            null_mut(),
        );
    }
}

/// Atomics, a static and two kernel calls: nothing that takes a lock or the
/// heap, so it also works on a stack overflow's reserve.
fn ask_for_dump(pointers: *const EXCEPTION_POINTERS) {
    let done = DONE.load(Ordering::Acquire);
    if done.is_null() {
        return;
    }
    // The first crashing thread asks; any other waits too, so the process
    // does not end while the dump is half written.
    let ask = ASK.swap(null_mut(), Ordering::AcqRel);
    unsafe {
        if !ask.is_null() {
            FAULT = Fault {
                thread: GetCurrentThreadId(),
                pointers: pointers as u64,
            };
            SetEvent(ask);
        }
        WaitForSingleObject(done, DUMP_WAIT_MS);
    }
}

/// When this process is the watcher, runs it and returns its exit code.
pub fn watcher() -> Option<i32> {
    let args: Vec<OsString> = std::env::args_os().collect();
    if args.get(1).is_none_or(|first| first != WATCH) {
        return None;
    }
    let Some((pid, fault, folder, log_exit)) = watch_args(&args[2..]) else {
        return Some(2);
    };
    watch(pid, fault, &folder, log_exit);
    Some(0)
}

fn watch_args(args: &[OsString]) -> Option<(u32, usize, PathBuf, bool)> {
    let [pid, fault, folder, log] = args else {
        return None;
    };
    let log_exit = match log.to_str()? {
        LOG_EXIT => true,
        NO_EXIT_LOG => false,
        _ => return None,
    };
    Some((
        pid.to_str()?.parse().ok()?,
        fault.to_str()?.parse().ok()?,
        PathBuf::from(folder),
        log_exit,
    ))
}

fn watch(pid: u32, fault: usize, folder: &Path, log_exit: bool) {
    let mut handles = [0usize; 4];
    for handle in &mut handles {
        let mut bytes = [0; size_of::<usize>()];
        if std::io::stdin().read_exact(&mut bytes).is_err() {
            return;
        }
        *handle = usize::from_ne_bytes(bytes);
    }
    let [process, stop, ask, done] = handles;
    // SAFETY: these handles were duplicated into this process and are
    // never closed before process exit. The parent is identified by handle.
    unsafe {
        if pid == 0 || pid == std::process::id() || GetProcessId(process as HANDLE) != pid {
            return;
        }
        let waits = [process as HANDLE, stop as HANDLE, ask as HANDLE];
        let mut woke = WaitForMultipleObjects(3, waits.as_ptr(), 0, INFINITE);
        if woke == WAIT_OBJECT_0 + 2 {
            // DbgHelp can stall. Keep waiting for the process on this thread
            // so even a stuck dump cannot keep the watcher alive after exit.
            let dumps = folder.join(DUMPS);
            if std::thread::Builder::new()
                .spawn(move || {
                    write_dump(process as HANDLE, pid, fault, &dumps);
                    SetEvent(done as HANDLE);
                })
                .is_err()
            {
                SetEvent(done as HANDLE);
            }
            woke = WaitForMultipleObjects(2, waits.as_ptr(), 0, INFINITE);
        }
        let mut code = 0;
        if log_exit
            && woke == WAIT_OBJECT_0
            && GetExitCodeProcess(process as HANDLE, &mut code) != 0
        {
            crate::store::append_line(&folder.join("exit.log"), pid, &ended_line(code));
        }
    }
}

unsafe fn write_dump(process: HANDLE, pid: u32, fault: usize, dumps: &Path) {
    let mut at = Fault {
        thread: 0,
        pointers: 0,
    };
    let mut read = 0;
    let ok = unsafe {
        ReadProcessMemory(
            process,
            fault as *const c_void,
            (&raw mut at).cast(),
            size_of::<Fault>(),
            &mut read,
        )
    };
    if ok == 0 || at.pointers == 0 {
        return;
    }
    if crate::mcp::private::folder(dumps).is_err() {
        return;
    }
    let path = dumps.join(dump_name(pid));
    let Ok(file) = create_dump(&path) else {
        return;
    };
    let info = MINIDUMP_EXCEPTION_INFORMATION {
        ThreadId: at.thread,
        ExceptionPointers: at.pointers as *mut EXCEPTION_POINTERS,
        // The pointers are addresses in the crashed process.
        ClientPointers: 1,
    };
    let written = unsafe {
        MiniDumpWriteDump(
            process,
            pid,
            file.as_raw_handle(),
            MiniDumpNormal,
            &info,
            null(),
            null(),
        )
    };
    drop(file);
    if written == 0 {
        let _ = std::fs::remove_file(path);
    } else {
        prune(dumps);
    }
}

/// Live processes have distinct PIDs. While DbgHelp is writing, another
/// launch or watcher must neither delete this file nor count it as complete.
fn create_dump(path: &Path) -> std::io::Result<std::fs::File> {
    // A reused PID can leave an older dump with a different ACL. Replace it
    // with a new owner-only file. private::create also uses share mode zero.
    if path.try_exists()? {
        std::fs::remove_file(path)?;
    }
    crate::mcp::private::create(path)
}

/// Keeps the newest `KEEP_DUMPS` completed dumps of this executable.
fn prune(dumps: &Path) {
    let Ok(entries) = std::fs::read_dir(dumps) else {
        return;
    };
    let prefix = format!("{}.", exe_name());
    let files = entries
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .strip_prefix(&prefix)
                .and_then(|rest| rest.strip_suffix(".dmp"))
                .is_some_and(|pid| !pid.starts_with(['+', '0']) && pid.parse::<u32>().is_ok())
        })
        .filter_map(|entry| {
            if !entry.file_type().ok()?.is_file() {
                return None;
            }
            let path = entry.path();
            let file = std::fs::File::open(&path).ok()?;
            Some((file.metadata().ok()?.modified().ok()?, path))
        })
        .collect();
    for old in crate::last_run::beyond_newest(files, KEEP_DUMPS) {
        let _ = std::fs::remove_file(old);
    }
}

#[test]
fn pruning_leaves_unrelated_dumps_alone() {
    let dir = std::env::temp_dir().join(format!("sugento-prune-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    for pid in 1..=7 {
        std::fs::write(dir.join(dump_name(pid)), b"dump").unwrap();
    }
    let unrelated = dir.join("other.exe.1.dmp");
    std::fs::write(&unrelated, b"other").unwrap();
    let lookalike = dir.join(format!("{}.+8.dmp", exe_name()));
    std::fs::File::create(&lookalike)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    let writing = dir.join(dump_name(9));
    let file = create_dump(&writing).unwrap();
    file.set_modified(std::time::UNIX_EPOCH).unwrap();
    prune(&dir);
    assert!(unrelated.exists());
    assert!(lookalike.exists());
    assert!(writing.exists());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), KEEP_DUMPS + 3);
    drop(file);
    prune(&dir);
    assert!(!writing.exists());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), KEEP_DUMPS + 2);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn fixed_fields_fit_the_crash_line() {
    let mut line = TEMPLATE.to_vec();
    hex(&mut line[7..15], 0xc0000005);
    hex(&mut line[26..42], 0xabc);
    hex(&mut line[50..66], 0x100);
    hex(&mut line[73..81], 42);
    hex(&mut line[88..96], 10);
    assert_eq!(line, concat!("code=0xc0000005 address=0x0000000000000abc base=0x0000000000000100 tid=0x0000002a pid=0x0000000a version=", env!("CARGO_PKG_VERSION"), "\n").as_bytes());
}

#[test]
fn watcher_arguments_round_trip() {
    let folder = PathBuf::from(r"C:\Users\a b\Sugento");
    for (log, log_exit) in [(LOG_EXIT, true), (NO_EXIT_LOG, false)] {
        let args: Vec<OsString> = ["12", "4096", r"C:\Users\a b\Sugento", log]
            .map(OsString::from)
            .to_vec();
        assert_eq!(
            watch_args(&args),
            Some((12, 4096, folder.clone(), log_exit))
        );
        assert_eq!(watch_args(&args[..3]), None);
    }
    let bad: Vec<OsString> = ["x", "1", "f", LOG_EXIT].map(OsString::from).to_vec();
    assert_eq!(watch_args(&bad), None);
    let unknown: Vec<OsString> = ["1", "1", "f", "maybe"].map(OsString::from).to_vec();
    assert_eq!(watch_args(&unknown), None);
    assert!(dump_name(7).ends_with(".7.dmp"));
}
