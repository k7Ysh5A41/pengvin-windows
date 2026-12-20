//! The 16 CPU workers share a small number of driver processes. An
//! interrupted request must never replay in the process holding the cache.
use super::super::{amd, spirv_opt};
use std::io::{self, Read, Write};
use std::os::windows::io::AsRawHandle;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};

use crate::d3d12x::backend::{IndexedCompiler, ShaderCode, ShaderObjectDesc, VkBackend};
use crate::d3d12x::object_store::ObjectStoreIdentity;
use crate::vk::ffi::VkShaderEXT;

pub const DRIVER_COMMAND: &str = "--windows-shader-worker";
const MAX_BYTES: usize = 64 << 20;
const HELLO: &[u8; 4] = b"PVD3";
// Outside the binary length range. Only confirmed access violations
// after an isolated submission can be handled as a single failed job.
const SUBMITTING: u32 = u32::MAX;
const REJECTED: u32 = u32::MAX - 1;
const ACCESS_VIOLATION: u32 = 0xc0000005;

// Keep the shadow job exclusive even when the new translation is much
// smaller. Never pad the actual module or change the reported word count.
fn admission_words(words: usize, shadow: bool) -> usize {
    if shadow {
        words.max(amd::EXTRA_LARGE)
    } else {
        words
    }
}

fn isolated_compute(stage: u32, words: usize, shadow: bool) -> bool {
    stage == crate::vk::ffi::VK_SHADER_STAGE_COMPUTE_BIT
        && admission_words(words, shadow) >= amd::EXTRA_LARGE
}

// One Pass per step process. Never hold PROCESSES during compilation.
static PIPES: [Mutex<Option<Pipe>>; amd::MAX] = [const { Mutex::new(None) }; amd::MAX];
static SLOTS: LazyLock<amd::Slots> = LazyLock::new(amd::Slots::default);
static LARGE_LIMIT: AtomicUsize = AtomicUsize::new(1);
static OVERLAPS: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Exclusive,
    Paired,
    Auto,
}

impl Mode {
    fn requested() -> Self {
        match std::env::var("PENGVIN_WIN10_PARALLEL").as_deref() {
            Ok("auto") => Self::Auto,
            Ok("1" | "2") => Self::Paired,
            _ => Self::Exclusive,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Exclusive => "exclusive",
            Self::Paired => "paired",
            Self::Auto => "auto",
        }
    }

    fn widths(self, workers: usize, available: Option<u64>) -> (usize, usize) {
        match self {
            Self::Exclusive => (1, 2),
            Self::Paired => (2, 2),
            Self::Auto => (
                workers.clamp(1, amd::MAX),
                amd::ceiling(workers, available).min(4),
            ),
        }
    }
}

fn headroom() -> Option<u64> {
    super::super::windows_memory().map(|(ram, commit)| ram.min(commit))
}

// The scheduler can prepare up to the ceiling. The slot pool separately
// bounds actual driver calls, including calls after a memory cutback.
pub(in crate::d3d12x::precompile) fn large_limit() -> usize {
    LARGE_LIMIT.load(Ordering::Acquire)
}

pub(super) fn imported() -> usize {
    IMPORTS.load(Ordering::Relaxed)
}

pub(super) fn adjust(imports: usize) {
    let limit = large_limit();
    if limit <= 2 || failure().is_some() {
        return;
    }
    SLOTS.update_limit(|current| {
        let cap = amd::ceiling(limit, headroom());
        amd::next_limit(current, cap, imports, QUEUED.load(Ordering::Relaxed))
    });
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
static FAILED: OnceLock<String> = OnceLock::new();
// One precompile pass per process. Let unrelated jobs finish after one
// isolated failure, but never replay its SPIR-V or bless a partial plan.
static DEFERRED: OnceLock<([u8; 32], String)> = OnceLock::new();

pub(in crate::d3d12x::precompile) fn deferred() -> Option<&'static str> {
    DEFERRED.get().map(|(_, why)| why.as_str())
}

fn blocked(key: &[u8; 32]) -> Option<&'static str> {
    DEFERRED
        .get()
        .filter(|(failed, _)| failed == key)
        .map(|(_, why)| why.as_str())
}
static QUEUED: AtomicUsize = AtomicUsize::new(0);

pub(in crate::d3d12x::precompile) struct Pass {
    _watch: Option<super::display::Watch>,
}

