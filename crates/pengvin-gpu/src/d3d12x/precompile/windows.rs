//! Measure the process doing the work. The Explorer launcher and supervisor
//! spend most of the pass waiting, so their CPU time is not representative.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use pengvin_linux::winapi;

mod display;
pub(in crate::d3d12x) mod driver;

fn cpu_time(process: winapi::HANDLE) -> Option<Duration> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetProcessTimes(
            process: winapi::HANDLE,
            created: *mut u64,
            exited: *mut u64,
            kernel: *mut u64,
            user: *mut u64,
        ) -> i32;
    }
    let (mut created, mut exited, mut kernel, mut user) = (0, 0, 0, 0);
    // SAFETY: the caller holds a live process handle and the four FILETIME
    // outputs each have two consecutive 32-bit words.
    let ok = unsafe {
        GetProcessTimes(
            process,
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    (ok != 0).then(|| Duration::from_nanos((kernel + user).saturating_mul(100)))
}

/// In the CPU-only self-test each worker holds its job until every other
/// worker has reported in. A missing worker produces an error, not a hang.
pub fn check_windows_workers() -> Result<usize, String> {
    use super::compiler;
    use std::sync::mpsc;
    cpu_time(unsafe { winapi::GetCurrentProcess() }).ok_or("GetProcessTimes unavailable")?;
    display::check()?;
    driver::check().map_err(|e| format!("shader helper pipe test: {e}"))?;
    compiler::full_width();
    let workers = compiler::workers();
    let (tx, rx) = mpsc::channel();
    for _ in 0..workers {
        let ready = tx.clone();
        compiler::submit(move || {
            let (hold, release) = mpsc::channel::<()>();
            if ready.send((std::thread::current().id(), hold)).is_ok() {
                let _ = release.recv_timeout(Duration::from_secs(15));
            }
        });
    }
    drop(tx);
    let mut active = std::collections::HashMap::new();
    let end = Instant::now() + Duration::from_secs(10);
    for _ in 0..workers {
        let (id, hold) = rx
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .map_err(|_| format!("only {}/{workers} shader workers started", active.len()))?;
        if active.insert(id, hold).is_some() {
            return Err("shader worker timed out before the pool was full".to_owned());
        }
    }
    drop(active);
    compiler::drain_pool();
    Ok(workers)
}

pub(in crate::d3d12x) static DRIVER: AtomicUsize = AtomicUsize::new(0);
pub(in crate::d3d12x) static BINARY: AtomicUsize = AtomicUsize::new(0);
pub(in crate::d3d12x) static TRANSLATING: AtomicUsize = AtomicUsize::new(0);
pub(in crate::d3d12x) static WAITING: AtomicUsize = AtomicUsize::new(0);

pub(in crate::d3d12x) struct Active(&'static AtomicUsize);

pub(in crate::d3d12x) fn active(count: &'static AtomicUsize) -> Option<Active> {
    super::compiler::is_full_width().then(|| {
        count.fetch_add(1, Ordering::Relaxed);
        Active(count)
    })
}

impl Drop for Active {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

pub(super) struct Meter {
    at: Instant,
    cpu: Option<Duration>,
    imported: usize,
    done: usize,
}

impl Meter {
    pub(super) fn new() -> Self {
        Self {
            at: Instant::now(),
            cpu: cpu_time(unsafe { winapi::GetCurrentProcess() }).map(|cpu| cpu + driver::cpu_time()),
            imported: driver::imported(),
            done: 0,
        }
    }

    pub(super) fn report(&mut self, phase: &str, done: usize, note: &mut impl FnMut(&str)) {
        let next = Self::new();
        let seconds = (next.at - self.at).as_secs_f64().max(0.001);
        let cpu = match next.cpu.zip(self.cpu) {
            Some((now, before)) => {
                let cores = now.saturating_sub(before).as_secs_f64() / seconds;
                format!(
                    "{:.1}%",
                    100.0 * cores / super::compiler::host_threads() as f64
                )
            }
            None => "unknown".to_owned(),
        };
        if phase == "compile" {
            driver::adjust(next.imported.saturating_sub(self.imported));
        }
        let held = super::super::objects::warm::checkpoint_plan();
        note(&format!(
            "Windows shaders: phase={phase} pid={} CPU={cpu} jobs/s={:.1} translating={} driver={} binary={} waiting_for_stage={} held={held} {}",
            std::process::id(),
            done.saturating_sub(self.done) as f64 / seconds,
            TRANSLATING.load(Ordering::Relaxed),
            DRIVER.load(Ordering::Relaxed),
            BINARY.load(Ordering::Relaxed),
            WAITING.load(Ordering::Relaxed),
            driver::stats(),
        ));
        *self = Self { done, ..next };
    }

    pub(super) fn tick(&mut self, done: usize, note: &mut impl FnMut(&str)) {
        if self.at.elapsed() >= Duration::from_secs(5) {
            self.report("compile", done, note);
        }
    }
}
