# PengVIn Windows Native Port — Engineering Handoff & Local Tuning Guide

> **Audience**: Next engineer / coding agent with access to a **Windows 10 1803+ / Windows 11 x86-64** machine equipped with an **Intel CPU (AVX2 / Hybrid P+E cores)** and an **NVIDIA RTX GPU (Vulkan 1.3+)**.
>
> **Origin**: Upstream PengVIn from Radicle (`https://iris.radicle.network/z2K8fticzSEZb5PF9YDFk2GHY3V3b.git`, commit `bd66bed - Keep installation and updates available.`).
>
> **Ported Repo**: `https://github.com/zdjwqqzzy-ctrl/pengvin-windows` (branch `main`, initial port commit `bf3d135`).
>
> **Design Mandate**: Do **not** rely on POSIX/Wine translation layers. Talk directly to native Windows, Intel CPU, and NVIDIA GPU APIs to minimize overhead and tune to hardware limits.

---

## 1. Current Status & Verification Boundary

### What IS Verified (Linux Cross-Compile VM)
- **Full workspace cross-compile (`x86_64-pc-windows-gnu`, release, `--no-default-features`)**: **0 errors**, produces valid PE32+ executable `target/x86_64-pc-windows-gnu/release/pengvin.exe` with `RUSTFLAGS="-C target-cpu=x86-64-v3"`.
- **PE32+ Inspection (`file` & `x86_64-w64-mingw32-objdump -p`)**:
  - Format: `PE32+ executable (console) x86-64, for MS Windows, 21 sections`
  - Size (unstripped, `debug = "line-tables-only"` in `[profile.release]`): `294 MiB`
  - Static/dynamic DLL imports (zero POSIX / Cygwin / MSYS / `libgcc_s` / `libstdc++` / `libwinpthread` dependencies):
    - `api-ms-win-core-synch-l1-2-0.dll`
    - `AVRT.dll`
    - `bcrypt.dll`
    - `bcryptprimitives.dll`
    - `kernel32.dll` / `KERNEL32.dll`
    - `msvcrt.dll`
    - `ntdll.dll`
    - `ole32.dll`
    - `USER32.dll`
    - `WINMM.dll`
    - `WS2_32.dll`
  - Confirmed imported optimization APIs in the binary IAT: `GetWriteWatch`, `ResetWriteWatch`, `QueryDisplayConfig`, `DisplayConfigGetDeviceInfo`.
  - Runtime `LoadLibraryW` DLLs: `vulkan-1.dll`, `xinput1_4.dll` (with fallback), `avrt.dll` (cached in `OnceLock` in `sink_wasapi.rs`, also directly linked via `avrt_windows.rs`), `pengvin_dlss.dll`, `pengvin_rr.dll`.
- **Linux Regression & Unit Tests**:
  - `cargo check -p pengvin --no-default-features`: **PASS (0 errors, 90 warnings)**
  - `cargo test -p pengvin-core`: **24 passed, 0 failed**
  - `cargo test -p pengvin-formats`: **26 passed, 0 failed, 2 ignored** (AVX2/POPCNT hardware tests ignored in VM)
  - `cargo test -p pengvin-pe`: **1 passed, 0 failed**
  - `cargo test -p pengvin-loader --lib console_insn`: **11 passed, 0 failed**
  - `cargo test -p pengvin-shader --lib nvidia`: **11 passed, 1 failed** — `spirv::tests::register_models::every_row_validates_and_stores_the_same_words_with_nvidia_shapes_on_and_off` failed with `spirv-val` error `[VUID-CullPrimitiveEXT-CullPrimitiveEXT-07036]` on unmodified upstream `crates/pengvin-shader` code (newer system `spirv-val` check vs upstream `bd66bed`).

### What is NOT Verified Yet (Requires Real Windows Hardware)
- **Zero Windows runtime execution has been performed.** Every Win32/COM/Vulkan/Reflex/WASAPI/XInput/VEH path was written from OS/hardware specifications and verified only through cross-compilation, linking, symbol checks (`nm`), and PE32+ import inspection.
- **`x86_64-pc-windows-msvc` build** has not been compiled yet (only `x86_64-pc-windows-gnu` was available on the Linux build VM).
- **Optional GUI `launcher` feature (`--features launcher`)** has not been built for Windows yet (only `--no-default-features` CLI/runtime binary was built and linked).

---

## 2. Repository & Workspace Overview

Workspace uses Rust **edition 2024**, `rust-version = "1.100"`, `resolver = "3"`.

- **Apps (`apps/`)**:
  - `pengvin`: Main CLI + runtime binary (`default = ["launcher"]`, `launcher = ["dep:pengvin-gui", "dep:pulldown-cmark"]`, `experiments`, `diagnostics`, `profiling`).
  - `pengvin-kernel`: Auxiliary crate.
