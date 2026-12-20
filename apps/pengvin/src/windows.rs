//! Explorer entry point and a smoke test for the Windows host.
use std::fs::File;
use std::io::{self, BufRead, Read, Write};
use std::os::windows::io::FromRawHandle;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus, Stdio};

use anyhow::{Context, Result, anyhow, ensure};

use crate::run::{channel, plan::GAME_EXE, spec::Spec};

const MESSAGE: &str = "PengVIn Windows / 进程通信";
const ACK: &[u8] = b"PV-OK";

pub fn child(handoff_fd: u64, channel_fd: u64) -> Result<()> {
    ensure!(handoff_fd != channel_fd && handoff_fd != 0 && channel_fd != 0, "invalid handoff");
    let message = channel::handoff::<String>(handoff_fd).map_err(anyhow::Error::msg)?;
    ensure!(message == MESSAGE, "handoff contents did not match");
    // Use the disposable child: its synthetic title must not affect the Vulkan checks.
    // Keep the check bounded even if a regression locks the wait queue.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || { let _ = tx.send(check_startup_waits()); });
    rx.recv_timeout(std::time::Duration::from_secs(10)).context("Windows thread startup timeout")??;
    pengvin_loader::check_windows_seh().context("Windows title exception dispatch")?;
    pengvin_loader::check_windows_tls().context("Windows title TLS")?;
    // SAFETY: Spec transfers ownership of the child's inherited pipe handle.
    let mut writer = unsafe { File::from_raw_handle(channel_fd as usize as *mut _) };
    writer.write_all(ACK)?;
    Ok(())
}

fn check_startup_waits() -> Result<()> {
    use pengvin_linux::wait::{self, Ended, Event, Semaphore};
    use pengvin_win32::{sync, thread};
    use std::ptr;
    use std::time::Duration;

    static RELEASE: Event = Event::new(false, false);
    unsafe extern "win64" fn worker(_: *mut std::ffi::c_void) -> u32 {
        if RELEASE.wait(Some(Duration::from_secs(5))) { 42 } else { 1 }
    }
    let mut tid = 0;
    // SAFETY: no pointers to caller data escape, and the worker ignores its argument.
    let handle = unsafe {
        thread::CreateThread(ptr::null(), 0, Some(worker), ptr::null_mut(),
            thread::CREATE_SUSPENDED, &mut tid)
    };
    ensure!(!handle.is_null(), "CREATE_SUSPENDED failed");
    ensure!(thread::SuspendThread(handle) == 1, "nested suspend lost the initial count");
    ensure!(thread::ResumeThread(handle) == 2, "first resume returned the wrong count");
    ensure!(thread::startup_counts() == (0, 1) && sync::WaitForSingleObject(handle, 20) == sync::WAIT_TIMEOUT,
        "worker did not stay suspended");
    ensure!(thread::ResumeThread(handle) == 1, "final resume did not open the startup gate");
    let prefix = format!("tid {tid} ");
    let start = std::time::Instant::now();
    while !wait::standing(Duration::ZERO).iter().any(|w| w.starts_with(&prefix) && w.contains("auto-reset event")) {
        ensure!(start.elapsed() < Duration::from_secs(3), "worker did not reach its event");
        std::thread::sleep(Duration::from_millis(2));
    }
    ensure!(main_cpu_ms(tid).is_some(), "cannot sample a waiting title thread");
    RELEASE.set();
    ensure!(sync::WaitForSingleObject(handle, 3000) == sync::WAIT_OBJECT_0, "worker never finished");
    ensure!(!wait::standing(Duration::ZERO).iter().any(|w| w.starts_with(&prefix)), "stale wait");
    let mut code = 0;
    // SAFETY: writable local and a live handle to the completed thread.
    let ok = unsafe { thread::GetExitCodeThread(handle, &mut code) };
    sync::CloseHandle(handle);
    ensure!(ok != 0 && code == 42 && thread::startup_counts() == (1, 0), "worker exit status");

    // An address wait is invisible to the event/semaphore wait table.
    use std::sync::atomic::{AtomicU32, Ordering};
    static WORD: AtomicU32 = AtomicU32::new(0);
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let expected = 0u32;
        tx.send(thread::GetCurrentThreadId()).unwrap();
        // SAFETY: the word and its expected value are live through the wait.
        unsafe { sync::WaitOnAddress(WORD.as_ptr().cast(), (&raw const expected).cast(), 4, 3000) }
    });
    let parked = rx.recv_timeout(Duration::from_secs(2))?;
    let start = std::time::Instant::now();
    while sync::waiting_address(parked) != Some(WORD.as_ptr() as usize) {
        ensure!(start.elapsed() < Duration::from_secs(2), "address wait not visible");
        std::thread::sleep(Duration::from_millis(1));
    }
    WORD.store(1, Ordering::Release);
    sync::WakeByAddressSingle(WORD.as_ptr().cast());
    ensure!(worker.join().ok() == Some(sync::TRUE) && sync::waiting_address(parked).is_none(),
        "address signal or waiter cleanup failed");

    // The first objects are consumable. When the last one isn't ready,
    // returning the earlier signals must not deadlock or lose either.
    let event = Event::new(false, true);
    let units = Semaphore::new(1, 1);
    let last = Event::new(true, false);
    let all = || wait::wait(&[&event, &units, &last], true, None, Some(Duration::from_millis(20)));
    ensure!(all() == Ended::TimedOut && event.is_set() && units.count() == 1, "partial wait-all");
    last.set();
    ensure!(all() == Ended::All { abandoned: false } && !event.is_set() && units.count() == 0,
        "wait-all did not take both signals");
    Ok(())
}

