//! Available commit/virtual memory, a pre-WeiDU memory gate, and cheap peak-RSS sampling.
//!
//! WeiDU out-of-memory on Windows is usually system commit exhaustion, not a 32-bit
//! address-space cap. The gate waits until enough commit is free before the next
//! WeiDU process. It never asks the user to change the page file.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Bytes in one gibibyte, used for the user-facing "X GB free" strings.
pub const BYTES_PER_GB: u64 = 1024 * 1024 * 1024;

/// Default free-commit floor before a normal WeiDU process. `0` disables the gate.
pub const DEFAULT_MEMORY_THRESHOLD_GB: f64 = 2.0;
/// Higher floor for `isolate_components` mods (each component still needs a large heap).
pub const DEFAULT_ISOLATE_MEMORY_THRESHOLD_GB: f64 = 8.0;
/// Minutes to wait below the threshold before asking the user. `0` asks immediately.
pub const DEFAULT_MEMORY_WAIT_TIMEOUT_MINUTES: u32 = 5;
/// How often the wait loop re-reads free memory and refreshes the status line.
pub const MEMORY_RECHECK: Duration = Duration::from_secs(3);
/// Abort is polled more often than the memory re-check so Abort stays responsive.
const ABORT_POLL: Duration = Duration::from_millis(200);

/// Reads currently available virtual/commit memory.
pub trait MemoryProvider: Send + Sync {
    /// Available commit (Windows) or a cross-platform stand-in, in bytes.
    /// `None` means the reading is unavailable; the gate then proceeds.
    fn available_bytes(&self) -> Option<u64>;
}

/// Live OS reading.
pub struct SystemMemory;

impl MemoryProvider for SystemMemory {
    fn available_bytes(&self) -> Option<u64> {
        system_available_bytes()
    }
}

/// What the wait loop should do after the timeout dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryWaitChoice {
    /// Reset the timeout and keep waiting.
    KeepWaiting,
    /// Start WeiDU even though free memory is still below the threshold.
    ContinueAnyway,
    /// Stop the install.
    Abort,
}

/// Outcome of [`wait_for_memory`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryGateOutcome {
    /// Enough memory was free (or the gate is off / unreadable).
    Ready,
    /// The user chose to continue below the threshold.
    ContinuedAnyway,
    /// Abort was requested while waiting.
    Cancelled,
}

/// Settings for one gate check.
#[derive(Debug, Clone, Copy)]
pub struct MemoryGateSettings {
    /// Required free bytes. `0` turns the gate off.
    pub need_bytes: u64,
    /// How long to wait before asking. Zero asks on the first shortfall.
    pub timeout: Duration,
    pub recheck: Duration,
}

impl MemoryGateSettings {
    pub fn disabled() -> Self {
        Self {
            need_bytes: 0,
            timeout: Duration::ZERO,
            recheck: MEMORY_RECHECK,
        }
    }
}

/// Format bytes as a short GB string (`1.5`).
pub fn format_gb(bytes: u64) -> String {
    let gb = bytes as f64 / BYTES_PER_GB as f64;
    if (gb - gb.round()).abs() < 0.05 {
        format!("{:.0}", gb.round())
    } else {
        format!("{gb:.1}")
    }
}

/// Status line shown while the gate is waiting.
pub fn waiting_message(free_bytes: u64, need_bytes: u64) -> String {
    format!(
        "Waiting for memory: {} GB free, need {} GB",
        format_gb(free_bytes),
        format_gb(need_bytes)
    )
}

/// Convert a GB setting to bytes. Non-finite or negative values become `0` (off).
pub fn gb_to_bytes(gb: f64) -> u64 {
    if !gb.is_finite() || gb <= 0.0 {
        0
    } else {
        (gb * BYTES_PER_GB as f64).round() as u64
    }
}

/// Threshold for the next WeiDU process. `base_gb == 0` turns the gate off for every mod.
/// Isolated mods use the higher of the configured threshold and the isolate floor.
pub fn threshold_bytes(base_gb: f64, isolate_components: bool) -> u64 {
    let base = gb_to_bytes(base_gb);
    if base == 0 {
        return 0;
    }
    if isolate_components {
        base.max(gb_to_bytes(DEFAULT_ISOLATE_MEMORY_THRESHOLD_GB))
    } else {
        base
    }
}

