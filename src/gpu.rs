//! Starts the GPU faster on Windows (#527).
//!
//! iced asks wgpu for every backend. On Windows that sets up Vulkan, DX12
//! and OpenGL, and DX12 makes a test device on every display adapter: 0.5 s
//! to several seconds of each start. When Vulkan has a real GPU, wgpu then
//! picks that Vulkan GPU anyway: it keeps the best kind of GPU (discrete,
//! then integrated), and Vulkan comes first when two are the same kind.
//!
//! So while the app starts, a thread asks Vulkan alone for its GPUs. If one
//! is a real (discrete or integrated) GPU, `WGPU_BACKEND=vulkan` tells iced
//! to set up only Vulkan. In every other case (no Vulkan driver, only a
//! software or virtual adapter, the check failed) iced does what it always
//! did. Setting `WGPU_BACKEND` or `ICED_BACKEND` yourself turns the check
//! off, and `WGPU_BACKEND=vulkan,dx12,gl` gets the old start back. Remote
//! Desktop sessions are left alone: Vulkan may list the GPU there and still
//! not draw to the window, and only the full list falls back to DX12.

use iced::wgpu;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

type Check = std::thread::JoinHandle<Option<wgpu::Instance>>;

/// The running check, from `start` until `choose`.
static CHECK: Mutex<Option<Check>> = Mutex::new(None);
/// The check's Vulkan instance. Kept open until the window's GPU is set up:
/// iced's own Vulkan instance then starts in a fraction of the time, as the
/// driver is already loaded.
static KEPT: Mutex<Option<wgpu::Instance>> = Mutex::new(None);
/// `WGPU_BACKEND` was set by `choose` and is still in the environment.
static SET: AtomicBool = AtomicBool::new(false);
/// `ready` has run.
static READY: AtomicBool = AtomicBool::new(false);

/// Call in `main` before the window opens: starts the check on its own
/// thread, so it overlaps the rest of the start. Windows only.
pub fn start() {
    #[cfg(windows)]
    {
        let wanted = should_check(
            std::env::var_os("WGPU_BACKEND").is_some(),
            std::env::var_os("ICED_BACKEND").is_some(),
            remote_session(),
        );
        if !wanted {
            return;
        }
        let check = std::thread::Builder::new()
            .name("gpu check".into())
            .spawn(vulkan_gpu)
            .ok();
        *CHECK.lock().unwrap_or_else(|e| e.into_inner()) = check;
    }
}

/// Call at the end of `boot`, before iced sets up the GPU: waits for the
/// check and, if Vulkan has a real GPU, asks iced for Vulkan alone.
pub fn choose() {
    let check = CHECK.lock().unwrap_or_else(|e| e.into_inner()).take();
    let Some(check) = check else {
        return;
    };
    // A panic in the driver is a failed check: the full list is used.
    match check.join() {
        Ok(Some(instance)) => {
            // SAFETY: Windows only (no check runs elsewhere), where the
            // environment is guarded by std's lock and the system's; iced
            // reads it on this thread.
            unsafe { std::env::set_var("WGPU_BACKEND", "vulkan") };
            SET.store(true, Ordering::Relaxed);
            *KEPT.lock().unwrap_or_else(|e| e.into_inner()) = Some(instance);
            crate::perf::mark("GPU check: Vulkan has a real GPU, Vulkan alone");
        }
        _ => crate::perf::mark("GPU check: no real Vulkan GPU, all backends"),
    }
}

/// Call from `view`: the first view is built after iced set up the GPU.
/// Takes `WGPU_BACKEND` back out of the environment, so agents and the
/// programs they start do not get it, and closes the check's instance.
pub fn ready() {
    if READY.load(Ordering::Relaxed) || READY.swap(true, Ordering::Relaxed) {
        return;
    }
    if SET.swap(false, Ordering::Relaxed) {
        // SAFETY: as in `choose`.
        unsafe { std::env::remove_var("WGPU_BACKEND") };
    }
    if let Some(instance) = KEPT.lock().unwrap_or_else(|e| e.into_inner()).take() {
        // Closing it unloads nothing iced uses, but costs a few ms.
        std::thread::spawn(move || drop(instance));
    }
}

/// The check: Vulkan's instance if it lists a real GPU.
#[cfg(windows)]
fn vulkan_gpu() -> Option<wgpu::Instance> {
    // The same instance settings as iced, with Vulkan alone.
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::VULKAN,
        flags: wgpu::InstanceFlags::empty(),
        ..Default::default()
    });
    let kinds: Vec<_> = instance
        .enumerate_adapters(wgpu::Backends::VULKAN)
        .iter()
        .map(|adapter| adapter.get_info().device_type)
        .collect();
    has_real_gpu(&kinds).then_some(instance)
}

/// Remote Desktop: the session draws on a remote display adapter.
#[cfg(windows)]
fn remote_session() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION};
    // SAFETY: reads one system value.
    unsafe { GetSystemMetrics(SM_REMOTESESSION) != 0 }
}

/// Whether to check at all: not when the user picked a backend or renderer,
/// and not over Remote Desktop.
#[cfg_attr(not(windows), allow(dead_code))]
fn should_check(wgpu_backend_set: bool, iced_backend_set: bool, remote: bool) -> bool {
    !wgpu_backend_set && !iced_backend_set && !remote
}

/// Whether Vulkan alone gets the same GPU the full list would: it lists a
/// discrete or integrated GPU. A software (CPU), virtual or unknown adapter
/// is not enough: DX12 or OpenGL may have a real GPU then.
#[cfg_attr(not(windows), allow(dead_code))]
fn has_real_gpu(kinds: &[wgpu::DeviceType]) -> bool {
    kinds.iter().any(|kind| {
        matches!(
            kind,
            wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wgpu::DeviceType::{Cpu, DiscreteGpu, IntegratedGpu, Other, VirtualGpu};

    #[test]
    fn checks_only_when_nothing_was_picked_and_not_remote() {
        assert!(should_check(false, false, false));
        // The user's own WGPU_BACKEND or ICED_BACKEND wins.
        assert!(!should_check(true, false, false));
        assert!(!should_check(false, true, false));
        // Remote Desktop keeps the full list (DX12 can draw there).
        assert!(!should_check(false, false, true));
    }

    #[test]
    fn vulkan_alone_only_with_a_real_gpu() {
        assert!(has_real_gpu(&[DiscreteGpu]));
        assert!(has_real_gpu(&[IntegratedGpu]));
        // A laptop with both, in either order.
        assert!(has_real_gpu(&[IntegratedGpu, DiscreteGpu]));
        assert!(has_real_gpu(&[Cpu, DiscreteGpu]));
        // No Vulkan driver, or only software or virtual adapters: all backends.
        assert!(!has_real_gpu(&[]));
        assert!(!has_real_gpu(&[Cpu]));
        assert!(!has_real_gpu(&[VirtualGpu]));
        assert!(!has_real_gpu(&[Other]));
        assert!(!has_real_gpu(&[Cpu, VirtualGpu, Other]));
    }

    #[test]
    fn nothing_changes_without_a_check() {
        // Headless tests boot and view without `start`: no env change.
        choose();
        assert!(!SET.load(Ordering::Relaxed));
    }
}