fn round_trip() -> Result<()> {
    let mut prepared = Spec {
        unit: None,
        exe: std::env::current_exe()?,
        command: "win-check-child",
        env: Default::default(),
        handoff: MESSAGE,
        channel: true,
        inherit: vec![],
        tail: vec![],
    }.prepare().map_err(|error| anyhow!("{error}"))?;
    let mut child = prepared.command.spawn()?;
    let (mut reader, writer) = prepared.channel.take().context("missing return pipe")?;
    drop(writer);
    drop(prepared);
    // The reply is five bytes, so waiting before reading cannot fill the pipe.
    let status = child.wait()?;
    ensure!(status.success(), "handoff child exited with {status}");
    let mut received = [0; ACK.len()];
    reader.read_exact(&mut received)?;
    ensure!(received == ACK, "return pipe contents did not match");
    eprintln!("Windows CREATE_SUSPENDED / nested resume / wait-all OK");
    eprintln!("Windows startup / thread CPU time / address wait OK");
    eprintln!("Windows SEH / thread name / vectored handler / resume / backtrace OK");
    eprintln!("Windows title callers / native stack walk OK");
    eprintln!("Windows host / title TLS slot zero / two threads OK");
    Ok(())
}

fn memory() -> Result<()> {
    use pengvin_linux::mem::{self, Access, Owner, Place};
    const SIZE: usize = 64 << 10;
    let base = mem::reserve(Place::Anywhere, SIZE, SIZE, Owner::Ours)
        .map_err(|e| anyhow!("reserve: {e}"))?;
    let test = (|| -> Result<()> {
        ensure!(mem::SPACE.contains(&base) && base % SIZE == 0, "invalid reservation {base:#x}");
        mem::commit(base, SIZE, Access::ReadWrite).map_err(|e| anyhow!("commit: {e}"))?;
        // SAFETY: the check process owns this private, committed, writable reservation.
        unsafe {
            let p = base as *mut u8;
            p.write_volatile(0x51);
            p.add(SIZE - 1).write_volatile(0xa3);
            ensure!(p.read_volatile() == 0x51 && p.add(SIZE - 1).read_volatile() == 0xa3,
                    "readback failed");
        }
        mem::decommit(base, SIZE).map_err(|e| anyhow!("decommit: {e}"))?;
        Ok(())
    })();
    let released = mem::release(base);
    test?;
    released.map_err(|e| anyhow!("release: {e}"))?;

    let stub = mem::near(0x140000000..0x140000040, 31).context("near image allocation")?;
    let sealed = mem::seal(stub, 31);
    let access = mem::query(stub.as_ptr() as usize).map(|row| row.access);
    mem::unmap_near(stub);
    sealed.context("near image page protection")?;
    ensure!(access == Some(Access::ReadExecute), "unexpected near image protection");
    Ok(())
}

