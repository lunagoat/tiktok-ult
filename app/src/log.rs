//! Always-on log file: ~/.local/share/tiktok-ult/tiktok-ult.log (the previous
//! run is kept as tiktok-ult.log.1). stderr is redirected into it when not on
//! a terminal, so GTK/GStreamer warnings land there too. Panics are written
//! with a backtrace to both this log and crash.log.
//!
//! Use `tlog!("...")` for timestamped app events.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

static FILE: OnceLock<Mutex<File>> = OnceLock::new();

pub fn dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| ".".into()).join("tiktok-ult")
}

pub fn path() -> PathBuf {
    dir().join("tiktok-ult.log")
}

fn stamp() -> String {
    glib_now().unwrap_or_else(|| {
        let s = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        format!("unix {s}")
    })
}

fn glib_now() -> Option<String> {
    let t = gtk::glib::DateTime::now_local().ok()?;
    let base = t.format("%Y-%m-%d %H:%M:%S").ok()?;
    Some(format!("{base}.{:03}", t.microsecond() / 1000))
}

/// Open the log (rotating the previous one) and route stderr + panics into it.
pub fn init() {
    let d = dir();
    let _ = std::fs::create_dir_all(&d);
    let p = path();
    if p.exists() {
        let _ = std::fs::rename(&p, d.join("tiktok-ult.log.1"));
    }
    let Ok(f) = OpenOptions::new().create(true).append(true).open(&p) else { return };
    {
        use std::io::IsTerminal;
        use std::os::fd::AsRawFd;
        if !std::io::stderr().is_terminal() {
            // SAFETY: dup2 onto fd 2 at startup, before other threads write to it.
            unsafe {
                libc::dup2(f.as_raw_fd(), 2);
            }
        }
    }
    let _ = FILE.set(Mutex::new(f));
    write(&format!(
        "tiktok-ult {} started (pid {})",
        env!("CARGO_PKG_VERSION"),
        std::process::id()
    ));

    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let bt = std::backtrace::Backtrace::force_capture();
        let thread = std::thread::current().name().unwrap_or("?").to_string();
        let msg = format!("PANIC in thread '{thread}': {info}\n{bt}");
        write(&msg);
        if let Ok(mut c) = OpenOptions::new().create(true).append(true).open(dir().join("crash.log")) {
            let _ = writeln!(c, "--- {} {msg}\n", stamp());
        }
        default(info);
    }));
}

/// Append one timestamped line (also echoed to a terminal's stderr).
pub fn write(msg: &str) {
    let line = format!("[{}] {msg}\n", stamp());
    match FILE.get() {
        Some(f) => {
            if let Ok(mut f) = f.lock() {
                let _ = f.write_all(line.as_bytes());
            }
            use std::io::IsTerminal;
            if std::io::stderr().is_terminal() {
                eprint!("{line}");
            }
        }
        None => eprint!("{line}"),
    }
}

#[macro_export]
macro_rules! tlog {
    ($($arg:tt)*) => { $crate::log::write(&format!($($arg)*)) };
}