impl Pass {
    pub(in crate::d3d12x::precompile) fn start(
        workers: usize,
        note: &mut impl FnMut(&str),
    ) -> Self {
        let watch = super::display::Watch::start()
            .map_err(|e| {
                note(&format!("Windows Display 4101 watch unavailable: {e}"));
            })
            .ok();
        // Do not relax the default if display reset monitoring is unavailable.
        let mode = if watch.is_some() {
            Mode::requested()
        } else {
            Mode::Exclusive
        };
        let (max_large, initial) = mode.widths(workers, headroom());
        LARGE_LIMIT.store(max_large, Ordering::Release);
        SLOTS.set_limit(initial);
        ACTIVE.store(true, Ordering::Release);
        note(&format!(
            "Windows AMD shader helpers: large_mode={} limit={initial} max_large={max_large} Display 4101 watch={}",
            mode.name(),
            watch.is_some()
        ));
        Self { _watch: watch }
    }
}

impl Drop for Pass {
    fn drop(&mut self) {
        for slot in &PIPES {
            drop(slot.lock().unwrap_or_else(|e| e.into_inner()).take());
        }
        ACTIVE.store(false, Ordering::Release);
        LARGE_LIMIT.store(1, Ordering::Release);
        SLOTS.set_limit(2);
    }
}

pub(in crate::d3d12x) fn failure() -> Option<&'static str> {
    if !ACTIVE.load(Ordering::Acquire) {
        return None;
    }
    if super::display::reset() {
        return Some("Windows reported display driver recovery (Event 4101)");
    }
    FAILED.get().map(String::as_str)
}

pub(in crate::d3d12x) fn lost_device() {
    if ACTIVE.load(Ordering::Acquire) {
        let _ = FAILED.set("VK_ERROR_DEVICE_LOST while creating a shader".into());
    }
}

// Called by the controller, never the event callback. Closing the driver
// processes also wakes blocked reads before the controller drains the pool.
pub(in crate::d3d12x::precompile) fn cancel() {
    for p in PROCESSES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter_mut()
    {
        if matches!(p.child.try_wait(), Ok(None)) {
            let _ = p.child.kill();
        }
    }
}

struct Process {
    child: Child,
    starting: Option<Instant>,
    stage: Option<(Instant, u32, usize)>,
}

static PROCESSES: Mutex<Vec<Process>> = Mutex::new(Vec::new());
static FINISHED: Mutex<Duration> = Mutex::new(Duration::ZERO);
static IMPORTS: AtomicUsize = AtomicUsize::new(0);

pub(super) fn cpu_time() -> Duration {
    let mut processes = PROCESSES.lock().unwrap_or_else(|e| e.into_inner());
    let mut total = *FINISHED.lock().unwrap_or_else(|e| e.into_inner());
    for p in processes.iter_mut() {
        total += super::cpu_time(p.child.as_raw_handle()).unwrap_or_default();
        // An unresponsive driver during device creation must not block the
        // pass. A shader already compiling has no such startup deadline.
        if p.starting
            .is_some_and(|t| t.elapsed() > Duration::from_secs(60))
        {
            let _ = p.child.kill();
        }
    }
    total
}

pub(super) fn stats() -> String {
    let processes = PROCESSES.lock().unwrap_or_else(|e| e.into_inner());
    let memory = super::super::windows_memory();
    let mib = |n: Option<u64>| n.map_or_else(|| "unknown".into(), |n| (n >> 20).to_string());
    let mut text = format!(
        "helpers={} limit={} units={}/{} headroom_mib={} ram_mib={} commit_mib={} imported={} driver_queue={} large_overlaps={} deferred={}",
        processes.len(),
        SLOTS.limit(),
        SLOTS.load(),
        amd::MAX,
        mib(memory.map(|(ram, commit)| ram.min(commit))),
        mib(memory.map(|(ram, _)| ram)),
        mib(memory.map(|(_, commit)| commit)),
        imported(),
        QUEUED.load(Ordering::Relaxed),
        OVERLAPS.load(Ordering::Relaxed),
        usize::from(deferred().is_some())
    );
    for process in processes.iter() {
        if let Some((start, stage, words)) = process.stage {
            text.push_str(&format!(
                " [pid={} stage={stage:#x} words={words} seconds={}]",
                process.child.id(),
                start.elapsed().as_secs()
            ));
        }
    }
    text
}