// Reproduce the first image allocation's pool and 64 KiB alias with no
// Vulkan dependency. Also check the second view and the failure path.
fn section_views() -> Result<()> {
    use pengvin_linux::{mem::{self, Access, Owner, Place}, winapi};
    use std::os::windows::io::OwnedHandle;
    const K64: usize = 64 << 10;
    const GRAIN: usize = 2 << 20;
    const BYTES: usize = 2 * GRAIN;
    const MARK: u64 = 0x1234_5678_abcd_9876;
    // SAFETY: private, unnamed pagefile-backed section, no shared user data.
    let section = unsafe {
        winapi::CreateFileMappingW(winapi::INVALID_HANDLE_VALUE, std::ptr::null_mut(),
            winapi::PAGE_READWRITE, 0, BYTES as u32, std::ptr::null())
    };
    if section.is_null() {
        return Err(io::Error::last_os_error()).context("CreateFileMappingW");
    }
    // SAFETY: this check owns the section until all its views are closed.
    let _section = unsafe { OwnedHandle::from_raw_handle(section) };
    let pages = |second| mem::Pages {
        kind: mem::Kind::Ram, fd: section as isize, ours: false, bytes: BYTES,
        grain: GRAIN, offsets: vec![Some(0), Some(second)], whole: false, window: true,
    };
    ensure!(mem::store(pages(BYTES as u64)).is_err(), "published a failed second section view");
    let store = mem::store(pages(GRAIN as u64)).map_err(|e| anyhow!("two-view store: {e}"))?;
    let window = mem::window(store).context("missing pool window")?;
    let alias = mem::reserve(Place::Anywhere, K64, K64, Owner::Ours)
        .map_err(|e| anyhow!("alias reservation: {e}"))?;
    let check = (|| -> Result<()> {
        mem::commit(alias, K64, Access::ReadWrite).map_err(|e| anyhow!("private commit: {e}"))?;
        for offset in [GRAIN - K64, GRAIN] {
            mem::map_unpublished(alias, K64, store, offset as u64, Access::ReadWrite)
                .map_err(|e| anyhow!("map alias at pool offset {offset:#x}: {e}"))?;
            let at = window + offset;
            ensure!(mem::readable(at, K64) && mem::readable(alias, K64), "inaccessible view at {offset:#x}");
            // SAFETY: both checked read/write views belong to this single-threaded probe.
            unsafe {
                (at as *mut u64).write_volatile(MARK ^ offset as u64);
                ensure!((alias as *const u64).read_volatile() == MARK ^ offset as u64, "pool to alias mismatch");
                (alias as *mut u64).write_volatile(!MARK);
                ensure!((at as *const u64).read_volatile() == !MARK, "alias to pool mismatch");
            }
            ensure!(mem::shown_bytes(store) == K64, "missing alias accounting");
            mem::unmap(alias, K64).map_err(|e| anyhow!("unmap alias: {e}"))?;
            ensure!(mem::shown_bytes(store) == 0, "alias still counted after unmap");
        }
        // Same reservation type as XMem and the renderer. Exercise both a
        // partial last grain (3 MiB in 4 MiB) and an exact two-grain remap.
        use pengvin_win32::winmem;
        let kind = winmem::pool_reservation_type(winmem::MEM_RESERVE | winmem::MEM_COMMIT);
        // SAFETY: a fresh title reservation, never exposed outside this probe.
        let span = unsafe { winmem::VirtualAlloc(std::ptr::null(), BYTES, kind, winmem::PAGE_READWRITE) };
        ensure!(!span.is_null(), "graphics reservation failed");
        let base = span as usize;
        let invalid = mem::store(mem::Pages { window: false, ..pages(BYTES as u64) })
            .map_err(|e| anyhow!("rollback setup: {e}"))?;
        let refused = mem::map(base, BYTES, invalid, 0, Access::ReadWrite).is_err();
        mem::close(invalid).map_err(|e| anyhow!("rollback close: {e}"))?;
        ensure!(refused && !mem::readable(base, K64), "partial mapping survived a failed second view");
        use pengvin_gpu::vk::feed::{Dirty, Watch, WatchRun, Written};
        use mem::dirty::{self, DrainItem, Faults};
        let mut feed = Dirty::new(Faults::Every);
        for n in [GRAIN + GRAIN / 2, BYTES] {
            mem::map_unpublished(base, n, store, 0, Access::ReadWrite)
                .map_err(|e| anyhow!("graphics mapping {n:#x}: {e}"))?;
            mem::publish(base, n).map_err(|e| anyhow!("graphics publication: {e}"))?;
            ensure!(mem::readable(base, n) && mem::shown_bytes(store) == n, "incomplete graphics mapping");
            ensure!(n == BYTES || !mem::readable(base, n + 1), "padding is accessible");
            // Use the same batched queries as a Vulkan submission. The first
            // one installs the watch. A remap must also publish existing data.
            let mut runs = [WatchRun::new(base as u64, (base + n) as u64)];
            let mut poll = || {
                let mut result = Written::Pages(Vec::new());
                feed.written_batch(&mut runs, &mut |_, pages| result = pages);
                result
            };
            // Reproduce a worker starting I/O before the first feed scan.
            // Overlapping writes must both finish before the page is re-armed.
            let first_io = dirty::open(base, 8);
            let initial = poll();
            ensure!(matches!(&initial, Written::Pages(p) if p.len() == n / mem::PAGE),
                "graphics feed missed the initial view");
            let still_writing = dirty::open(base + 8, 8);
            drop(first_io);
            dirty::reset(base, mem::PAGE).map_err(|e| anyhow!("reset during I/O: {e}"))?;
            let one = Written::Pages(vec![base as u64]);
            ensure!(poll() == one, "feed lost a pending kernel write");
            let protection = || -> Result<u32> {
                let mut mbi = winapi::MEMORY_BASIC_INFORMATION::default();
                // SAFETY: the query only inspects our live view.
                let got = unsafe { winapi::VirtualQuery(span.cast(), &mut mbi, std::mem::size_of::<winapi::MEMORY_BASIC_INFORMATION>()) };
                ensure!(got != 0, "query graphics page");
                Ok(mbi.Protect)
            };
            ensure!(protection()? == winapi::PAGE_READWRITE, "feed re-armed a live I/O buffer");
            // SAFETY: these bytes belong to this test and remain writable through the read.
            let dst = unsafe { std::slice::from_raw_parts_mut((base + 8) as *mut u8, 2) };
            File::open(std::env::current_exe()?)?.read_exact(dst)?;
            ensure!(dst == b"MZ", "kernel read into graphics page failed");
            drop(still_writing);
            ensure!(poll() == one && protection()? == winapi::PAGE_READONLY,
                "feed failed to re-arm after the last writer");
            // SAFETY: the independent pool view is still mapped to the same file offset.
            ensure!(unsafe { ((window + 8) as *const u16).read_volatile() } == u16::from_le_bytes(*b"MZ"),
                "kernel write did not reach the pool");
            ensure!(poll() == Written::Pages(Vec::new()), "graphics feed repeated a clean view");
            for off in [GRAIN - 8, GRAIN, n - 8] {
                // SAFETY: both views are live, writable, and owned by this single-threaded test.
                unsafe {
                    ((base + off) as *mut u64).write_volatile(MARK ^ off as u64);
                    ensure!(((window + off) as *const u64).read_volatile() == MARK ^ off as u64,
                        "graphics alias mismatch at {off:#x}");
                }
            }
            let rejected = dirty::drain_many(&[(base, base + n)], |_, _| false);
            ensure!(matches!(&rejected[..], [DrainItem::Fallback]), "drained an unaccepted view");
            let pages = [GRAIN - mem::PAGE, GRAIN, n - mem::PAGE].map(|off| (base + off) as u64);
            ensure!(poll() == Written::Pages(pages.to_vec()), "missed writes across graphics views");
            ensure!(poll() == Written::Pages(Vec::new()), "graphics feed failed to reset");
            // SAFETY: same live view. Leave one more page open across unmap.
            unsafe { (base as *mut u64).write_volatile(MARK) };
            ensure!(poll() == Written::Pages(vec![base as u64]), "graphics watch did not re-arm");
            // Resetting a subrange must preserve other bits in the same word.
            let third = base + 2 * mem::PAGE;
            // SAFETY: both pages are inside the same live graphics view.
            unsafe {
                (base as *mut u64).write_volatile(!MARK);
                (third as *mut u64).write_volatile(MARK);
            }
            let first = dirty::written(base, mem::PAGE, true, 0)
                .map_err(|e| anyhow!("partial graphics reset: {e}"))?;
            ensure!(first.pages == [base] && !dirty::maybe_written(base, mem::PAGE)
                && dirty::maybe_written(third, mem::PAGE), "partial reset lost a page");
            ensure!(poll() == Written::Pages(vec![third as u64]), "partial reset changed the feed");
            unsafe { (base as *mut u64).write_volatile(!MARK) };
            mem::unmap(base, n).map_err(|e| anyhow!("graphics unmap: {e}"))?;
            ensure!(mem::shown_bytes(store) == 0 && !mem::readable(base, K64), "stale graphics alias");
        }
        mem::commit(base, BYTES, Access::ReadWrite).map_err(|e| anyhow!("graphics fallback: {e}"))?;
        ensure!(mem::readable(base, BYTES), "graphics fallback is inaccessible");
        // SAFETY: all views above have been removed and the reservation is ours.
        ensure!(unsafe { winmem::VirtualFree(span, 0, winmem::MEM_RELEASE) } != 0, "graphics release failed");
        // Register adjacent regions backwards. The first spans a complete
        // 16 MiB summary word and part of a second, with only its tail dirty.
        const LEFT: usize = (16 << 20) + K64;
        const TOTAL: usize = LEFT + K64;
        let low = mem::reserve(Place::Anywhere, TOTAL, K64, Owner::Ours)
            .map_err(|e| anyhow!("sparse reservation: {e}"))?;
        let high = low + LEFT;
        mem::transact(|t| t.split(low..high)).map_err(|e| anyhow!("split watches: {e}"))?;
        for (at, len) in [(high, K64), (low, LEFT)] {
            mem::commit(at, len, Access::ReadWrite).map_err(|e| anyhow!("watch commit: {e}"))?;
            dirty::watch(at, Faults::Every).map_err(|e| anyhow!("sparse watch: {e}"))?;
        }
        let initial = dirty::written(low, TOTAL, true, 0).map_err(|e| anyhow!("initial drain: {e}"))?;
        ensure!(initial.pages.len() == TOTAL / mem::PAGE && !dirty::maybe_written(low, TOTAL),
            "initial drain of adjacent watches failed");
        let tail = high - mem::PAGE;
        // SAFETY: the probe owns both committed regions until release.
        unsafe {
            (high as *mut u64).write_volatile(MARK);
            (tail as *mut u64).write_volatile(!MARK);
        }
        ensure!(!dirty::maybe_written(low, tail - low) && dirty::maybe_written(low, LEFT),
            "sparse scan missed the last page");
        let limited = dirty::written(low, TOTAL, true, 1).map_err(|e| anyhow!("limited drain: {e}"))?;
        ensure!(limited.pages == [tail] && limited.stopped == high, "out-of-order page drain");
        let rest = dirty::written(low, TOTAL, true, 0).map_err(|e| anyhow!("remaining drain: {e}"))?;
        ensure!(rest.pages == [high] && !dirty::maybe_written(low, TOTAL), "lost remaining page");
        for at in [high, low] {
            mem::release(at).map_err(|e| anyhow!("release sparse watch: {e}"))?;
        }
        eprintln!("Windows graphics feed / overlapping I/O / ReadFile / re-arm OK");
        eprintln!("Windows graphics feed / sparse scan / partial reset OK");
        eprintln!("Windows graphics reservations / 3 + 4 MiB / rollback OK");
        eprintln!("Windows graphics feed / first upload / write / re-arm / remap OK");
        mem::page_gone(store, 1).map_err(|e| anyhow!("unmap pool grain: {e}"))?;
        ensure!(!mem::readable(window + GRAIN, K64), "unmapped pool grain still readable");
        mem::page_back(store, 1, GRAIN as u64).map_err(|e| anyhow!("remap pool grain: {e}"))?;
        ensure!(mem::readable(window + GRAIN, K64), "remapped pool grain inaccessible");
        // SAFETY: the second view has been restored over the same live section.
        ensure!(unsafe { ((window + GRAIN) as *const u64).read_volatile() } == MARK ^ GRAIN as u64, "remap lost data");
        Ok(())
    })();
    if mem::shown_bytes(store) != 0 {
        let _ = mem::unmap(alias, K64);
    }
    let release = mem::release(alias);
    let close = mem::close(store);
    check?;
    release.map_err(|e| anyhow!("release alias: {e}"))?;
    close.map_err(|e| anyhow!("close pool: {e}"))?;
    eprintln!("Windows section views / 2 x 2 MiB / 64 KiB alias / remap OK");
    Ok(())
}