/// Wait until `provider` reports at least `settings.need_bytes`, or the user decides.
///
/// The loop polls `cancel` frequently so Abort stays live. It does not touch the
/// WeiDU stall watchdog: no child is running yet. `on_status` is called with the
/// waiting line whenever the reading is refreshed. `ask` is invoked after each
/// timeout; returning `None` means "no UI, keep waiting and ask again after the
/// next timeout".
pub fn wait_for_memory(
    provider: &dyn MemoryProvider,
    settings: MemoryGateSettings,
    cancel: Option<&AtomicBool>,
    mut on_status: impl FnMut(&str),
    mut ask: impl FnMut(u64, u64) -> Option<MemoryWaitChoice>,
) -> MemoryGateOutcome {
    if settings.need_bytes == 0 {
        return MemoryGateOutcome::Ready;
    }
    let recheck = if settings.recheck.is_zero() {
        MEMORY_RECHECK
    } else {
        settings.recheck
    };
    let mut deadline = Instant::now() + settings.timeout;
    let mut last_status = Instant::now()
        .checked_sub(recheck)
        .unwrap_or_else(Instant::now);

    loop {
        if cancel_set(cancel) {
            return MemoryGateOutcome::Cancelled;
        }
        let Some(free) = provider.available_bytes() else {
            // Unreadable memory is not a reason to block the install.
            return MemoryGateOutcome::Ready;
        };
        if free >= settings.need_bytes {
            return MemoryGateOutcome::Ready;
        }
        if last_status.elapsed() >= recheck {
            on_status(&waiting_message(free, settings.need_bytes));
            last_status = Instant::now();
        }
        let timed_out = settings.timeout.is_zero() || Instant::now() >= deadline;
        if timed_out {
            on_status(&waiting_message(free, settings.need_bytes));
            match ask(free, settings.need_bytes) {
                Some(MemoryWaitChoice::ContinueAnyway) => {
                    return MemoryGateOutcome::ContinuedAnyway;
                }
                Some(MemoryWaitChoice::Abort) => return MemoryGateOutcome::Cancelled,
                Some(MemoryWaitChoice::KeepWaiting) => {
                    deadline = Instant::now() + settings.timeout.max(recheck);
                }
                None => {
                    // Headless: keep waiting, and surface the dialog again after another timeout.
                    deadline = Instant::now() + settings.timeout.max(recheck);
                }
            }
        }
        sleep_abortable(ABORT_POLL.min(recheck), cancel);
    }
}

fn cancel_set(cancel: Option<&AtomicBool>) -> bool {
    cancel
        .map(|flag| flag.load(Ordering::SeqCst))
        .unwrap_or(false)
}

fn sleep_abortable(total: Duration, cancel: Option<&AtomicBool>) {
    let slice = Duration::from_millis(50);
    let start = Instant::now();
    while start.elapsed() < total {
        if cancel_set(cancel) {
            return;
        }
        std::thread::sleep(slice.min(total.saturating_sub(start.elapsed())));
    }
}

/// Peak resident memory of `pid`, if the OS exposes it cheaply.
pub fn process_peak_rss_bytes(pid: u32) -> Option<u64> {
    peak_rss_bytes(pid)
}

#[cfg(windows)]
fn system_available_bytes() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        dwMemoryLoad: 0,
        ullTotalPhys: 0,
        ullAvailPhys: 0,
        ullTotalPageFile: 0,
        ullAvailPageFile: 0,
        ullTotalVirtual: 0,
        ullAvailVirtual: 0,
        ullAvailExtendedVirtual: 0,
    };
    let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
    if ok == 0 {
        None
    } else {
        // AvailPageFile is remaining commit (RAM + page file), which is the limit WeiDU hits.
        Some(status.ullAvailPageFile)
    }
}

#[cfg(windows)]
fn peak_rss_bytes(pid: u32) -> Option<u64> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    unsafe {
        let mut handle: HANDLE = OpenProcess(
            PROCESS_QUERY_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            pid,
        );
        if handle.is_null() {
            handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        }
        if handle.is_null() {
            return None;
        }
        let mut counters = PROCESS_MEMORY_COUNTERS {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            PageFaultCount: 0,
            PeakWorkingSetSize: 0,
            WorkingSetSize: 0,
            QuotaPeakPagedPoolUsage: 0,
            QuotaPagedPoolUsage: 0,
            QuotaPeakNonPagedPoolUsage: 0,
            QuotaNonPagedPoolUsage: 0,
            PagefileUsage: 0,
            PeakPagefileUsage: 0,
        };
        let ok = GetProcessMemoryInfo(handle, &mut counters, counters.cb);
        CloseHandle(handle);
        if ok == 0 {
            None
        } else if counters.PeakPagefileUsage > 0 {
            Some(counters.PeakPagefileUsage as u64)
        } else {
            Some(counters.PeakWorkingSetSize as u64)
        }
    }
}