fn read_word(r: &mut impl Read) -> io::Result<u32> {
    let mut bytes = [0; 4];
    r.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

fn read_block(r: &mut impl Read, size: usize) -> io::Result<Vec<u8>> {
    if size == 0 || size > MAX_BYTES {
        return Err(io::Error::other(format!(
            "invalid shader block size {size}"
        )));
    }
    let mut data = vec![0; size];
    r.read_exact(&mut data)?;
    Ok(data)
}

// The sampler generation only affects translation, already done in the
// parent. Match the GPU, binary UUID, version, and entire descriptor ABI.
fn fingerprint(identity: ObjectStoreIdentity) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    identity.hash_device(&mut hash);
    hash.update(&identity.layout);
    *hash.finalize().as_bytes()
}

struct Pipe {
    pid: u32,
    tx: Option<ChildStdin>,
    rx: ChildStdout,
    ready: bool,
    submitting: bool,
    rejected: bool,
}

impl Pipe {
    fn start(device: u32, expected: [u8; 32]) -> io::Result<Self> {
        let mut child = Command::new(std::env::current_exe()?)
            .arg(DRIVER_COMMAND)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut pipe = Self {
            pid: child.id(),
            tx: child.stdin.take(),
            rx: child.stdout.take().unwrap(),
            ready: false,
            submitting: false,
            rejected: false,
        };
        PROCESSES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Process {
                child,
                starting: Some(Instant::now()),
                stage: None,
            });
        let tx = pipe.tx.as_mut().unwrap();
        tx.write_all(HELLO)?;
        tx.write_all(&device.to_le_bytes())?;
        let mut reply = [0; 32];
        pipe.rx.read_exact(&mut reply)?;
        if reply != expected {
            return Err(io::Error::other(
                "Vulkan shader binary or layout identity mismatch",
            ));
        }
        let mut processes = PROCESSES.lock().unwrap_or_else(|e| e.into_inner());
        processes
            .iter_mut()
            .find(|p| p.child.id() == pipe.pid)
            .unwrap()
            .starting = None;
        pipe.ready = true;
        Ok(pipe)
    }

    fn request(
        &mut self,
        desc: &ShaderObjectDesc,
        words: &[u32],
        shadow: bool,
    ) -> io::Result<Vec<u8>> {
        let len = std::mem::size_of_val(words);
        if len == 0 || len > MAX_BYTES {
            return Err(io::Error::other("SPIR-V size outside pipe limits"));
        }
        self.ready = false;
        self.submitting = false;
        self.rejected = false;
        let tx = self.tx.as_mut().unwrap();
        for value in [
            len as u32,
            desc.stage,
            desc.next_stage,
            desc.flags,
            desc.required_subgroup_size.unwrap_or(0),
            u32::from(shadow),
        ] {
            tx.write_all(&value.to_le_bytes())?;
        }
        // SAFETY: all bytes of these initialized u32s are readable. Both
        // ends are the same Windows x64 executable (little endian).
        tx.write_all(unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), len) })?;
        let mut size = read_word(&mut self.rx)?;
        if size == SUBMITTING {
            self.submitting = true;
            size = read_word(&mut self.rx)?;
        }
        if size == 0 || size == REJECTED {
            let n = read_word(&mut self.rx)?;
            let why = read_block(&mut self.rx, n as usize)?;
            self.rejected = size == REJECTED && !self.submitting;
            return Err(io::Error::other(String::from_utf8_lossy(&why).into_owned()));
        }
        let binary = read_block(&mut self.rx, size as usize)?;
        self.ready = true;
        self.submitting = false;
        Ok(binary)
    }
}

impl Pipe {
    fn finish(&mut self) -> Option<u32> {
        let mut processes = PROCESSES.lock().unwrap_or_else(|e| e.into_inner());
        let i = processes.iter().position(|p| p.child.id() == self.pid)?;
        let mut child = processes.swap_remove(i).child;
        *FINISHED.lock().unwrap_or_else(|e| e.into_inner()) +=
            super::cpu_time(child.as_raw_handle()).unwrap_or_default();
        drop(processes);
        if self.ready {
            let _ = self.tx.as_mut().unwrap().write_all(&0u32.to_le_bytes());
        }
        drop(self.tx.take());
        // SAFETY: child owns the live process handle throughout the wait.
        // Give a worker time to close normally, even after a driver error.
        let status =
            unsafe { pengvin_linux::winapi::WaitForSingleObject(child.as_raw_handle(), 3000) };
        if status != pengvin_linux::winapi::WAIT_OBJECT_0 {
            let _ = child.kill();
        }
        let code = child.wait().ok()?.code()? as u32;
        if code != 0 {
            eprintln!("Windows shader helper pid={} exit=0x{code:08x}", self.pid);
        }
        Some(code)
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        if self.tx.is_some() {
            self.finish();
        }
    }
}