- **Crates (`crates/`)**:
  - `pengvin-linux`: Host OS abstraction layer (memory, threads, CPU topology, futex, clocks, fault routing, input, waitables, watchpoints, DRM, network, crash). Contains all `*_windows.rs` native Win32 backends.
  - `pengvin-win32`: Guest Win32/CRT/UCRT/DirectWrite/windowing/avrt/winsock layer.
  - `pengvin-vk`: Vulkan 1.3 loader, context, swapchain, memory/arena/provider, dirty-feed (`feed.rs` with AVX2 inline asm), anti-lag/Reflex, frame pacer.
  - `pengvin-gpu`: D3D12X translation, RT (`host_rt`), object store, pipeline cache, external upscalers (`dlss.rs`, `rr.rs`), HUD.
  - `pengvin-shader`: Console shader -> SPIR-V compiler (already contains NVIDIA lowering: `Wave64::Paired`, `Descriptors::Indexed`, `Addresses::Rebased`).
  - `pengvin-hle`: Console HLE modules (audio/WASAPI, APU, DirectStorage, display, rpcrt4, FidelityFX, files).
  - `pengvin-loader`: PE loader, IAT resolver, SEH/fault guards, detours, hooks, mods framework.
  - `pengvin-core`, `pengvin-pe`, `pengvin-formats`, `pengvin-game`, `pengvin-mod`, `pengvin-probe`, `pengvin-profile`, `pengvin-gui`, `pengvin-experiments`, `pengvin-nvml`, `rico`.

### Cargo Target Gates Modified
- `crates/pengvin-linux/Cargo.toml`: `libc` and `gimli` gated under `[target.'cfg(unix)'.dependencies]`.
- `crates/pengvin-gui/Cargo.toml`: `fontique` (`fontconfig-dlopen`) gated under `[target.'cfg(target_os = "linux")'.dependencies]`.
- `apps/pengvin/Cargo.toml`: `rustix` and optional `pengvin-experiments` gated under `[target.'cfg(unix)'.dependencies]`.

---

## 3. Complete Windows Port File Map

