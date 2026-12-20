//! The 16 CPU workers share a small number of driver processes. An
//! interrupted request must never replay in the process holding the cache.
use super::super::amd;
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
const HELLO: &[u8; 4] = b"PVD1";

// One Pass per step process. Never hold PROCESSES during compilation.
static PIPES: [Mutex<Option<Pipe>>; 2] = [const { Mutex::new(None) }; 2];
static SLOTS: LazyLock<amd::Slots> = LazyLock::new(amd::Slots::default);
static PAIRED: AtomicBool = AtomicBool::new(false);
static OVERLAPS: AtomicUsize = AtomicUsize::new(0);

fn requested() -> bool {
    std::env::var_os("PENGVIN_WIN10_PARALLEL").is_some_and(|v| v == "1")
}

pub(in crate::d3d12x::precompile) fn paired() -> bool {
    PAIRED.load(Ordering::Acquire)
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
static FAILED: OnceLock<String> = OnceLock::new();
static QUEUED: AtomicUsize = AtomicUsize::new(0);

pub(in crate::d3d12x::precompile) struct Pass {
    _watch: Option<super::display::Watch>,
}

impl Pass {
    pub(in crate::d3d12x::precompile) fn start(note: &mut impl FnMut(&str)) -> Self {
        let watch = super::display::Watch::start()
            .map_err(|e| {
                note(&format!("Windows Display 4101 watch unavailable: {e}"));
            })
            .ok();
        // Do not relax the default if display reset monitoring is unavailable.
        let parallel = requested() && watch.is_some();
        PAIRED.store(parallel, Ordering::Release);
        ACTIVE.store(true, Ordering::Release);
        note(&format!(
            "Windows AMD shader helpers: 2 shared compilers, large_mode={}, Display 4101 watch={}",
            if parallel { "paired" } else { "exclusive" },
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
        PAIRED.store(false, Ordering::Release);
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
    let mut text = format!(
        "helpers={} imported={} driver_queue={} large_overlaps={}",
        processes.len(),
        IMPORTS.load(Ordering::Relaxed),
        QUEUED.load(Ordering::Relaxed),
        OVERLAPS.load(Ordering::Relaxed)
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

    fn request(&mut self, desc: &ShaderObjectDesc, words: &[u32]) -> io::Result<Vec<u8>> {
        let len = std::mem::size_of_val(words);
        if len == 0 || len > MAX_BYTES {
            return Err(io::Error::other("SPIR-V size outside pipe limits"));
        }
        self.ready = false;
        let tx = self.tx.as_mut().unwrap();
        for value in [
            len as u32,
            desc.stage,
            desc.next_stage,
            desc.flags,
            desc.required_subgroup_size.unwrap_or(0),
        ] {
            tx.write_all(&value.to_le_bytes())?;
        }
        // SAFETY: all bytes of these initialized u32s are readable. Both
        // ends are the same Windows x64 executable (little endian).
        tx.write_all(unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), len) })?;
        let size = read_word(&mut self.rx)?;
        if size == 0 {
            let n = read_word(&mut self.rx)?;
            let why = read_block(&mut self.rx, n as usize)?;
            return Err(io::Error::other(String::from_utf8_lossy(&why).into_owned()));
        }
        let binary = read_block(&mut self.rx, size as usize)?;
        self.ready = true;
        Ok(binary)
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        let mut processes = PROCESSES.lock().unwrap_or_else(|e| e.into_inner());
        let Some(i) = processes.iter().position(|p| p.child.id() == self.pid) else {
            return;
        };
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
        if let Ok(exit) = child.wait()
            && !exit.success()
        {
            eprintln!(
                "Windows shader helper pid={} exit=0x{:08x}",
                self.pid,
                exit.code().unwrap_or(-1) as u32
            );
        }
    }
}

fn run_limited<T>(alone: bool, run: impl FnOnce(&mut Option<Pipe>) -> T) -> T {
    let waiting = super::active(&QUEUED);
    let permit = SLOTS.acquire(alone);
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
) -> io::Result<Vec<u8>> {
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
    let binary = pipe.request(desc, words);
    mark(None);
    binary
}

pub(in crate::d3d12x) fn compile(
    vk: &VkBackend,
    desc: &ShaderObjectDesc,
    key: &[u8; 32],
) -> Result<Option<(VkShaderEXT, Vec<u8>)>, String> {
    if !ACTIVE.load(Ordering::Acquire) {
        return Ok(None);
    }
    let ShaderCode::Spirv(words) = desc.code else {
        return Ok(None);
    };
    let identity = vk.object_store.identity;
    let parallel = paired();
    let available = if parallel && words.len() >= amd::LARGE {
        super::super::windows_memory().map(|(ram, commit)| ram.min(commit))
    } else {
        None
    };
    run_limited(amd::exclusive(words.len(), parallel, available), |pipe| {
        if let Some(why) = failure() {
            return Err(why.to_owned());
        }
        let result = vk
            .compile_stage(words, || {
                exchange(pipe, identity.device.1, fingerprint(identity), desc, words)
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
                Ok(Some(made))
            }
            Err(error) => {
                let why = format!(
                    "Windows shader helper pid={} stage={:#x} words={} key={} stopped: {error}",
                    pipe.as_ref().map_or(0, |p| p.pid),
                    desc.stage,
                    words.len(),
                    super::super::hex(key)
                );
                let _ = FAILED.set(why.clone());
                Err(why)
            }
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
        let data = read_block(&mut rx, len as usize)?;
        let binary = if let Some(compiler) = &compiler {
            let words: Vec<_> = data
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| u32::from_le_bytes(*b))
                .collect();
            match compiler.compile(&ShaderObjectDesc {
                stage,
                next_stage,
                flags,
                required_subgroup_size: (subgroup != 0).then_some(subgroup),
                code: ShaderCode::Spirv(&words),
            }) {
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
            if pipe.request(&desc, &words)? != words[0].to_le_bytes().repeat(n) {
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
    if a.request(&broken, &[1]).is_ok() || a.ready {
        return Err(io::Error::other("unexpected helper EOF accepted"));
    }
    drop((a, b));
    let parallel = requested();
    let alone = amd::exclusive(878_153, parallel, Some(52 << 30));
    if alone == parallel {
        return Err(io::Error::other("unexpected large stage mode"));
    }
    eprintln!(
        "Windows shader test: large_mode={}",
        if parallel { "paired" } else { "exclusive" }
    );
    run_limited(amd::exclusive(878_153, parallel, None), |_| {
        if !SLOTS.full() {
            return Err(io::Error::other("large shader was not exclusive"));
        }
        Ok(())
    })?;
    std::thread::scope(|scope| {
        let (tx, rx) = std::sync::mpsc::channel();
        for _ in 0..2 {
            let tx = tx.clone();
            scope.spawn(move || {
                run_limited(
                    amd::exclusive(if parallel { 878_153 } else { 1 }, parallel, Some(52 << 30)),
                    |_| {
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
        for _ in 0..2 {
            active.push(
                rx.recv_timeout(Duration::from_secs(5))
                    .map_err(io::Error::other)?,
            );
        }
        if PIPES.iter().any(|slot| slot.try_lock().is_ok()) || !SLOTS.full() {
            return Err(io::Error::other("shared compiler limit not enforced"));
        }
        Ok(())
    })?;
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