fn isolate_error(
    pipe: &mut Option<Pipe>,
    key: &[u8; 32],
    stage: u32,
    words: usize,
    shadow: bool,
    error: &io::Error,
) -> String {
    let pid = pipe.as_ref().map_or(0, |p| p.pid);
    let mut why = format!(
        "Windows shader helper pid={pid} stage={stage:#x} words={words} key={} stopped: {error}",
        super::super::hex(key)
    );
    if isolated_compute(stage, words, shadow)
        && let Some(mut worker) = pipe.take()
    {
        let code = worker.finish();
        let violation = worker.submitting && code == Some(ACCESS_VIOLATION);
        let rejected = worker.rejected && code == Some(0);
        if violation {
            why.push_str(" (0xc0000005 during driver submission)");
        }
        if (violation || rejected)
            && failure().is_none()
            && !super::display::reset()
            && DEFERRED.set((*key, why.clone())).is_ok()
        {
            eprintln!("Windows isolated shader deferred; continuing other jobs: {why}");
            return why;
        }
    }
    // Includes errors before the driver call, unconfirmed EOF, failed
    // imports, device loss, and a second distinct isolated failure.
    let _ = FAILED.set(why.clone());
    why
}

fn run_limited<T>(
    words: usize,
    available: impl Fn() -> Option<u64>,
    run: impl FnOnce(&mut Option<Pipe>) -> T,
) -> T {
    let waiting = super::active(&QUEUED);
    let permit = SLOTS.acquire(words, large_limit(), available);
    let mut pipe = PIPES[permit.slot].lock().unwrap_or_else(|e| e.into_inner());
    drop(waiting);
    run(&mut pipe)
}

fn exchange(
    pipe: &mut Option<Pipe>,
    device: u32,
    expected: [u8; 32],
    desc: &ShaderObjectDesc,
    words: &[u32],
    shadow: bool,
) -> io::Result<Vec<u8>> {
    // Very large stages get a clean driver instance and the entire pool.
    // Do not retry a failed driver call, even when it ran in isolation.
    if admission_words(words.len(), shadow) >= amd::EXTRA_LARGE {
        drop(pipe.take());
    }
    if pipe.is_none() {
        *pipe = Some(Pipe::start(device, expected)?);
    }
    let pipe = pipe.as_mut().unwrap();
    let pid = pipe.pid;
    let mark = |stage: Option<(Instant, u32, usize)>| {
        let mut processes = PROCESSES.lock().unwrap_or_else(|e| e.into_inner());
        if stage.is_some()
            && words.len() >= amd::LARGE
            && processes
                .iter()
                .any(|p| p.stage.is_some_and(|(_, _, n)| n >= amd::LARGE))
        {
            OVERLAPS.fetch_add(1, Ordering::Relaxed);
        }
        if let Some(p) = processes.iter_mut().find(|p| p.child.id() == pid) {
            p.stage = stage;
        }
    };
    if let Some(why) = failure() {
        return Err(io::Error::other(why));
    }
    mark(Some((Instant::now(), desc.stage, words.len())));
    let binary = pipe.request(desc, words, shadow);
    mark(None);
    binary
}

