//! One persistent, on-demand Vulkan compiler per participating precompile
//! thread. Only the parent translates, assigns slots, imports and stores.
//! A failed exchange disables that lane and the caller compiles locally.
use std::cell::RefCell;
use std::io::{self, Read, Write};
use std::os::windows::io::AsRawHandle;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::d3d12x::backend::{IndexedCompiler, ShaderCode, ShaderObjectDesc, VkBackend};
use crate::d3d12x::object_store::ObjectStoreIdentity;
use crate::vk::ffi::VkShaderEXT;

pub const DRIVER_COMMAND: &str = "--windows-shader-worker";
const MAX_BYTES: usize = 64 << 20;
const HELLO: &[u8; 4] = b"PVD1";

pub(in crate::d3d12x::precompile) fn limit(workers: usize, budget: Option<u64>) -> usize {
    // Leave room for both the translated stage and the driver's optimizer.
    let n = workers.min(16).min((budget.unwrap_or(0) >> 31) as usize);
    if n >= 2 { n } else { 0 }
}

struct Process {
    child: Child,
    starting: Option<Instant>,
}

static PROCESSES: Mutex<Vec<Process>> = Mutex::new(Vec::new());
static FINISHED: Mutex<Duration> = Mutex::new(Duration::ZERO);
static IMPORTS: AtomicUsize = AtomicUsize::new(0);
static FALLBACKS: AtomicUsize = AtomicUsize::new(0);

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
    format!(
        "helpers={} imported={} fallbacks={}",
        PROCESSES.lock().unwrap_or_else(|e| e.into_inner()).len(),
        IMPORTS.load(Ordering::Relaxed),
        FALLBACKS.load(Ordering::Relaxed)
    )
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
        if !self.ready
            || self
                .tx
                .take()
                .unwrap()
                .write_all(&0u32.to_le_bytes())
                .is_err()
        {
            let _ = child.kill();
        }
        let _ = child.wait();
    }
}

enum Lane {
    Local,
    Pending,
    Connected(Pipe),
}

thread_local! {
    static LANE: RefCell<Lane> = const { RefCell::new(Lane::Local) };
}

pub(in crate::d3d12x::precompile) struct Scope;

pub(in crate::d3d12x::precompile) fn enable() -> Scope {
    LANE.set(Lane::Pending);
    Scope
}

impl Drop for Scope {
    fn drop(&mut self) {
        LANE.set(Lane::Local);
    }
}

pub(in crate::d3d12x) fn compile(
    vk: &VkBackend,
    desc: &ShaderObjectDesc,
) -> Option<(VkShaderEXT, Vec<u8>)> {
    let ShaderCode::Spirv(words) = desc.code else {
        return None;
    };
    LANE.with_borrow_mut(|lane| {
        if matches!(lane, Lane::Local) {
            return None;
        }
        let result = vk
            .compile_stage(words, || {
                if matches!(lane, Lane::Pending) {
                    let identity = vk.object_store.identity;
                    *lane = Lane::Connected(Pipe::start(identity.device.1, fingerprint(identity))?);
                }
                let Lane::Connected(pipe) = lane else {
                    unreachable!()
                };
                pipe.request(desc, words)
            })
            .and_then(|binary| {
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
                Some(made)
            }
            Err(error) => {
                FALLBACKS.fetch_add(1, Ordering::Relaxed);
                eprintln!("Windows shader helper: {error}, using local Vulkan for this worker");
                *lane = Lane::Local;
                None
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
            compiler
                .compile(&ShaderObjectDesc {
                    stage,
                    next_stage,
                    flags,
                    required_subgroup_size: (subgroup != 0).then_some(subgroup),
                    code: ShaderCode::Spirv(&words),
                })
                .map_err(io::Error::other)?
        } else {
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
    drop((a, b));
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