### Dedicated Windows Backend Modules
| File | Purpose |
| --- | --- |
| `crates/pengvin-linux/src/winapi.rs` | Self-contained Win32/NT FFI bindings & dynamic `GetProcAddress` loaders (`VirtualAlloc2`, `MapViewOfFile3`, `UnmapViewOfFile2`, `WaitOnAddress`, `WakeByAddress*`, `SetThreadDescription`, `CreateWaitableTimerExW`, `GetCurrentThreadStackLimits`, `GetWriteWatch`, `ResetWriteWatch`). |
| `crates/pengvin-linux/src/mem_windows.rs` | Virtual memory reservations, 64 KiB placeholder splitting/coalescing, `MEM_WRITE_WATCH` + `GetWriteWatch`/`ResetWriteWatch` fast path (`reserve_write_watch`), `Table::{store_generation, release}`, `showing`, hybrid VEH `PAGE_READONLY` atomic bitmap with 64-bit word-skipping `trailing_zeros()` (`tzcnt`) and sound `RETIRED` lifetime list. |
| `crates/pengvin-linux/src/cpu_windows.rs` | Intel Hybrid P-core / E-core classification via `GetLogicalProcessorInformationEx` + `EfficiencyClass`; thread pinning via `SetThreadGroupAffinity`. |
| `crates/pengvin-linux/src/sys_windows.rs` | `GetThreadGroupAffinity`/`SetThreadGroupAffinity`, thread priority mapping, `GetCurrentThreadStackLimits`, `read_own`, thread naming, exit flush hooks. |
| `crates/pengvin-linux/src/clock_windows.rs` | QPC monotonic clocks & `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` high-resolution waitable timers. |
| `crates/pengvin-linux/src/futex_windows.rs` | `WaitOnAddress` / `WakeByAddressSingle` / `WakeByAddressAll`. |
| `crates/pengvin-linux/src/wait_windows.rs` | `Event`, `Semaphore`, `Mutex`, `wait`, `wait_any`; `lost() -> (u64, u32)`. |
| `crates/pengvin-linux/src/fault_windows.rs` | Vectored Exception Handler (VEH) fault router & guarded memory reads/writes. |
| `crates/pengvin-linux/src/input_windows.rs` | Zero-allocation XInput backend (up to 4 pads, prefers ordinal #100 `XInputGetStateEx` for Guide button, falls back to `XInputGetState`; rumble via `XInputSetState`; matches upstream `pad::Kind` / `pad::Found` / `Controllers` API). |
| `crates/pengvin-linux/src/drm_windows.rs` | Windows stub/types matching DRM `AmdgpuDeviceInfo` & `ConnectorInfo` (`refresh_hz: Option<u32>`, `vrr_capable: Option<bool>`). |
| `crates/pengvin-linux/src/thread_windows.rs` | Windows thread registry, scheduling, `CaptureStackBackTrace` unwind helper. |
| `crates/pengvin-linux/src/crash_windows.rs` | Windows crash handling stubs/support. |
| `crates/pengvin-linux/src/net_windows.rs` | Network isolation stubs/types. |
| `crates/pengvin-linux/src/programs_windows.rs` | Helper process stubs/types. |
| `crates/pengvin-linux/src/watchpoint_windows.rs` | Hardware debug register watchpoint support. |
| `crates/pengvin-loader/src/seh/fault_windows.rs` | Windows SEH/VEH fault integration for loader. |
| `crates/pengvin-win32/src/window_windows.rs` | Native Win32 `HWND` window, `WM_INPUT` Raw Input mouse, borderless fullscreen toggle, and `QueryDisplayConfig` + `DisplayConfigGetDeviceInfo` HDR/SDR white-level luminance query. |
| `crates/pengvin-win32/src/avrt_windows.rs` | Direct `#[link(name = "avrt")]` forwarding for guest `avrt.dll`. |
| `crates/pengvin-win32/src/winsock_windows.rs` | Native Winsock2 (`WS2_32.dll`) backend. |
| `crates/pengvin-win32/src/unix_stubs_windows.rs` | Minimal shared types (`Luminance` including `transfer: Option<u32>`). |
| `crates/pengvin-hle/src/modules/audio/sink_wasapi.rs` | Native event-driven WASAPI shared-mode sink using raw COM vtables (`ole32.dll`), `CreateEventW`/`WaitForSingleObject`, and `OnceLock`-cached `avrt.dll` (`AvSetMmThreadCharacteristicsW("Pro Audio")` / `AvRevertMmThreadCharacteristics`). |

### Modified Cross-Platform Files (Key Changes)
- **Vulkan & NVIDIA (`crates/pengvin-vk`)**:
  - `src/vk/ffi.rs`: `LoadLibraryW("vulkan-1.dll")` + `GetProcAddress`; `VK_KHR_win32_surface`; `VK_TIME_DOMAIN_QUERY_PERFORMANCE_COUNTER_KHR = 3`; `VK_NV_low_latency2` (NVIDIA Reflex) structs/constants/PFNs (`vkLatencySleepNV`, etc.).
  - `src/vk/context.rs`: Enables `VK_KHR_win32_surface` on Windows, skips Linux `nvxrt` layer on Windows, adds `VkExtensions::{low_latency2, subgroup_uniform_control_flow}` and enables both when advertised, gates `external_*_fd` to Unix.
  - `src/vk/swapchain.rs`: Adds `NativeWindow::Win32` surface creation, tracks `ACTIVE_SWAPCHAIN` (`active_swapchain()`), chains `VkSwapchainLatencyCreateInfoNV` onto `VkSwapchainCreateInfoKHR.pNext` when `low_latency2` is enabled.
  - `src/vk/anti_lag.rs`: Implements native NVIDIA Reflex (`VK_NV_low_latency2`) sleep mode, timeline-semaphore `vkLatencySleepNV`, and simulation/present markers alongside AMD Anti-Lag 2.
  - `src/vk/arena.rs`: Adds `VK_BUFFER_USAGE_ACCELERATION_STRUCTURE_STORAGE_BIT_KHR` with automatic fallback on sparse buffers (`desired & !VK_BUFFER_USAGE_ACCELERATION_STRUCTURE_STORAGE_BIT_KHR`).
  - `src/vk/provider.rs`: Full Windows port using per-pool `WinSection` (`CreateFileMappingW`), 64 KiB-aligned `Pool.span`, `VirtualAlloc2(MEM_RESERVE | MEM_RESERVE_PLACEHOLDER)` + `VirtualFree(split)` + `MapViewOfFile3(MEM_REPLACE_PLACEHOLDER)` + `UnmapViewOfFile2(MEM_PRESERVE_PLACEHOLDER)`, zero-syscall direct `PoolWindow` read/write with `MapViewOfFile` fallback, `VirtualQuery` in `backed()`, section-relative `mapOffset` in `pages()`, `BackingHandle` in `PagesFrom`.
  - `src/vk/shown.rs` & `src/vk/frame_pacer.rs`: `host_time_domain()` (`VK_TIME_DOMAIN_QUERY_PERFORMANCE_COUNTER_KHR` on Windows) & `host_ticks_to_ns()` (`QueryPerformanceFrequency`).
  - `src/um.rs`: Casts `fd as pengvin_linux::BackingHandle` in `stored()`.
  - `src/light.rs`: Replaced `libc::clock_gettime` with `GetThreadTimes` / `GetProcessTimes`.
  - `src/d3d12x/accounts.rs`: Gated `CpuSampler::read` on `#[cfg(unix)]`.
- **GPU & External Upscalers (`crates/pengvin-gpu`)**:
  - `src/host_rt/mod.rs`: Added `title_buffer_at()` sparse `Provider::Arena` fallback for post-build RT query writes.
  - `src/d3d12x/backend.rs`: Matches `NativeWindow::Win32`.
  - `src/external/dlss.rs` & `src/external/rr.rs`: Native `LoadLibraryW`/`GetProcAddress`, DLL names `pengvin_dlss.dll` / `pengvin_rr.dll` on Windows.
  - `src/d3d12x/descriptors/indexed.rs`, `src/d3d12x/object_store/{budget,catalog}.rs`, `src/d3d12x/object_store.rs`, `src/d3d12x/pipeline.rs`, `src/d3d12x/pager_vram.rs`, `src/host_thread.rs`: Ported to Windows `seek_read`/`seek_write`/std metadata/`VirtualAlloc`/`VirtualProtect`.
- **Win32/CRT (`crates/pengvin-win32`)**:
  - `src/crt.rs` & `src/ucrt.rs`: Bound native MSVCRT/UCRT `_gmtime64_s` and `_localtime64_s` via `#[link_name]`.
  - `src/stdio.rs`: Bound native `__acrt_iob_func`, `_lock_file`, `_unlock_file` via `#[link_name]` on Windows.
  - `src/time.rs`: Exposed `pub fn local_offset_secs() -> i64`.
- **HLE (`crates/pengvin-hle`)**:
  - `src/modules/audio.rs` & `src/modules/audio/sink.rs`: Wired `WasapiBackend` (`sink_wasapi.rs`), gated Linux backends, `current_tid()` -> `GetCurrentThreadId`.
  - `src/modules/audio/{rtkit.rs, speakers.rs, sink/pw_native.rs}`: Gated Unix `dlopen`/`dlsym`.
  - `src/modules/audio/wasapi.rs`: `monotonic_qpc_100ns()` uses `pengvin_linux::clock::monotonic()`.
  - `src/modules/display.rs`: `stamp()` uses native Win32 `GetLocalTime`.
  - `src/modules/fidelityfx/apex.rs`: `usable_size()` uses native `_msize`.
  - `src/modules/rpcrt4.rs`: `random()` uses native `BCryptGenRandom`.
  - `src/modules/dstorage.rs`, `src/modules/dstorage/store.rs`: `seek_read`/`seek_write`, `File::try_lock()`, std metadata, gated `posix_fadvise`.
  - `src/modules/files_linux.rs`: In-place `#[cfg(windows)]` port (`stat_fields`, `File::set_times`, `set_readonly`, dir remove fallback).
- **Profile (`crates/pengvin-profile`)**:
  - `src/format.rs`: `CreateFileMappingW`/`MapViewOfFile`/`UnmapViewOfFile`.
  - `src/read/{blocked.rs, path.rs}`: Gated Linux `SYS_*` tables/arms.
  - `src/symbols.rs`: `OpenProcess(PROCESS_TERMINATE)` / `TerminateProcess` + `child.wait()`.
- **App (`apps/pengvin`)**:
  - `src/title.rs`: Added `#[cfg(windows)] fn log_native_hardware()` printing Intel P/E thread layout, `avx2`/`fma`/`bmi2`/`clflushopt`/`clwb` (via `is_x86_feature_detected!` + `__cpuid_count(7, 0).ebx`), selected Vulkan GPU / VRAM, and active native host subsystems; `stack_bounds()` uses `GetCurrentThreadStackLimits`.
  - `src/stream_pager/title_writes.rs`: Split ELF-only `.hidden`/`.type`/`.size` directives into `#[cfg(unix)]` vs COFF/PE `#[cfg(not(unix))]` `global_asm!` blocks (Win64 ABI `rcx`/`rdx` + 32-byte shadow space already intact).
  - `src/run/mod.rs`: Cross-platform `pub(crate) RawFd` (`i32` on Unix, `u64` on Windows).
  - `src/run/spec.rs`: `tempfile::tempfile()` handoff + `SetHandleInformation(HANDLE_FLAG_INHERIT)` on Windows (clears inherit on channel pipe reader); gates `systemd-run`/`pre_exec`/`process_group` to Unix.
  - `src/run/child.rs`: `SetConsoleCtrlHandler` + `OpenProcess`/`TerminateProcess` + `watch_child()` polling `try_wait()` on Windows.
  - `src/run/session.rs` & `src/run/channel.rs`: Loopback TCP `127.0.0.1:0` `BenchmarkLink` (lazy `accept()` on host `reply()`) + `TcpStream::connect` `AckStream` on Windows; `FromRawHandle` in `Channel::adopt()` / `handoff()`.
  - `src/run/plan.rs`: `GlobalMemoryStatusEx` for `available_ram_mib()` on Windows; gates `dlsym` & `sudo`.
  - `src/run/clock.rs`: Native `_localtime64_s` + `strftime`.
  - `src/run/lock.rs`: Cross-platform `File::try_lock()`.
  - `src/run/record.rs`: `std::os::windows::fs::symlink_file`.
  - `src/run/recording.rs`: Uses `crate::run::RawFd` in `off` module.
  - `src/mods_folder.rs`: `symlink_metadata` + `std::fs::rename` fallback on non-Unix.
  - `src/pengvin_menu/sys.rs`: `VirtualAlloc`/`VirtualProtect`/`FlushInstructionCache` + `pengvin_linux::sys::read_own` in `peek()`.
  - `src/main.rs`: Uses `crate::run::RawFd`, gates `profiling::attach` to `#[cfg(unix)]`.
  - `src/playtime.rs`, `src/benchmark/{cli.rs, export.rs}`, `src/light/file.rs`, `src/stream_pager/stats.rs`, `src/setup/{mod.rs, mfg.rs, sdk.rs, tool.rs}`: Cross-platform gating & native std/Win32 equivalents.

---

## 4. Build Instructions

### On Windows (Recommended: MSVC toolchain)
Install Rust (`x86_64-pc-windows-msvc`), Visual Studio C++ Build Tools (for `libdeflate-sys`, `zstd-sys`, `blake3`, `libsqlite3-sys`), `glslang`, and latest NVIDIA Game Ready/Studio driver (Vulkan 1.3+).

```powershell
# Portable Intel AVX2/FMA/BMI1/BMI2 release build (-C target-cpu=x86-64-v3 -C codegen-units=1)
.\build-windows.ps1

# Tuned for the exact local Intel CPU (-C target-cpu=native -C codegen-units=1)
.\build-windows.ps1 -Native

# Debug build for local troubleshooting
.\build-windows.ps1 -DebugBuild

# MinGW-w64 GNU toolchain
.\build-windows.ps1 -Gnu

# Attempt optional GUI launcher build (not yet verified on Windows)
.\build-windows.ps1 -Gui
```

> **Note on Binary Size**: `[profile.release]` sets `debug = "line-tables-only"`, which makes the unstripped `pengvin.exe` ~294 MiB. For distribution (after crash debugging is done), strip with `llvm-strip` / `x86_64-w64-mingw32-strip` or build with a stripped profile.

### Cross-Compile from Linux (`x86_64-pc-windows-gnu`)
```sh
CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc \
CXX_x86_64_pc_windows_gnu=x86_64-w64-mingw32-g++ \
AR_x86_64_pc_windows_gnu=x86_64-w64-mingw32-ar \
CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc \
RUSTFLAGS="-C target-cpu=x86-64-v3" \
cargo build --target x86_64-pc-windows-gnu --release --no-default-features -p pengvin

# Verify PE32+ format and imports
file target/x86_64-pc-windows-gnu/release/pengvin.exe
x86_64-w64-mingw32-objdump -p target/x86_64-pc-windows-gnu/release/pengvin.exe | grep "DLL Name:" | sort -u
```

---

## 5. Already-Implemented Hardware Optimizations

1. **Intel CPU SIMD**:
   - Upstream `crates/pengvin-vk/src/vk/feed.rs` already implements `changed_page_avx2` and `diff_and_snapshot_page_avx2` (`vmovdqu ymm` inline assembly, runtime `is_x86_feature_detected!("avx2")` dispatch, parallelized via `feed/parallel.rs`).
   - `build-windows.ps1` defaults to `-C target-cpu=x86-64-v3 -C codegen-units=1` (AVX2, FMA, BMI1, BMI2, POPCNT, LZCNT); `-Native` unlocks host microarchitecture instructions (e.g., AVX-VNNI / GFNI / newer scheduling on Alder Lake–Arrow Lake).
2. **Intel Hybrid P-core / E-core Scheduling**:
   - `cpu_windows.rs` queries `GetLogicalProcessorInformationEx` and classifies cores by `EfficiencyClass`, separating Performance vs Efficiency threads and pinning via `SetThreadGroupAffinity`.
3. **Hybrid Memory & Dirty-Page Tracking (`mem_windows.rs`)**:
   - Pure anonymous `reserve_write_watch()` uses `MEM_RESERVE | MEM_WRITE_WATCH` + `GetWriteWatch` / `ResetWriteWatch` (zero page faults, zero `VirtualProtect` TLB shootdowns).
   - Placeholder-capable reservations (`VirtualAlloc2` + `MapViewOfFile3` + `UnmapViewOfFile2`) use lock-free `FAST_SLOTS` VEH atomic bitmaps with 64-bit word skipping + `trailing_zeros()` (`tzcnt`), keeping removed regions in `RETIRED` so lock-free VEH dereferences never UAF.
4. **Zero-Syscall Shared Pool Reads/Writes (`vk/provider.rs`)**:
   - `PoolWindow` keeps a mapped view of the per-pool `WinSection`, falling back to temporary `MapViewOfFile` only outside the window.
   - `Pool.span` is rounded up to 64 KiB (`ALLOC_GRANULARITY`) so Windows placeholder split/replace/unmap rules are strictly satisfied.
5. **NVIDIA RTX / Vulkan 1.3+**:
   - Existing NVIDIA shader lowering in `pengvin-shader` (`Wave64::Paired`, `Descriptors::Indexed`, `Addresses::Rebased`).
   - Native **NVIDIA Reflex (`VK_NV_low_latency2`)** wired in `ffi.rs`, `context.rs`, `swapchain.rs` (`VkSwapchainLatencyCreateInfoNV`), and `anti_lag.rs` (`vkLatencySleepNV`).
   - `VK_KHR_shader_subgroup_uniform_control_flow` enabled when advertised.
   - `VK_BUFFER_USAGE_ACCELERATION_STRUCTURE_STORAGE_BIT_KHR` with sparse fallback + `title_buffer_at()` in `host_rt/mod.rs`.
   - Note: `feed/card.rs` intentionally keeps `staging_type` preferring `HOST_CACHED` (do **not** blindly force `DEVICE_LOCAL` / ReBAR without checking, because `VkCopies` performs CPU readbacks as well as uploads).
6. **Low-Latency Audio / Timing / Display**:
   - Event-driven WASAPI shared-mode sink with `OnceLock`-cached `avrt.dll` MMCSS `"Pro Audio"` boost.
   - `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` waitable timers + QPC (`VK_TIME_DOMAIN_QUERY_PERFORMANCE_COUNTER_KHR = 3`).
   - `DisplayConfigGetDeviceInfo` HDR state & SDR white-level luminance query.

---

## 6. Known Gaps, Runtime Risks & Must-Check Items

Read this list carefully before debugging on real Windows hardware:

1. **`MEM_WRITE_WATCH` vs `MEM_RESERVE_PLACEHOLDER` Mutual Exclusion**:
   - Windows forbids combining `MEM_WRITE_WATCH` with `MEM_RESERVE_PLACEHOLDER`. Currently `mem::reserve()` creates placeholder reservations (VEH bitmap path), while `mem::reserve_write_watch()` creates pure anonymous `MEM_WRITE_WATCH` reservations. Nothing in `vk/feed/watch.rs` or callers automatically opts pure-anonymous allocations into `reserve_write_watch()` yet — measure VEH fault counts first, then route eligible pure-anonymous buffers to `reserve_write_watch()`.
2. **Thread Pinning on >64 Logical Processors / Hybrid Scheduling**:
   - `sys_windows.rs::set_affinity()` uses `SetThreadGroupAffinity` and picks the first non-zero `u64` group word. On Intel 12th–15th gen / Core Ultra (<=64 threads, single group) this works; verify with `SetThreadSelectedCpuSets` or `SetThreadIdealProcessorEx` if Windows Thread Director fights hard affinity masks (especially when background/compile threads run on E-cores).
3. **`Pool.span` / `MapViewOfFile3` / `VirtualAlloc2` Placeholder Lifecycle**:
   - First real Windows test of `vk/provider.rs` and `mem_windows.rs`: verify placeholder split/coalesce/commit/decommit/unmap transitions never hit `ERROR_INVALID_ADDRESS` (487) or `ERROR_INVALID_PARAMETER` (87), especially when partial 4 KiB pages inside a 64 KiB placeholder are committed (`mem_windows.rs::commit()`).
4. **VEH `FAST_SLOTS` Capacity & `RETIRED` Growth**:
   - `FAST_SLOTS` holds 32 watched regions; if a real game creates >32 watched reservations, regions beyond slot 32 will NOT be in `FAST_SLOTS` and `on_write_fault` won't see them! Fix immediately if hit: fall back to scanning a lock-free list or `RwLock`/epoch-reclaimed slice in `on_write_fault` (or bump `MAX_FAST` + add a slow-path check).
5. **NVIDIA Reflex (`VK_NV_low_latency2`) Validation**:
   - Run with Vulkan validation layers (`VK_LAYER_KHRONOS_validation`) on an RTX GPU and verify `VkSwapchainLatencyCreateInfoNV`, `vkSetLatencySleepModeNV`, `vkLatencySleepNV`, and marker ordering produce zero VUID errors and measurable click-to-photon reduction.
6. **HDR Peak Luminance in `window_windows.rs`**:
   - `display_luminances()` reads real Advanced Color enabled bit & `GET_SDR_WHITE_LEVEL`, **but** currently hardcodes `max_nits = 1000.0` / `min_nits = 0.01` when HDR is enabled. Replace with real DXGI `IDXGIOutput6::GetDesc1()` (`MinLuminance`, `MaxLuminance`, `MaxFullFrameLuminance`, `ColorSpace`) so HDR tone mapping matches the user's actual OLED/Mini-LED monitor.
7. **WASAPI Backend Identity & Exclusive Mode / Latency**:
   - `sink_wasapi.rs::kind()` currently returns `SinkBackend::PipeWirePulse` (reusing the existing enum variant). Consider adding `SinkBackend::Wasapi`, querying `IAudioClient3::GetSharedModeEnginePeriod` / `InitializeSharedAudioStream` for minimum latency periods (often 2–3 ms vs the current 20 ms minimum floor at `sink_wasapi.rs:208`), and handling `AUDCLNT_E_DEVICE_INVALIDATED` (device hot-plug).
8. **Child Process Tree Termination (`apps/pengvin/src/run/child.rs`)**:
   - On Windows, `terminate_pid()` kills only the direct child PID (not grandchildren). Wrap spawned children in a **Windows Job Object** with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` for leak-free process group cleanup.
9. **Handle Inheritance Race (`apps/pengvin/src/run/spec.rs`)**:
   - `SetHandleInformation(HANDLE_FLAG_INHERIT, ...)` works, though on multithreaded processes `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` (explicit handle whitelist) avoids leaking unrelated inheritable handles into children.
10. **`pengvin_menu/sys.rs` & `dstorage` & `files_linux.rs`**:
    - Verify game file I/O (`dstorage/store.rs` `seek_read`/`seek_write`, `files_linux.rs` rename/readonly semantics, Windows case-insensitive paths) and check `pengvin_menu` memory peeking (`read_own`).
11. **Optional `pengvin_dlss.dll` / `pengvin_rr.dll` Bridges**:
    - The loader expects native Windows DLLs exporting `pengvin_dlss_create_v1`, `pengvin_dlss_record_v1`, `pengvin_dlss_destroy_v1` (see `crates/pengvin-gpu/src/external/dlss/adapter.rs`). Implement or package the NGX/Streamline bridge DLLs on Windows to activate DLSS SR / Ray Reconstruction.
12. **MSVC Build & Compiler Warnings**:
    - Test `.\build-windows.ps1` with `x86_64-pc-windows-msvc` (some `cfg(windows)` CRT calls like `_localtime64_s`, `_gmtime64_s`, `__acrt_iob_func`, `_lock_file`, `_unlock_file`, `_msize` should work directly on UCRT; verify link flags and `vcruntime140`/`ucrtbase`).
    - Current build emits ~92 dead-code/unused warnings in `apps/pengvin` (mostly Linux-only `settings/*` and `setup/*` helpers when `launcher` is off).
13. **GUI `launcher` Feature**:
    - Build & fix `.\build-windows.ps1 -Gui` if a native desktop launcher window is desired (check `pengvin-gui` deps on Windows).
14. **Pre-existing Upstream `spirv-val` Failure**:
    - `pengvin-shader` test `register_models::every_row_validates_and_stores_the_same_words_with_nvidia_shapes_on_and_off` fails under newer `spirv-val` (`VUID-CullPrimitiveEXT-CullPrimitiveEXT-07036` on `OpVariable %_ptr_Output__arr_bool_uint_128`). Unrelated to the Windows port, but worth checking on NVIDIA drivers (mesh shaders).
15. **Missing Windows Runtime Info in `drm_windows.rs`**:
    - `connected_connectors()` currently returns empty `Vec`; populate real refresh rate & VRR (G-Sync/Adaptive Sync) capability via `EnumDisplaySettingsExW` / DXGI / NVAPI if desired for Vsync advice UI.

---

## 7. Local Testing & Tuning Playbook (Recommended Order)

1. **Toolchain & First Build (MSVC + GNU)**:
   - Run `.\build-windows.ps1` (MSVC) and fix any MSVC-specific link/ABI issues.
   - Compare with `.\build-windows.ps1 -Native` once MSVC is green.
2. **CLI Smoke Tests (No Game Needed)**:
   - `pengvin.exe --help`
   - `pengvin.exe input` (verify XInput detection & Guide button ordinal #100)
   - `pengvin.exe inspect <some.exe>`
   - `pengvin.exe lib-exports <some.lib>`
   - Run Windows-native unit tests: `cargo test --target x86_64-pc-windows-msvc -p pengvin-pe -p pengvin-formats -p pengvin-core` (this also unlocks the **2 AVX2/POPCNT BCPack tests** that were ignored on the Linux VM!).
3. **Hardware Detection & Vulkan Init**:
   - Launch with `VK_LAYER_KHRONOS_validation` enabled (where available) and `RUST_LOG=info,pengvin_vk=debug,pengvin_linux=debug`.
   - Confirm `log_native_hardware()` prints accurate Intel P/E thread counts, `avx2=true fma=true bmi2=true clflushopt=true clwb=...`, NVIDIA RTX GPU name/VRAM, and check `anti_lag.rs` logs `"NVIDIA Reflex (VK_NV_low_latency2) on"`.
4. **Memory / Placeholder / Dirty Tracking Verification**:
   - Stress-test `mem_windows.rs` & `vk/provider.rs` with unit tests on Windows covering:
     - `VirtualAlloc2` reserve -> split -> `MapViewOfFile3` -> read/write via `PoolWindow` -> `UnmapViewOfFile2` -> coalesce -> release.
     - `reserve_write_watch` + `dirty::watch` + writes + `dirty::drain` + `dirty::reset` (assert `faults_taken() == 0`!).
     - VEH bitmap path: >32 watched regions, partial-word ranges, `max` truncation & bit restoration, concurrent `forget_range`.
5. **Runtime Boot & Performance Profiling**:
   - Profile with **Windows Performance Recorder / WPA (ETW)** or **NVIDIA Nsight Graphics / Systems**.
   - Measure & tune in order of ROI:
     1. **VEH write-fault rate**: Route pure-anonymous hot regions to `reserve_write_watch()` (`GetWriteWatch`) to eliminate fault overhead.
     2. **PCIe / ReBAR staging**: Benchmark `HOST_CACHED` vs write-combined / `DEVICE_LOCAL` host-visible staging on `feed/card.rs` strictly for upload-only rings (keep `HOST_CACHED` for readbacks!).
     3. **Intel Hybrid P/E core scheduling**: Benchmark `SetThreadGroupAffinity` vs `SetThreadSelectedCpuSets` + `THREAD_PRIORITY_HIGHEST` for title sim/render/present threads, keeping shader compilation and background I/O on E-cores.
     4. **NVIDIA Reflex & Frame Pacing**: Tune `vkLatencySleepNV` placement against `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` pacing and verify frame-time 1% / 0.1% lows.
     5. **WASAPI Audio Latency**: Switch from fixed 20 ms shared-mode floor to `IAudioClient3` minimal engine period.
     6. **HDR Accuracy**: Swap hardcoded `1000.0` nits in `window_windows.rs` for `IDXGIOutput6::GetDesc1()`.
     7. **Process Supervision & Handle Safety**: Upgrade `child.rs` to Job Objects and `spec.rs` to `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`.
     8. **Shader Compilation Throughput**: Verify `pengvin-shader` parallel compile scaling across Intel P+E cores and `pengvin-gpu` pipeline cache hit rate across restarts.
     9. **MSVC PGO / ThinLTO**: Collect profile-guided optimization data (`-Cprofile-generate` -> gameplay route -> `-Cprofile-use`) for hot CPU translation/feed paths.

---

## 8. Key Reference Symbols

| Subsystem | File & Symbol |
| --- | --- |
| Startup hardware banner | `apps/pengvin/src/title.rs::log_native_hardware` |
| `MEM_WRITE_WATCH` API | `crates/pengvin-linux/src/mem_windows.rs::reserve_write_watch` |
| `GetWriteWatch` + `tzcnt` drain | `crates/pengvin-linux/src/mem_windows.rs::dirty::written` |
| Hybrid P/E core topology | `crates/pengvin-linux/src/cpu_windows.rs::{read_windows_topology, place, host}` |
| High-res waitable timer | `crates/pengvin-linux/src/clock_windows.rs` (`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`) |
| AVX2 dirty-page diff | `crates/pengvin-vk/src/vk/feed.rs::{changed_page_avx2, diff_and_snapshot_page_avx2}` |
| Placeholder + `WinSection` pool | `crates/pengvin-vk/src/vk/provider.rs::{WinSection, PoolWindow}` |
| NVIDIA Reflex | `crates/pengvin-vk/src/vk/{ffi.rs, context.rs, swapchain.rs, anti_lag.rs}` |
| RT sparse fallback | `crates/pengvin-vk/src/vk/arena.rs`, `crates/pengvin-gpu/src/host_rt/mod.rs::title_buffer_at` |
| QPC Vulkan calibration | `crates/pengvin-vk/src/vk/shown.rs::{host_time_domain, host_ticks_to_ns}` |
| WASAPI + cached `avrt.dll` | `crates/pengvin-hle/src/modules/audio/sink_wasapi.rs::{WasapiBackend, avrt_fns}` |
| DisplayConfig HDR query | `crates/pengvin-win32/src/window_windows.rs::display_luminances` |
| XInput controller backend | `crates/pengvin-linux/src/input_windows.rs` |
| DLSS / RR dynamic DLL names | `crates/pengvin-gpu/src/external/{dlss.rs, rr.rs}` |
| Process handoff & supervision | `apps/pengvin/src/run/{spec.rs, child.rs, session.rs, channel.rs}` |