#[cfg(target_os = "linux")]
fn system_available_bytes() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let mut avail = None;
    let mut swap_free = None;
    let mut commit_limit = None;
    let mut committed = None;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let key = parts.next()?;
        let value_kb: u64 = parts.next()?.parse().ok()?;
        let bytes = value_kb.saturating_mul(1024);
        match key {
            "MemAvailable:" => avail = Some(bytes),
            "SwapFree:" => swap_free = Some(bytes),
            "CommitLimit:" => commit_limit = Some(bytes),
            "Committed_AS:" => committed = Some(bytes),
            _ => {}
        }
    }
    if let (Some(limit), Some(used)) = (commit_limit, committed) {
        return Some(limit.saturating_sub(used));
    }
    Some(avail?.saturating_add(swap_free.unwrap_or(0)))
}

#[cfg(target_os = "linux")]
fn peak_rss_bytes(pid: u32) -> Option<u64> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb.saturating_mul(1024));
        }
    }
    None
}

#[cfg(all(unix, not(target_os = "linux")))]
fn system_available_bytes() -> Option<u64> {
    // Best-effort fallback: free pages plus the inactive queue, from `vm_stat` when present.
    let output = std::process::Command::new("vm_stat").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut page_size = 4096u64;
    let mut free_pages = 0u64;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Mach Virtual Memory Statistics: (page size of ") {
            if let Some(num) = rest.split_whitespace().next() {
                page_size = num.parse().unwrap_or(page_size);
            }
        }
        let pages = |label: &str| -> Option<u64> {
            line.strip_prefix(label)?
                .trim()
                .trim_end_matches('.')
                .parse()
                .ok()
        };
        if let Some(n) = pages("Pages free:") {
            free_pages = free_pages.saturating_add(n);
        }
        if let Some(n) = pages("Pages inactive:") {
            free_pages = free_pages.saturating_add(n);
        }
        if let Some(n) = pages("Pages speculative:") {
            free_pages = free_pages.saturating_add(n);
        }
    }
    Some(free_pages.saturating_mul(page_size))
}

#[cfg(all(unix, not(target_os = "linux")))]
fn peak_rss_bytes(pid: u32) -> Option<u64> {
    let output = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let kb: u64 = String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .ok()?;
    Some(kb.saturating_mul(1024))
}

#[cfg(not(any(windows, unix)))]
fn system_available_bytes() -> Option<u64> {
    None
}

