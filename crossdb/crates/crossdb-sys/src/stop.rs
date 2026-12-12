//! A process stop request from the operating system (ARCH 4, JAM-671; wiki ARCH-Chassis-HTTP-Format, "Shutdown"):
//! SIGTERM or SIGINT on Linux, Ctrl+C, Ctrl+Break or a console close on Windows. [`install`] returns a flag that
//! becomes true when one arrives; the caller polls it from its own event loop.
//!
//! - Linux: the signals are blocked in the calling thread, so every thread it starts afterwards inherits the mask
//!   ([pthread_sigmask(3)](https://man7.org/linux/man-pages/man3/pthread_sigmask.3.html): "A new thread inherits a
//!   copy of its creator's signal mask"), and a dedicated thread takes them with `rt_sigtimedwait`
//!   ([sigwaitinfo(2)](https://man7.org/linux/man-pages/man2/sigwaitinfo.2.html)). Call it before starting other
//!   threads.
//! - Windows: a console control handler
//!   ([SetConsoleCtrlHandler](https://learn.microsoft.com/en-us/windows/console/setconsolectrlhandler),
//!   [HandlerRoutine](https://learn.microsoft.com/en-us/windows/console/handlerroutine)) sets the flag and reports
//!   the event handled.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Starts listening for a stop request. Every call returns the same flag.
pub fn install() -> io::Result<Arc<AtomicBool>> {
    static FLAG: std::sync::OnceLock<Arc<AtomicBool>> = std::sync::OnceLock::new();
    if let Some(f) = FLAG.get() {
        return Ok(Arc::clone(f));
    }
    let flag = Arc::new(AtomicBool::new(false));
    platform(&flag)?;
    Ok(Arc::clone(FLAG.get_or_init(|| flag)))
}

#[cfg(target_os = "linux")]
fn platform(flag: &Arc<AtomicBool>) -> io::Result<()> {
    use crate::isolation::{SIGINT, SIGTERM, block_signals, wait_signal};
    block_signals(&[SIGTERM, SIGINT])?;
    let flag = Arc::clone(flag);
    std::thread::Builder::new()
        .name("stop-signal".into())
        .spawn(move || {
            while wait_signal(&[SIGTERM, SIGINT]).is_ok() {
                flag.store(true, Ordering::SeqCst);
            }
        })
        .map(drop)
}

#[cfg(windows)]
static WINDOWS_FLAG: std::sync::OnceLock<Arc<AtomicBool>> = std::sync::OnceLock::new();

#[cfg(windows)]
extern "system" fn on_ctrl(event: u32) -> i32 {
    // CTRL_C_EVENT 0, CTRL_BREAK_EVENT 1, CTRL_CLOSE_EVENT 2 (HandlerRoutine).
    if event <= 2 {
        if let Some(f) = WINDOWS_FLAG.get() {
            f.store(true, Ordering::SeqCst);
        }
        return 1;
    }
    0
}

#[cfg(windows)]
fn platform(flag: &Arc<AtomicBool>) -> io::Result<()> {
    let _ = WINDOWS_FLAG.set(Arc::clone(flag));
    // SAFETY: `on_ctrl` matches PHANDLER_ROUTINE (`BOOL WINAPI HandlerRoutine(DWORD)`), touches only a static
    // atomic, and stays valid for the life of the process; Add = TRUE (1) appends it to the handler list.
    if unsafe { crate::windows::SetConsoleCtrlHandler(Some(on_ctrl), 1) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn install_returns_one_flag() {
        // Installing blocks SIGTERM and SIGINT on this test thread only; nothing raises them here.
        let a = super::install().unwrap();
        let b = super::install().unwrap();
        assert!(std::sync::Arc::ptr_eq(&a, &b));
        assert!(!a.load(std::sync::atomic::Ordering::SeqCst));
    }
}