fn check_game_folder() -> Result<()> {
    // Use empty markers under portable temp. Never open a real game.
    let temp = tempfile::tempdir()?;
    let parent = temp.path().join("Game folder");
    let root = parent.join("PengVIn-Win10");
    let subdir = root.join("game");
    std::fs::create_dir_all(&subdir)?;
    let exe = root.join("pengvin.exe");
    File::create_new(temp.path().join(GAME_EXE))?;
    ensure!(game_folder(&exe, None).is_err(), "searched above the game's parent");
    let game = parent.join(GAME_EXE);
    File::create_new(&game)?;
    ensure!(game_folder(&exe, None)? == parent, "parent game lookup");
    File::create_new(subdir.join(GAME_EXE))?;
    ensure!(game_folder(&exe, None)? == subdir, "game subfolder priority");
    File::create_new(root.join(GAME_EXE))?;
    ensure!(game_folder(&exe, None)? == root, "local game priority");
    ensure!(game_folder(&exe, Some(game))? == parent, "explicit game priority");
    eprintln!("Windows game location / local / game / parent / explicit OK");
    Ok(())
}

fn check_paths() -> Result<()> {
    use pengvin_core::paths;
    let root = paths::home();
    let temp = root.join("temp");
    ensure!(std::env::current_dir()?.canonicalize()? == root.canonicalize()?, "wrong working directory");
    ensure!(std::env::temp_dir().canonicalize()? == temp.canonicalize()?, "wrong temporary directory");
    ensure!(paths::config_file() == root.join("config.toml") && paths::data_home() == root,
            "configuration or data directory is not portable");
    ensure!(paths::state_home() == root.join("state") && paths::mods() == root.join("mods"),
            "state or mods directory is not portable");
    let mut settings = crate::settings::Settings::default();
    let defaults = crate::settings::Paths::default();
    ensure!(defaults.logs == paths::Place::new(root.join("logs"))
            && defaults.saves == paths::Place::new(root.join("saves"))
            && defaults.cache == paths::Place::new(root.join("cache"))
            && defaults.deps == paths::Place::new(root.join("deps")), "unexpected data directories");
    if let Some(parent) = root.parent() {
        settings.paths.cache = paths::Place::new(parent.join("old-cache"));
        settings.paths.logs = paths::Place::new("logs/custom");
        settings.keep_portable_paths();
        ensure!(settings.paths.cache == defaults.cache && settings.paths.logs == paths::Place::new(root.join("logs/custom")),
                "configuration did not stay local");
    }
    let probe = tempfile::NamedTempFile::new()?;
    ensure!(probe.path().parent().context("temp file directory")?.canonicalize()? == temp.canonicalize()?,
            "temporary file created outside portable root");
    eprintln!("Portable root  {}", root.display());
    Ok(())
}