pub(in crate::d3d12x) fn compile(
    vk: &VkBackend,
    desc: &ShaderObjectDesc,
    key: &[u8; 32],
    shadow: bool,
) -> Result<Option<(VkShaderEXT, Vec<u8>)>, String> {
    if !ACTIVE.load(Ordering::Acquire) {
        return Ok(None);
    }
    let ShaderCode::Spirv(words) = desc.code else {
        return Ok(None);
    };
    let identity = vk.object_store.identity;
    run_limited(admission_words(words.len(), shadow), headroom, |pipe| {
        if let Some(why) = failure().or_else(|| blocked(key)) {
            return Err(why.to_owned());
        }
        let result = vk
            .compile_stage(words, || {
                exchange(
                    pipe,
                    identity.device.1,
                    fingerprint(identity),
                    desc,
                    words,
                    shadow,
                )
            })
            .and_then(|binary| {
                if let Some(why) = failure() {
                    return Err(io::Error::other(why));
                }
                let imported = ShaderObjectDesc {
                    code: ShaderCode::Binary(&binary),
                    ..*desc
                };
                let shader = vk
                    .create_shader_object(&imported)
                    .map_err(|e| io::Error::other(String::from(e)))?;
                Ok((shader, binary))
            });
        match result {
            Ok(made) => {
                IMPORTS.fetch_add(1, Ordering::Relaxed);
                if shadow {
                    eprintln!(
                        "Windows AMD shadow Cs-c62f8300 imported words={}",
                        words.len()
                    );
                }
                if admission_words(words.len(), shadow) >= amd::EXTRA_LARGE {
                    eprintln!(
                        "Windows AMD isolated import OK words={} key={}",
                        words.len(),
                        super::super::hex(key)
                    );
                }
                Ok(Some(made))
            }
            Err(error) => Err(isolate_error(
                pipe,
                key,
                desc.stage,
                words.len(),
                shadow,
                &error,
            )),
        }
    })
}

// Called before the logging and launcher code. stdout is a binary pipe.
pub fn serve() -> io::Result<()> {
    let mut rx = io::stdin().lock();
    let mut tx = io::stdout().lock();
    let mut hello = [0; 4];
    rx.read_exact(&mut hello)?;
    if &hello != HELLO {
        return Err(io::Error::other("unexpected shader protocol"));
    }
    let device = read_word(&mut rx)?;
    let compiler = if device == 0 {
        // CPU-only smoke test. No Vulkan loader or graphics card required.
        tx.write_all(&[0; 32])?;
        None
    } else {
        let mut settings = crate::settings::Settings::for_tools();
        settings.card = Some(crate::settings::Card {
            vendor: 0x1002,
            device,
        });
        crate::settings::install(settings);
        let compiler = IndexedCompiler::new().map_err(io::Error::other)?;
        tx.write_all(&fingerprint(compiler.identity))?;
        Some(compiler)
    };
    tx.flush()?;
    loop {
        let len = match read_word(&mut rx) {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            other => other?,
        };
        if len == 0 {
            return Ok(());
        }
        if !len.is_multiple_of(4) {
            return Err(io::Error::other("unaligned shader block"));
        }
        let stage = read_word(&mut rx)?;
        let next_stage = read_word(&mut rx)?;
        let flags = read_word(&mut rx)?;
        let subgroup = read_word(&mut rx)?;
        let shadow = match read_word(&mut rx)? {
            0 => false,
            1 if stage == crate::vk::ffi::VK_SHADER_STAGE_COMPUTE_BIT => true,
            _ => return Err(io::Error::other("invalid shader preparation mode")),
        };
        let data = read_block(&mut rx, len as usize)?;
        let binary = if let Some(compiler) = &compiler {
            let original = data.len() / 4;
            let start = Instant::now();
            let words = if isolated_compute(stage, original, shadow) {
                if shadow {
                    eprintln!(
                        "Windows AMD shadow Cs-c62f8300 compact translation words={original} previous=1285061"
                    );
                }
                let result = spirv_opt::optimize(&spirv_opt::path(), &data, shadow);
                let words = match result {
                    Ok(words) => words,
                    Err(error) => {
                        let tag = if error.kind() == io::ErrorKind::InvalidData {
                            REJECTED
                        } else {
                            0
                        };
                        let why = format!("SPIRV-Tools: {error} (check deps/spirv-tools)");
                        tx.write_all(&tag.to_le_bytes())?;
                        tx.write_all(&(why.len() as u32).to_le_bytes())?;
                        tx.write_all(why.as_bytes())?;
                        tx.flush()?;
                        return Ok(());
                    }
                };
                eprintln!(
                    "Windows AMD SPIRV-Tools validated pid={} words={original} submitted={} prepare_ms={}",
                    std::process::id(),
                    words.len(),
                    start.elapsed().as_millis()
                );
                tx.write_all(&SUBMITTING.to_le_bytes())?;
                tx.flush()?;
                words
            } else {
                let mut words: Vec<_> = data
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| u32::from_le_bytes(*b))
                    .collect();
                if stage == crate::vk::ffi::VK_SHADER_STAGE_COMPUTE_BIT && original >= 768 * 1024 {
                    let loops = pengvin_shader::spirv::compact_compute(&mut words);
                    eprintln!(
                        "Windows AMD compute pid={} words={original} submitted={} dont_unroll={loops} isolated=false prepare_ms={}",
                        std::process::id(),
                        words.len(),
                        start.elapsed().as_millis()
                    );
                }
                words
            };
            drop(data);
            let desc = ShaderObjectDesc {
                stage,
                next_stage,
                flags,
                required_subgroup_size: (subgroup != 0).then_some(subgroup),
                code: ShaderCode::Spirv(&words),
            };
            match compiler.compile(&desc, isolated_compute(stage, original, shadow)) {
                Ok(binary) => binary,
                Err(why) => {
                    tx.write_all(&0u32.to_le_bytes())?;
                    tx.write_all(&(why.len() as u32).to_le_bytes())?;
                    tx.write_all(why.as_bytes())?;
                    tx.flush()?;
                    return Ok(());
                }
            }
        } else {
            if stage == 0 {
                // CPU smoke test: simulate a helper exiting mid-request.
                return Ok(());
            }
            if isolated_compute(stage, data.len() / 4, shadow) {
                // CPU test only. Return a simulated status, never cause a fault.
                tx.write_all(&SUBMITTING.to_le_bytes())?;
                tx.flush()?;
                std::process::exit(ACCESS_VIOLATION as i32);
            }
            if (stage, next_stage, flags, subgroup) != (1, 16, 0, 32) {
                return Err(io::Error::other("stage metadata changed"));
            }
            data
        };
        if binary.is_empty() || binary.len() > MAX_BYTES {
            return Err(io::Error::other("invalid shader binary size"));
        }
        tx.write_all(&(binary.len() as u32).to_le_bytes())?;
        tx.write_all(&binary)?;
        tx.flush()?;
    }
}

