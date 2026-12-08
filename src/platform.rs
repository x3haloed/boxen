//! Exercise the blocking primitives supplied by the actual shipped executable.
use crate::Result;
use serde_json::{Value, json};
use std::{
    sync::{Arc, Condvar, Mutex, mpsc},
    time::{Duration, Instant},
};

// Cosmopolitan 4.0.2 passes a signed int expectation to XNU's uint64_t API.
// Rust's thread parker uses u32::MAX, which must be zero-extended for a
// 32-bit comparison. Sign extension causes immediate returns and channel
// busy-spinning. Keep 64-bit operations intact. Remove when a pinned compiler
// fixes this ABI boundary and platform-smoke passes without the wrapper.
#[cfg(cosmo)]
unsafe extern "C" {
    fn __real_ulock_wait(
        op: u32,
        address: *mut std::ffi::c_void,
        value: u64,
        timeout: u32,
    ) -> std::ffi::c_int;
}
#[cfg(cosmo)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __wrap_ulock_wait(
    op: u32,
    address: *mut std::ffi::c_void,
    value: u64,
    timeout: u32,
) -> std::ffi::c_int {
    let value = if matches!(op & 255, 1 | 3) {
        u64::from(value as u32)
    } else {
        value
    };
    // No logging here: the logger itself depends on these primitives.
    unsafe { __real_ulock_wait(op, address, value, timeout) }
}

/// APE Rust targets are Linux at build time, even when the loaded artifact is
/// running on macOS or Windows. Read the pinned Cosmopolitan runtime ABI instead.
pub fn host_os() -> &'static str {
    #[cfg(cosmo)]
    {
        unsafe extern "C" {
            static __hostos: std::ffi::c_int;
        }
        // Immutable after Cosmopolitan startup; values are defined by libc/dce.h.
        match unsafe { __hostos } {
            1 => "linux",
            2 => "baremetal",
            4 => "windows",
            8 => "macos",
            16 => "openbsd",
            32 => "freebsd",
            64 => "netbsd",
            _ => "unknown",
        }
    }
    #[cfg(not(cosmo))]
    {
        std::env::consts::OS
    }
}

/// Rust's Linux-target current_exe uses /proc even when the APE runs on macOS.
/// Cosmopolitan resolves the application separately from its APE interpreter.
pub fn executable() -> Result<std::path::PathBuf> {
    #[cfg(cosmo)]
    {
        use std::os::unix::ffi::OsStrExt;
        unsafe extern "C" {
            fn GetProgramExecutableName() -> *const std::ffi::c_char;
        }
        // SAFETY: Cosmopolitan returns its NUL-terminated startup-owned executable path.
        let pointer = unsafe { GetProgramExecutableName() };
        if pointer.is_null() {
            return Err("Cosmopolitan executable path is unavailable".into());
        }
        let path = unsafe { std::ffi::CStr::from_ptr(pointer) };
        Ok(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(
            path.to_bytes(),
        )))
    }
    #[cfg(not(cosmo))]
    {
        Ok(std::env::current_exe()?)
    }
}

/// Host-local civil time, with daylight-saving rules supplied by the host.
pub(crate) fn local_day_time(ms: u64) -> Option<String> {
    let seconds = libc::time_t::try_from(ms / 1000).ok()?;
    let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
    #[cfg(unix)]
    let ok = unsafe { !libc::localtime_r(&seconds, tm.as_mut_ptr()).is_null() };
    #[cfg(windows)]
    let ok = unsafe { libc::localtime_s(tm.as_mut_ptr(), &seconds) == 0 };
    if !ok {
        return None;
    }
    // The host initializes tm on success.
    let tm = unsafe { tm.assume_init() };
    let day = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ]
    .get(tm.tm_wday as usize)?;
    let hour = (tm.tm_hour + 11) % 12 + 1;
    let period = if tm.tm_hour < 12 { "AM" } else { "PM" };
    Some(format!("{day}, {hour}:{:02} {period}", tm.tm_min))
}

pub fn check() -> Result<Value> {
    let pair = Arc::new((Mutex::new(false), Condvar::new()));
    let start = Instant::now();
    let budget = Duration::from_millis(200);
    let mut wakes = 0;
    let mut guard = pair.0.lock().unwrap();
    loop {
        let remaining = budget.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            break;
        }
        let (next, result) = pair.1.wait_timeout(guard, remaining).unwrap();
        guard = next;
        wakes += 1;
        if result.timed_out() {
            break;
        }
        if wakes >= 100 {
            return Err(format!("condition-variable wait returned {wakes} times in {} ms without notification; blocking substrate is broken",start.elapsed().as_millis()).into());
        }
    }
    drop(guard);
    let condvar_ms = start.elapsed().as_millis();
    if condvar_ms < 150 {
        return Err("condition-variable timeout returned too early".into());
    }
    let notify = pair.clone();
    let worker = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        *notify.0.lock().unwrap() = true;
        notify.1.notify_all();
    });
    let start = Instant::now();
    let mut guard = pair.0.lock().unwrap();
    let mut notifications = 0;
    while !*guard {
        let (next, result) = pair.1.wait_timeout(guard, Duration::from_secs(2)).unwrap();
        guard = next;
        notifications += 1;
        if result.timed_out() || notifications >= 100 {
            return Err(
                "condition-variable notification did not wake a blocking waiter correctly".into(),
            );
        }
    }
    let notify_ms = start.elapsed().as_millis();
    drop(guard);
    worker.join().map_err(|_| "notification worker panicked")?;
    let (sender, receiver) = mpsc::channel::<()>();
    let start = Instant::now();
    assert!(matches!(
        receiver.recv_timeout(budget),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    let channel_ms = start.elapsed().as_millis();
    drop(sender);
    if channel_ms < 150 {
        return Err("channel timeout returned too early".into());
    }
    Ok(
        json!({"os":host_os(),"architecture":std::env::consts::ARCH,"condition_variable_ms":condvar_ms,"condition_variable_wakes":wakes,"notification_ms":notify_ms,
        "notification_wakes":notifications,"channel_timeout_ms":channel_ms,"ok":true}),
    )
}