pub fn check(cpu_only: bool) -> Result<()> {
    check_paths().context("Windows portable folders")?;
    check_game_folder().context("Windows game location")?;
    {
        let scratch = tempfile::tempdir_in(pengvin_core::paths::home())?;
        pengvin_gpu::d3d12x::check_shader_cache(scratch.path()).context("shader cache leases and warm-up journal")?;
        eprintln!("Windows shader cache locks / pipeline inputs / partial write recovery OK");
    }
    eprintln!("[1/5] Windows child process / inherited handles");
    round_trip().context("process handoff")?;
    eprintln!("[2/5] Windows title address range / 64 KiB");
    memory().context("title memory")?;
    eprintln!("  Checking Windows section views");
    section_views().context("Windows pool mapping")?;
    pengvin_loader::check_windows_image().context("PE image, Winsock and BCrypt")?;
    {
        use pengvin_gpu::vk::segments::{Segments, width};
        let span = 128u64 << 30;
        let step = width(span, 2u64 << 30).context("2 GiB segments")?;
        let mut buffers: Vec<_> = (1..=64).rev().map(|i| (i * step, i)).collect();
        let layout = Segments::linear(step, &mut buffers).context("segment order")?;
        let mut pieces = Vec::new();
        layout.pieces(step - 4, 12, |b, off, done, n| pieces.push((b, off, done, n)))
            .context("segment boundary")?;
        ensure!(pieces == [(1, step - 4, 0, 4), (2, 0, 4, 8)], "invalid copy offsets");
        buffers[37].0 += 65536;
        ensure!(Segments::linear(step, &mut buffers).is_none(), "address gap went undetected");
        for (i, pair) in buffers.iter_mut().enumerate() {
            pair.0 = step + i as u64 * (step + 0x40000);
        }
        let table = Segments::from_buffers(step, &mut buffers).context("padded segment table")?;
        ensure!(!table.is_linear() && table.offset(2 * step).is_none(), "padding treated as title memory");
        for i in 1..64 {
            let off = i * step;
            let addr = table.gpu_address(off).context("segment start")?;
            ensure!(table.offset(addr) == Some(off) && table.offset(addr - 1).is_none(),
                "invalid reverse mapping for segment {i}");
        }
        eprintln!("Synthetic 64-buffer linear / segmented / boundary checks OK");
    }
    if cpu_only {
        let workers = pengvin_gpu::d3d12x::precompile::check_windows_workers().map_err(anyhow::Error::msg)?;
        eprintln!("Windows shader workers / process CPU time OK: {workers} concurrent workers");
        eprintln!("Windows shader helper pipes / repeated stages / exclusive large stages / display reset stop OK");
        eprintln!("OK (graphics skipped)");
        return Ok(());
    }
    eprintln!("[3/5] Windows Vulkan device");
    let adapters = pengvin_gpu::vk::context::adapters();
    ensure!(!adapters.is_empty(), "no Vulkan 1.3 adapter found");
    for card in adapters {
        eprintln!("  {:04x}:{:04x}  {}  {} MiB", card.vendor, card.device, card.name, card.local_vram_mib);
    }
    pengvin_win32::settings::install(pengvin_win32::settings::Settings {
        fixed_output: Some((640, 360)),
        ..Default::default()
    });
    let ctx = pengvin_gpu::vk::VkContext::global().context("Vulkan device creation")?;
    eprintln!("  Selected {}", ctx.device_name);
    eprintln!("  Address commands = {}, AMD buffer marker = {}",
        ctx.extensions.device_address_commands, ctx.extensions.buffer_marker);
    if let Some(facts) = ctx.arena_facts() {
        eprintln!("  maxBufferSize = {:#x}, sparseAddressSpaceSize = {:#x}",
            facts.max_buffer_size, facts.sparse_address_space);
    }
    let provider = ctx.title_provider().map_err(|reason| anyhow!("Title memory unavailable: {reason}"))?;
    if let Some(arena) = provider.arena() {
        let count = arena.segments().handles().len();
        let parts = arena.segments();
        let width = parts.width();
        let gaps = parts.bases().windows(2).filter(|p| p[1] - p[0] > width).count();
        eprintln!("  Title memory = {count} buffers, width = {width:#x}, span = {:#x}, gaps = {gaps}, mode = {:?}",
            arena.span(), provider.title_memory());
        for (index, &buffer) in arena.segments().handles().iter().enumerate() {
            let first = parts.bases()[index];
            let last = first + (width - 1);
            ensure!(ctx.windows_buffer(first) == Some((buffer, 0, width))
                    && ctx.windows_buffer(last) == Some((buffer, width - 1, 1)),
                "title address translation failed for segment {index} ({first:#x}..={last:#x})");
            if let Some(&next) = parts.handles().get(index + 1) {
                ensure!(ctx.windows_buffer_at(last, 1) == Some((next, 0, width)),
                    "logical advance failed at segment {index}");
            }
        }
    }
    eprintln!("[4/5] Win32 surface / SDR swapchain / RGB test frame");
    eprintln!("  [4a] Creating Win32 window");
    let window = pengvin_win32::window::title_window().context("creating a Win32 window")?;
    eprintln!("  [4a] Win32 window ready, initializing title memory");
    pengvin_gpu::um::check_windows_memory().map_err(anyhow::Error::msg).context("Windows unified memory")?;
    eprintln!("  [4a] Title memory and CPU alias OK");
    pengvin_gpu::splash::check_windows_present(ctx, window).context("Windows presentation")?;
    eprintln!("[5/5] D3D12X backend / GPU transfer and readback");
    pengvin_gpu::check_windows_backend().map_err(anyhow::Error::msg).context("graphics initialization")?;
    eprintln!("OK (no title loaded)");
    Ok(())
}

