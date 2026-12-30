//! Optional scheduling hint for a dedicated, single-GPU worker.
use anyhow::{Result, ensure};
use libloading::Library;
use std::ffi::{c_int, c_uint};

/// Apply before AFX initializes the primary context. Retain the driver until
/// all SDK handles are gone. Never reconfigure an already-active context.
pub fn configure_cuda() -> Result<Library> {
    type Init = unsafe extern "C" fn(c_uint) -> c_int;
    type Device = unsafe extern "C" fn(*mut c_int, c_int) -> c_int;
    type State = unsafe extern "C" fn(c_int, *mut c_uint, *mut c_int) -> c_int;
    type SetFlags = unsafe extern "C" fn(c_int, c_uint) -> c_int;
    const SCHED_MASK: c_uint = 7;
    const BLOCKING_SYNC: c_uint = 4;
    // SAFETY: CUDA driver ABI, device 0 is scoped by the worker's environment.
    // All out-parameters are initialized, writable and live during each call.
    unsafe {
        let driver = Library::new("libcuda.so.1")?;
        let mut device = 0;
        let mut flags = 0;
        let mut active = 0;
        ensure!(driver.get::<Init>(b"cuInit")?(0) == 0, "cuInit failed");
        ensure!(
            driver.get::<Device>(b"cuDeviceGet")?(&mut device, 0) == 0,
            "CUDA device unavailable"
        );
        ensure!(
            driver.get::<State>(b"cuDevicePrimaryCtxGetState")?(device, &mut flags, &mut active)
                == 0,
            "CUDA state unavailable"
        );
        if active == 0 {
            let desired = (flags & !SCHED_MASK) | BLOCKING_SYNC;
            ensure!(
                driver.get::<SetFlags>(b"cuDevicePrimaryCtxSetFlags_v2")?(device, desired) == 0,
                "CUDA scheduling hint unavailable"
            );
        }
        Ok(driver)
    }
}

/// Configure the opt-in, profiled AFX workspace experiment in the worker
/// only. A true return means the module was requested. CUDA placement is
/// advisory and must be measured independently of per-PID memory accounting.
pub fn configure_workspace(
    child: &mut std::process::Command,
    worker: &std::path::Path,
    root: &std::path::Path,
    gpu: &crate::Gpu,
    effect: &str,
) -> bool {
    if !cfg!(all(
        target_arch = "x86_64",
        target_os = "linux",
        target_env = "gnu"
    )) || gpu.architecture != "sm_89"
        || gpu.name != "NVIDIA GeForce RTX 4080 SUPER"
        || !matches!(effect, "noise" | "room_echo" | "noise_room_echo" | "bnr2")
        || std::env::var_os("LD_AUDIT").is_some()
        || std::env::var_os("LD_PRELOAD").is_some()
        || !std::fs::read_to_string(root.join("version.h")).is_ok_and(|text| {
            text.lines()
                .any(|line| line.trim() == r#"#define NVAUDIOEFFECTS_VERSION "2.1.0.10""#)
        })
        || !nvml_wrapper::Nvml::init()
            .and_then(|api| api.sys_driver_version())
            .is_ok_and(|v| v == "620.85.02")
    {
        return false;
    }
    let Ok(exe) = worker.canonicalize() else {
        return false;
    };
    let module = exe.with_file_name("libbroadcast_workspace.so");
    // glibc expands tokens and accepts a colon-delimited list. Permit only
    // one fixed sibling of the worker in the application's trusted directory.
    if exe.file_name() != Some("linux-broadcast-afx".as_ref())
        || !module.is_file()
        || module.is_symlink()
        || module
            .as_os_str()
            .as_encoded_bytes()
            .iter()
            .any(|c| matches!(c, b':' | b'$'))
    {
        return false;
    }
    child
        .env("LD_AUDIT", module)
        .env("BROADCAST_WORKSPACE_EFFECT", effect);
    true
}