#[cfg(not(any(windows, unix)))]
fn peak_rss_bytes(_pid: u32) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;
    use std::sync::Arc;

    struct FakeMemory {
        free: AtomicU64,
    }

    impl MemoryProvider for FakeMemory {
        fn available_bytes(&self) -> Option<u64> {
            Some(self.free.load(Ordering::SeqCst))
        }
    }

    #[test]
    fn gate_off_when_threshold_is_zero() {
        let fake = FakeMemory {
            free: AtomicU64::new(1),
        };
        let outcome = wait_for_memory(
            &fake,
            MemoryGateSettings {
                need_bytes: 0,
                timeout: Duration::from_secs(30),
                recheck: Duration::from_millis(10),
            },
            None,
            |_| panic!("gate off must not report waiting"),
            |_, _| panic!("gate off must not ask"),
        );
        assert_eq!(outcome, MemoryGateOutcome::Ready);
    }

    #[test]
    fn gate_proceeds_when_enough_memory_is_free() {
        let fake = FakeMemory {
            free: AtomicU64::new(4 * BYTES_PER_GB),
        };
        let outcome = wait_for_memory(
            &fake,
            MemoryGateSettings {
                need_bytes: 2 * BYTES_PER_GB,
                timeout: Duration::from_secs(30),
                recheck: Duration::from_millis(10),
            },
            None,
            |_| {},
            |_, _| panic!("should not ask"),
        );
        assert_eq!(outcome, MemoryGateOutcome::Ready);
    }

    #[test]
    fn gate_waits_then_proceeds_when_memory_frees_up() {
        let fake = Arc::new(FakeMemory {
            free: AtomicU64::new(BYTES_PER_GB),
        });
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_clone = Arc::clone(&seen);
        let raiser = Arc::clone(&fake);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(40));
            raiser.free.store(3 * BYTES_PER_GB, Ordering::SeqCst);
        });
        let outcome = wait_for_memory(
            fake.as_ref(),
            MemoryGateSettings {
                need_bytes: 2 * BYTES_PER_GB,
                timeout: Duration::from_secs(5),
                recheck: Duration::from_millis(15),
            },
            None,
            |msg| seen_clone.lock().unwrap().push(msg.to_string()),
            |_, _| panic!("memory recovered before the timeout"),
        );
        assert_eq!(outcome, MemoryGateOutcome::Ready);
        let lines = seen.lock().unwrap();
        assert!(
            lines.iter().any(|l| l.starts_with("Waiting for memory:")),
            "{lines:?}"
        );
        assert!(lines.iter().any(|l| l.contains("need 2 GB")), "{lines:?}");
    }

    #[test]
    fn gate_asks_after_timeout_and_honors_continue_and_abort() {
        let fake = FakeMemory {
            free: AtomicU64::new(BYTES_PER_GB),
        };
        let settings = MemoryGateSettings {
            need_bytes: 2 * BYTES_PER_GB,
            timeout: Duration::from_millis(20),
            recheck: Duration::from_millis(10),
        };
        let continued = wait_for_memory(
            &fake,
            settings,
            None,
            |_| {},
            |_, _| Some(MemoryWaitChoice::ContinueAnyway),
        );
        assert_eq!(continued, MemoryGateOutcome::ContinuedAnyway);

        let aborted = wait_for_memory(
            &fake,
            settings,
            None,
            |_| {},
            |_, _| Some(MemoryWaitChoice::Abort),
        );
        assert_eq!(aborted, MemoryGateOutcome::Cancelled);
    }

    #[test]
    fn gate_keep_waiting_asks_again_until_memory_recovers() {
        let fake = Arc::new(FakeMemory {
            free: AtomicU64::new(BYTES_PER_GB),
        });
        let asks = Arc::new(AtomicU64::new(0));
        let asks_clone = Arc::clone(&asks);
        let raiser = Arc::clone(&fake);
        let outcome = wait_for_memory(
            fake.as_ref(),
            MemoryGateSettings {
                need_bytes: 2 * BYTES_PER_GB,
                timeout: Duration::from_millis(25),
                recheck: Duration::from_millis(10),
            },
            None,
            |_| {},
            move |_, _| {
                let n = asks_clone.fetch_add(1, Ordering::SeqCst) + 1;
                if n >= 2 {
                    raiser.free.store(4 * BYTES_PER_GB, Ordering::SeqCst);
                }
                Some(MemoryWaitChoice::KeepWaiting)
            },
        );
        assert_eq!(outcome, MemoryGateOutcome::Ready);
        assert!(asks.load(Ordering::SeqCst) >= 1);
    }

    #[test]
    fn gate_abort_flag_stops_the_wait() {
        let fake = FakeMemory {
            free: AtomicU64::new(1),
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            flag.store(true, Ordering::SeqCst);
        });
        let outcome = wait_for_memory(
            &fake,
            MemoryGateSettings {
                need_bytes: 2 * BYTES_PER_GB,
                timeout: Duration::from_secs(30),
                recheck: Duration::from_millis(10),
            },
            Some(cancel.as_ref()),
            |_| {},
            |_, _| None,
        );
        assert_eq!(outcome, MemoryGateOutcome::Cancelled);
    }

    #[test]
    fn isolate_threshold_is_higher_unless_gate_is_off() {
        assert_eq!(threshold_bytes(0.0, true), 0);
        assert_eq!(threshold_bytes(2.0, false), 2 * BYTES_PER_GB);
        assert_eq!(
            threshold_bytes(2.0, true),
            gb_to_bytes(DEFAULT_ISOLATE_MEMORY_THRESHOLD_GB)
        );
        assert_eq!(threshold_bytes(12.0, true), 12 * BYTES_PER_GB);
    }

    #[test]
    fn system_memory_reading_is_available_on_this_host() {
        let free = SystemMemory.available_bytes();
        assert!(free.is_some(), "expected a memory reading on the test host");
        assert!(free.unwrap() > 0);
    }
}