// A file dropped on the executable is an absolute path. Keep all CLI
// subcommands unchanged, including those invoked by the title supervisor.
pub fn desktop_launch() -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    let game = args.next().map(PathBuf::from);
    if args.next().is_some() || game.as_ref().is_some_and(|p| !p.is_absolute()) {
        return None;
    }
    let code = match launch(game) {
        Ok(status) if status.success() => return Some(ExitCode::SUCCESS),
        Ok(status) => {
            eprintln!("PengVIn 退出，{status}");
            ExitCode::from(status.code().and_then(|n| u8::try_from(n).ok()).unwrap_or(1))
        }
        Err(error) => {
            eprintln!("启动失败，{error:#}");
            ExitCode::FAILURE
        }
    };
    eprintln!("按回车键关闭窗口。");
    let _ = io::stdin().read_line(&mut String::new());
    Some(code)
}

fn game_folder(exe: &Path, arg: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(path) = arg {
        if path.is_dir() {
            return Ok(path);
        }
        ensure!(path.file_name().is_some_and(|n| n.eq_ignore_ascii_case(GAME_EXE)) && path.is_file(),
                "请拖入 {GAME_EXE} 或它所在的文件夹");
        return Ok(path.parent().context("游戏路径无效")?.to_owned());
    }
    let root = exe.parent().context("程序路径无效")?;
    // Preserve the two existing locations and search exactly one level up.
    // Only --game follows this path. Portable state stays beside pengvin.exe.
    let subdir = root.join("game");
    for dir in [root, subdir.as_path()].into_iter().chain(root.parent()) {
        if dir.join(GAME_EXE).is_file() {
            return Ok(dir.to_owned());
        }
    }
    Err(anyhow!("在程序目录、game 子目录和上一级目录均未找到 {GAME_EXE}。也可将游戏文件拖到 pengvin.exe 上。"))
}

