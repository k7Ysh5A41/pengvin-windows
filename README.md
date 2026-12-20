<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/splash.svg">
    <img src="assets/logo-light.svg" alt="PengVIn" width="460">
  </picture>
</p>

<h1 align="center">PengVIn</h1>

<p align="center">
  The penguin supremacy
</p>

## Windows 10 x64 启动测试

[下载 Windows x64 测试包](https://raw.githubusercontent.com/k7Ysh5A41/pengvin-windows/refs/heads/downloads/PengVIn-Win10-x64.zip) · [查看下载分支](https://github.com/k7Ysh5A41/pengvin-windows/tree/downloads)

本分支加入了原生 Windows 启动入口、系统 Vulkan 选卡和进程、内存、显示自检。使用方法见 [Windows 10 启动说明](WINDOWS-10.md)。测试版以启动为目标，尚未确认 RX 6950 XT 的游戏实机表现。

## Note — Windows / Intel / NVIDIA Native Port

This fork (`pengvin-windows`) ports PengVIn natively to **Windows x86-64 + Intel CPU + NVIDIA GPU** without POSIX/Wine translation layers:

- **Intel CPU**: Native AVX2/FMA/BMI1/BMI2 dirty-page scanning (`vmovdqu ymm` inline assembly), hybrid P-core / E-core topology detection & thread pinning via `GetLogicalProcessorInformationEx` + `SetThreadGroupAffinity`, high-resolution waitable timers (`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`) + QPC monotonic clocks.
- **NVIDIA GPU**: Direct `vulkan-1.dll` loading with `VK_KHR_win32_surface`, `Wave64::Paired` / Warp-32 shader lowering, `Descriptors::Indexed` / `Addresses::Rebased`, `VK_KHR_ray_query` / RT Core acceleration structure sparse fallback, native **NVIDIA Reflex (`VK_NV_low_latency2`)** sleep & markers, and `pengvin_dlss.dll` / `pengvin_rr.dll` native hooks.
- **Native Windows Subsystems**: Per-pool `CreateFileMappingW` + 64 KiB-aligned `VirtualAlloc2` placeholders / `MapViewOfFile3` / `UnmapViewOfFile2` + VEH hybrid dirty tracking (`MEM_WRITE_WATCH` + `GetWriteWatch` fast path on pure anonymous reservations), event-driven **WASAPI** shared-mode audio with MMCSS `"Pro Audio"` boost, **XInput** gamepads, `BCryptGenRandom`, `GetLocalTime` / `_localtime64_s`, `DisplayConfigGetDeviceInfo` HDR luminance query, and loopback TCP benchmark acknowledgement IPC.

> **Verification Note**: Cross-compiled cleanly to PE32+ (`x86_64-pc-windows-gnu`) and regression-tested on Linux. Windows/Intel/NVIDIA runtime execution cannot be tested on the Linux build environment.
>
> **Detailed Engineering Handoff**: See [HANDOFF.md](HANDOFF.md) for the full file map, architecture notes, exact verification results, known runtime risks, and local Windows/Intel/NVIDIA testing & tuning playbook.

### Build on Windows (`build-windows.ps1`)

```powershell
# Default optimized build (-C target-cpu=x86-64-v3: AVX2/FMA/BMI1/BMI2)
.\build-windows.ps1

# Host-tuned build (-C target-cpu=native)
.\build-windows.ps1 -Native

# MinGW-w64 GNU toolchain
.\build-windows.ps1 -Gnu
```

## 说明（中文）

本仓库（`pengvin-windows`）将 PengVIn 原生移植到 **Windows x86-64 + Intel CPU + NVIDIA GPU**，不依赖 POSIX/Wine 转译层，直接对接 Windows 与硬件原生 API：

- **Intel CPU**：原生 AVX2/FMA/BMI1/BMI2 脏页扫描（`vmovdqu ymm` 内联汇编）、基于 `GetLogicalProcessorInformationEx` + `SetThreadGroupAffinity` 的大小核（P-core/E-core）拓扑识别与线程绑核、高精度可等待定时器与 QPC 单调时钟。
- **NVIDIA GPU**：直连 `vulkan-1.dll` 与 `VK_KHR_win32_surface`、Warp-32（`Wave64::Paired`）着色器降级、`VK_KHR_ray_query` 光追稀疏回退、原生 **NVIDIA Reflex（`VK_NV_low_latency2`）** 低延迟睡眠与标记，以及 `pengvin_dlss.dll` / `pengvin_rr.dll` 加载入口。
- **原生 Windows 子系统**：`CreateFileMappingW` + `VirtualAlloc2` 64 KiB 占位符 / `MapViewOfFile3` / `UnmapViewOfFile2` + `MEM_WRITE_WATCH`/`GetWriteWatch` 与 VEH 混合脏页追踪、事件驱动 **WASAPI**（含 `AvSetMmThreadCharacteristicsW("Pro Audio")`）、**XInput** 手柄、`DisplayConfigGetDeviceInfo` HDR 亮度查询与原生 Win32 进程监督。

> **验证说明**：已在 Linux 环境中完成 `x86_64-pc-windows-gnu` PE32+ 交叉编译、导入表检查及 Linux 回归测试；由于无 Windows/Intel/NVIDIA 真机环境，运行时表现需在目标机器实测。完整交接信息（文件清单、已知风险、测试与调优步骤）见 [HANDOFF.md](HANDOFF.md)。

## Requirements

- **Windows**: Windows 10 1803+ / Windows 11 x86-64, Intel AVX2-capable CPU, NVIDIA RTX GPU with Vulkan driver, Rust (`msvc` or `gnu`) + C compiler + `glslang`.
- **Linux (upstream)**: Linux with an AVX2-capable CPU, AMD RDNA 2/3/4, Git, [Rustup](https://rustup.rs), a C compiler and glslang, Radicle.

## Install

PengVIn's releases are signed by its maintainer and shared over [Radicle](https://radicle.xyz). The installer and the launcher's updates fetch them from there, so you need Radicle even with a Git clone.

Install Radicle:

```sh
curl -sSf https://radicle.xyz/install | sh
```

In a new terminal, create your Radicle identity and start its node:

```sh
rad auth
rad node start
```

Then install PengVIn. It builds from source, which takes a while, then opens; from then on it is in your application menu.

```sh
PATH="$HOME/.radicle/bin:$PATH" rad node connect --timeout 4s z6MkoD4tKh4U8QKLQi5c91QMrAPJNVKsXEmfXEWHnZN5YenP@hkm0b4ywrts.sn.mynetname.net:8776 || :
PATH="$HOME/.radicle/bin:$PATH" rad clone --seed z6MkoD4tKh4U8QKLQi5c91QMrAPJNVKsXEmfXEWHnZN5YenP --scope followed --timeout 90s --signed-refs-feature-level parent rad:z2K8fticzSEZb5PF9YDFk2GHY3V3b PengVIn &&
  ./PengVIn/install.sh
```

## Credits

- 2SHY
- AnitaNothahit
- Arisechikun
- Boobaloo
- Cadyx
- cbd
- cerealfordinner
- Class
- ClosetPie
- Communist Austin Ayers
- d@wgson
- Dazd
- deadkid14
- Dot
- ę
- eryk (larp)
- Exo
- FLOPPY
- Florens
- Freaknd
- Fufunatorious
- goldfishdev
- Hellbound
- HeroOfOlympus
- Hufflez
- igotinfected
- Keldix
- Kroete
- ligmaballs
- lobomfz
- LOCKhart
- luke was here :)
- Noranumi
- owlw
- P@bc
- post
- Raptorbk45
- Rollins
- sandhu-s
- Semog
- SenNerd
- Smimo
- tav5c
- umceko
- v.v
- Valak
- VC12
- volcie
- zocram

## Extra credits

my beautiful wife