pub(super) fn check() -> io::Result<()> {
    let mut a = Pipe::start(0, [0; 32])?;
    let mut b = Pipe::start(0, [0; 32])?;
    let _ = cpu_time();
    for (i, pipe) in [&mut a, &mut b].into_iter().enumerate() {
        for n in [1, 65537] {
            let words = vec![0x0a00ff80 + i as u32; n];
            let desc = ShaderObjectDesc {
                stage: 1,
                next_stage: 16,
                flags: 0,
                required_subgroup_size: Some(32),
                code: ShaderCode::Spirv(&words),
            };
            if pipe.request(&desc, &words, false)? != words[0].to_le_bytes().repeat(n) {
                return Err(io::Error::other("shader pipe payload changed"));
            }
        }
    }
    let broken = ShaderObjectDesc {
        stage: 0,
        next_stage: 0,
        flags: 0,
        required_subgroup_size: None,
        code: ShaderCode::Spirv(&[1]),
    };
    if a.request(&broken, &[1], false).is_ok() || a.ready {
        return Err(io::Error::other("unexpected helper EOF accepted"));
    }
    drop((a, b));
    let mode = Mode::requested();
    let free = Some(52 << 30);
    let (max_large, initial) = mode.widths(16, free);
    let parallel = max_large > 1;
    LARGE_LIMIT.store(max_large, Ordering::Release);
    SLOTS.set_limit(initial);
    run_limited(
        878_153,
        || free,
        |_| {
            if SLOTS.full() == parallel {
                return Err(io::Error::other("unexpected large stage mode"));
            }
            Ok(())
        },
    )?;
    run_limited(
        878_153,
        || None,
        |_| {
            if !SLOTS.full() {
                return Err(io::Error::other("large shader was not exclusive"));
            }
            if mode == Mode::Auto {
                if SLOTS.limit() != 1 {
                    return Err(io::Error::other("missing memory cutback"));
                }
                SLOTS.update_limit(|n| amd::next_limit(n, amd::ceiling(max_large, free), 1, 15));
                if SLOTS.full() {
                    return Err(io::Error::other("shader stayed exclusive after recovery"));
                }
            }
            Ok(())
        },
    )?;
    SLOTS.set_limit(initial);
    if mode == Mode::Auto {
        for wanted in [6, 8] {
            SLOTS.set_limit(amd::next_limit(
                SLOTS.limit(),
                amd::ceiling(max_large, free),
                12,
                10,
            ));
            if SLOTS.limit() != wanted {
                return Err(io::Error::other("unexpected shader concurrency ramp"));
            }
        }
    }
    let width = SLOTS.limit();
    if mode == Mode::Auto {
        let tool = spirv_opt::path();
        spirv_opt::check(&tool)?;
        eprintln!("Windows SPIRV-Tools validation / binary pipes OK");

        // Verify that one isolated exit closes its pipe and only blocks
        // that stage. The next eight echo jobs must all be able to run.
        // The fault must be isolated even below the size threshold.
        let words = [0u32; 32];
        let desc = ShaderObjectDesc {
            stage: crate::vk::ffi::VK_SHADER_STAGE_COMPUTE_BIT,
            next_stage: 0,
            flags: 0,
            required_subgroup_size: None,
            code: ShaderCode::Spirv(&words),
        };
        let mut pipe = None;
        let error = exchange(&mut pipe, 0, [0; 32], &desc, &words, true)
            .expect_err("expected simulated helper exit");
        let why = isolate_error(&mut pipe, &[1; 32], desc.stage, words.len(), true, &error);
        if pipe.is_some()
            || blocked(&[1; 32]) != Some(why.as_str())
            || blocked(&[2; 32]).is_some()
            || FAILED.get().is_some()
        {
            return Err(io::Error::other("failed to isolate the simulated exit"));
        }
        eprintln!("Windows isolated shader exit / no replay OK");
        let first = SLOTS.acquire(1_193_304, max_large, || free);
        let second = SLOTS.acquire(1_207_266, max_large, || free);
        if !SLOTS.full() || SLOTS.load() != amd::MAX {
            return Err(io::Error::other("large stage admission exceeded budget"));
        }
        drop((first, second));
        for size in [
            admission_words(1_285_061, false),
            admission_words(words.len(), true),
        ] {
            let _isolated = SLOTS.acquire(size, max_large, || free);
            if !SLOTS.full() || SLOTS.load() != amd::MAX {
                return Err(io::Error::other("isolated stage did not own the pool"));
            }
        }
        eprintln!("Windows compact shadow isolation OK");
    }
    eprintln!(
        "Windows shader test: large_mode={} initial={initial} tested={width}",
        mode.name()
    );
    std::thread::scope(|scope| {
        let (tx, rx) = std::sync::mpsc::channel();
        for _ in 0..width {
            let tx = tx.clone();
            scope.spawn(move || {
                run_limited(
                    if parallel { 878_153 } else { 1 },
                    || free,
                    |pipe| {
                        let words = [0x07230203, 0xff0a];
                        let desc = ShaderObjectDesc {
                            stage: 1,
                            next_stage: 16,
                            flags: 0,
                            required_subgroup_size: Some(32),
                            code: ShaderCode::Spirv(&words),
                        };
                        if exchange(pipe, 0, [0; 32], &desc, &words, false)
                            .ok()
                            .as_deref()
                            != Some([3, 2, 35, 7, 10, 255, 0, 0].as_slice())
                        {
                            return;
                        }
                        let (release, hold) = std::sync::mpsc::channel::<()>();
                        if tx.send(release).is_ok() {
                            let _ = hold.recv_timeout(Duration::from_secs(10));
                        }
                    },
                )
            });
        }
        drop(tx);
        let mut active = Vec::new();
        for _ in 0..width {
            active.push(
                rx.recv_timeout(Duration::from_secs(5))
                    .map_err(io::Error::other)?,
            );
        }
        if PIPES[..width].iter().any(|slot| slot.try_lock().is_ok())
            || !SLOTS.full()
            || PROCESSES.lock().unwrap_or_else(|e| e.into_inner()).len() != width
        {
            return Err(io::Error::other("shared compiler limit not enforced"));
        }
        Ok(())
    })?;
    drop(Pass { _watch: None });
    ACTIVE.store(true, Ordering::Release);
    lost_device();
    let stopped = failure().is_some_and(|why| why.contains("VK_ERROR_DEVICE_LOST"));
    ACTIVE.store(false, Ordering::Release);
    if !stopped {
        return Err(io::Error::other("device loss did not stop the pass"));
    }
    if Pipe::start(0, [1; 32]).is_ok()
        || !PROCESSES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    {
        return Err(io::Error::other(
            "shader identity mismatch or cleanup test failed",
        ));
    }
    Ok(())
}