/// Sample CPU time only for the known game thread. No suspension or context reads.
fn main_cpu_ms(tid: u32) -> Option<u64> {
    use pengvin_linux::winapi;
    use std::os::windows::io::{AsRawHandle, OwnedHandle};
    const THREAD_QUERY_LIMITED_INFORMATION: u32 = 0x0800;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetThreadTimes(thread: winapi::HANDLE, created: *mut u64, exit: *mut u64,
            kernel: *mut u64, user: *mut u64) -> i32;
    }
    // SAFETY: the ID was recorded at the title entry point.
    let raw = unsafe { winapi::OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, tid) };
    if raw.is_null() {
        return None;
    }
    // SAFETY: OpenThread returned a new owned handle.
    let thread = unsafe { OwnedHandle::from_raw_handle(raw) };
    let (mut created, mut exit, mut kernel, mut user) = (0, 0, 0, 0);
    // SAFETY: each FILETIME output is two consecutive 32-bit words.
    let ok = unsafe { GetThreadTimes(thread.as_raw_handle(), &mut created, &mut exit, &mut kernel, &mut user) };
    (ok != 0).then_some((kernel + user) / 10_000)
}

/// Sample until Play, even if a loading loop keeps presenting new frames.
pub fn watch_startup() {
    use std::time::Duration;
    let main = pengvin_linux::thread::tid();
    let _ = std::thread::Builder::new().name("startup check".into()).spawn(move || {
        let mut previous = None;
        let mut listed = false;
        let prefix = format!("tid {main} ");
        for seconds in (15..=60).step_by(5) {
            std::thread::sleep(Duration::from_secs(if seconds == 15 { 15 } else { 5 }));
            let Some(requests) = pengvin_gpu::splash::boot_requests() else { return };
            let frames = pengvin_gpu::frames_begun();
            let presents = pengvin_gpu::presents();
            let faults = pengvin_linux::mem::dirty::faults_taken();
            let feed = pengvin_gpu::vk::feed::windows_progress::snapshot();
            let storage = pengvin_hle::modules::dstorage::startup_status();
            let (resumed, parked) = pengvin_win32::thread::startup_counts();
            let cpu = main_cpu_ms(main).map_or_else(|| "?".into(), |n| n.to_string());
            eprintln!("Windows loading: {seconds} s frames={frames} presents={presents} write_faults={faults} {feed} requests={requests} {storage} main_tid={main} main_cpu_ms={cpu} resumed={resumed} parked={parked}");
            let stalled = previous.replace((frames, requests))
                .is_some_and(|(f, r)| f == frames || r == requests);
            if !stalled && frames != 0 {
                continue;
            }
            let waits = pengvin_linux::wait::standing(Duration::from_secs(1));
            if frames == 0 && seconds == 15 {
                eprintln!("游戏尚未开始第一帧，正在记录线程等待状态。程序会继续运行。");
                eprintln!("Windows startup: 15 s, frame=0 main_tid={main} resumed={resumed} parked={parked} waits={}", waits.len());
            }
            // List workers only once. A later change of the main wait still matters.
            if let Some(addr) = pengvin_win32::sync::waiting_address(main) {
                eprintln!("Windows wait: tid {main} WaitOnAddress {addr:#x}");
            }
            for (i, line) in waits.iter().enumerate() {
                if (!listed && i < 64) || line.starts_with(&prefix) {
                    eprintln!("Windows wait: {line}");
                }
            }
            listed = true;
        }
    });
}

// Filter only the Explorer console mirror. The complete launch log stays
// on disk, including periodic statistics and controller pairing retries.
fn show_on_console(line: &[u8]) -> bool {
    if line.starts_with(b"Windows wait: ") || line.starts_with(b"Windows loading: ") {
        return false;
    }
    let prefix = pengvin_core::logging::without_codes(&line[..line.len().min(384)]);
    let text = String::from_utf8_lossy(&prefix);
    let Some((_, info)) = text.split_once("INFO ") else { return true };
    !info.starts_with("keyboard_events: stand-in pad not paired")
        && !info.starts_with("pengvin_gpu::d3d12x::textures::liveness: texture liveness:")
        && !info.starts_with("pengvin_gpu::d3d12x::slot_map: texture residency:")
}

fn launch(game: Option<PathBuf>) -> Result<ExitStatus> {
    let exe = std::env::current_exe()?;
    let dir = game_folder(&exe, game)?;
    let logs = pengvin_core::paths::logs_home().join("launch");
    std::fs::create_dir_all(&logs).with_context(|| logs.display().to_string())?;
    let log = logs.join(format!("{}-{}.log", crate::run::clock::compact(crate::run::clock::now()), std::process::id()));
    let mut output = File::create_new(&log)?;
    eprintln!("游戏目录  {}\n启动日志  {}", dir.display(), log.display());
    const PRECOMPILE: &str = "all";
    eprintln!("正在检查全量着色器缓存。首次编译可能耗时较长，管线预热完成后自动启动游戏。");
    writeln!(output, "PengVIn Windows  {}  --precompile {PRECOMPILE}", dir.display())?;
    let mut process = Command::new(exe)
        .args(["run", "--profile", "default", "--precompile", PRECOMPILE, "--game"])
        .arg(dir)
        .stderr(Stdio::from(output.try_clone()?))
        .stdout(Stdio::from(output.try_clone()?))
        .spawn().context("创建游戏管理进程")?;
    // The file stays useful even if the child crashes. Read bounded chunks to
    // avoid buffering the entire session and keep showing progress in Explorer.
    let mut reader = io::BufReader::new(File::open(&log)?);
    let mut console = io::stdout().lock();
    const LIMIT: usize = 64 << 10;
    let mut line = Vec::with_capacity(8192);
    let status = loop {
        let done = process.try_wait()?;
        loop {
            let n = reader.by_ref().take((LIMIT - line.len()) as u64).read_until(b'\n', &mut line)?;
            if n == 0 && (done.is_none() || line.is_empty()) {
                break;
            }
            if !line.ends_with(b"\n") && line.len() < LIMIT && done.is_none() {
                break;
            }
            if show_on_console(&line) {
                let _ = console.write_all(&line);
            }
            line.clear();
        }
        let _ = console.flush();
        if let Some(status) = done {
            break status;
        }
        std::thread::sleep(std::time::Duration::from_millis(120));
    };
    writeln!(output, "PengVIn Windows  {status}")?;
    eprintln!("启动日志  {}", log.display());
    Ok(status)
}
