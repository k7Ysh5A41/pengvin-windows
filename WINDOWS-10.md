# PengVIn Windows 10 x64 启动测试

本版用于 Windows 10 22H2、x86-64-v3 处理器和支持 Vulkan 的独立显卡。重点验证 Ryzen 7 7800X3D 配合 Radeon RX 6950 XT 的启动流程。实际进入游戏和稳定运行仍需在目标电脑验证。没有改动 HDR、RR 和游戏文件。

## 直接启动

1. 解压到一个可写的文件夹。升级时将新包中的同名程序和脚本覆盖到原目录，保留现有的本地数据。
2. 双击 `pengvin.exe` 即可。程序按顺序在自身目录、`game` 子目录、上一级目录查找 `game_scarlett_master.exe`。拖放游戏文件或目录仍可指定游戏位置，优先于自动查找。存档、配置、缓存和日志仍在程序目录内。
3. 双击启动默认使用 `--precompile all`，先从游戏目录中的 `shaders.rpf` 和本机首次使用记录预编译可还原的图形、计算管线。首次编译可能需要数小时，控制台的 `shaders:` 行显示进度。可用内存充足时，7800X3D 可用 16 个逻辑处理器并行编译。可用内存不足或驱动限制并发时会自动减速。以后启动会复用有效缓存，请保留 `cache`。
   Windows 上的 AMD 显卡使用索引描述符时，全量预编译会按需启动最多 16 个后台 `pengvin.exe`，各自调用 Vulkan 编译未缓存的着色器。主编译进程核对显卡、二进制版本和布局，成功导入后才写入缓存。辅助进程不可用或返回的二进制被拒绝时，对应线程会在主编译进程内重试。辅助进程在预编译阶段结束时退出。

   每隔约 5 秒，控制台会输出 `Windows shaders`。`pid` 是主编译进程号，`CPU` 是它与全部辅助进程合计占逻辑处理器总时间的比例。`helpers` 是当前辅助进程数，`imported` 是已成功导入的辅助编译结果数，`fallbacks` 是回到本进程编译的线程数。`jobs/s` 包含缓存命中。`translating`、`driver`、`binary` 和 `waiting_for_stage` 分别是采样时正在翻译、等待编译结果、恢复二进制、等待共享着色器的线程数。`held` 是当前复用的对象数。

4. 每次启动会在进入游戏前分批预热完整列表中的 Vulkan 着色器对象。`Windows pipeline warm-up complete` 记录成功恢复、跳过和仍驻留的数量。预热不设常驻对象数量上限，只有系统报告可用物理内存低于 3 GiB 时才按内存余量回收一部分。缺失或被驱动拒绝的二进制、被释放的对象及运行时才出现的变体，仍可能在游戏中加载或编译。预编译进程报告失败时会停止启动，请保留日志。
5. 看到左下角的 `Enter / Pad A    Play` 后，点一下游戏窗口，再按回车或手柄 A 进入游戏。此时程序在等待确认。游戏创建的顶层 `Americas` 窗口与 PengVIn 共用显示窗口。单独的控制台用于记录日志，关闭它会中止运行。`F6` 用于性能测试。

进入游戏后，`Windows plane sample` 会分几次记录场景层、界面层和离屏合成图的亮度统计，排查有声音但黑屏的问题。`lit` 为 96×54 取样中任一 RGB 通道超过 8 的像素数，未包含 F3 浮层。程序不保存取样图像。

## 便携目录

程序以 `pengvin.exe` 所在目录为根。快捷方式的起始位置、命令行工作目录和游戏所在盘符都不改变数据位置。下面各项在需要时创建。

| 相对路径 | 内容 |
| --- | --- |
| `config.toml` | 主配置 |
| `saves`、`profiles` | 存档、菜单设置、独立配置档 |
| `cache`、`temp` | 着色器和进程临时文件 |
| `logs`、`logs\launch` | 游戏记录、启动和自检日志 |
| `state` | 运行锁、成就和游玩时间 |
| `mods`、`deps`、`photos` | 模组、组件和照片 |

新版不会自动读取、移动或删除旧版 AppData 数据。需要沿用时，退出程序后把旧版 `%APPDATA%\PengVIn` 中的 `saves`、`profiles`、`mods`、`deps` 和 `config.toml` 按需复制到程序目录，先备份同名数据。旧版 `%LOCALAPPDATA%\PengVIn` 中的成就文件和 `playtime.json` 可复制到 `state`。缓存可以重建。

配置中的 `paths.saves`、`paths.cache`、`paths.logs`、`paths.deps` 和 `title.mods` 支持程序目录内的自定义子目录。指向外部的旧路径会使用本地默认值。Windows 和显卡驱动自行管理的系统文件不受程序控制。

## 无需游戏的自检

双击 `Check-Windows.cmd`。测试依次检查子进程参数和管道、低地址内存读写、PE 映像权限与 23 个 Winsock 导入、Vulkan 设备及显存地址映射、Win32 窗口及 SDR 画面提交、D3D12X 后端与 GPU 写入、复制和读回。第 4 步应短暂显示红绿蓝三色。单有 Vulkan 1.3 不保证驱动具备后端需要的全部扩展。自检通过也不能代替游戏实测。

驱动限制单个缓冲区为 2 GiB 时，程序用 64 个稀疏缓冲区覆盖 128 GiB 虚拟地址，不会预先占满这些显存。程序优先使用连续地址。驱动分配的地址有空隙且无法拼出连续区间时，程序将每个缓冲区的实际起始地址写入分段表。游戏内地址仍然连续，跨段复制按边界拆分。分段模式使用独立的着色器缓存键，并通过翻译后的着色器遍历游戏的光线追踪结构。

- 第 1 步先检查挂起创建的线程能按计数恢复、多对象等待在超时时能保留信号。随后模拟游戏的线程命名通知（`0x406d1388`），检查异常参数传递、处理后继续执行和调用栈采集。自检还会把一个有原生展开信息的函数临时标为游戏代码，验证 Windows 原生回溯能识别该帧、正确计算偏移，并在取消标记后排除该帧。最后用两个线程验证游戏的静态 TLS（线程本地存储）。游戏主程序使用独立表的第 0 项，Windows 自己的静态 TLS 表保持不变。此检查在自检子进程中运行。
- 自检会用临时文件验证游戏目录查找顺序，并检查 BCrypt 随机数提供程序的打开、调用与关闭以及系统默认随机数接口。
- 第 2 步用两个 2 MiB 的映射视图验证同一段 64 KiB 内存的双向读写、解除映射和恢复。程序使用与 Vulkan 提交相同的批量写入跟踪接口，检查首次上传、跨视图写入、重新跟踪及同地址重映射。同时检查短代码的页权限、4 MiB 预留区中 3 MiB 和 4 MiB 的分段映射、失败回滚和后备提交。仅运行 CPU 自检也会执行这些检查。
- 第 3 步记录驱动限制、缓冲区数量、地址空隙数 `gaps` 和映射模式 `mode`。看到 `Segmented` 表示已启用分段表。每段首尾地址以及从段尾到下一段的换算都必须通过检查。
- 第 4 步的 `[4a]` 到 `[4d]` 依次记录窗口和游戏内存初始化、测试图上传、显示表面创建、逐帧提交与资源释放。异常退出时请保留完整日志。
- 第 5 步的 `GPU fill / update / copy / readback OK` 只表示普通缓冲区传输通过。分段模式还会在每个边界两侧各绑定一页，跨边界填充和更新数据，分别用复制命令和间接调度的计算着色器读回。计算着色器使用游戏实际绑定的全局参数和地址表。64 段时应看到 `indirect shader readback OK (63 boundaries)`，并确认最终退出码为 0。单缓冲区模式没有分段边界。
- 自检不会加载游戏或写入存档。通过后仍需验证实际游戏的绘制、首帧和进入世界。

日志中的 `d3d12x` 是游戏使用的图形接口。看到 `d3d12x Vulkan 1.4 backend attached` 表示主机通过 Vulkan 渲染。启动后第 15 至 60 秒，若还未出现 `Play`，即使画面持续刷新，日志也会每 5 秒记录一次 `Windows loading`。其中 `frames` 是游戏帧计数，`presents` 是完成的显示提交次数，`feed` 是当前上传阶段，`planned_pages`、`copies` 和 `ring_waits` 分别是累计计划页数、上传批次和暂存空间等待次数。若 `requests` 长时间不变，可对照 `queued` 和 `running`（排队和执行中的读取）、`pending_polls`（查询到尚未完成的次数）、`main_cpu_ms`（主线程累计 CPU 毫秒数）和 `Windows wait`（长时间等待的对象）。启动 15 秒后若仍是第 0 帧，程序会记录一次 `Windows startup` 和持续至少 1 秒的对象等待信息。`resumed` 表示已解除初始挂起的线程数，`parked` 是仍在等待启动的线程数。程序会继续运行。控制台会省略周期性纹理统计和虚拟手柄配对重试，启动日志保留原文。

游戏日志中 `PresentX` 的 `write_faults` 统计 Windows 为跟踪 CPU 写入而处理的页面写入次数。

启动和自检日志均在 `.\logs\launch`。若游戏通过兼容层的退出接口异常结束，或 Windows C 运行库发出 `SIGABRT`，`Windows title exit` 会记录调用的接口、线程和可用的调用栈地址。游戏启动时，`Windows: graphics memory mapped` 表示一块大容量图形内存已完成映射。若出现 `Windows exception (first chance)`，请结合本次运行的退出码判断，Windows 仍有机会处理这类异常。下一行的 `module` 显示出错的模块和偏移。`stack code candidates` 只列出栈中可能的代码地址，无法据此确定完整调用顺序。异常退出时请保留该目录中最新的启动日志和 `WinCheck-*.log`，并记录是否看到三色窗口和游戏首帧。

## 命令行

在程序目录打开 PowerShell。最后一条命令的路径请按实际目录调整。

```powershell
.\pengvin.exe win-check --cpu-only
.\pengvin.exe win-check
.\pengvin.exe run --profile default --precompile all --game "C:\PA"
```

## 从本分支构建

使用仓库固定版本的 Rust、MinGW-w64 和带有 `glslangValidator` 的 glslang。确保编译器和 glslangValidator 在 PATH 中。项目会自动从源文件生成嵌入的着色器。单独构建命令行版本可使用下列命令。

```powershell
rustup target add x86_64-pc-windows-gnu
.\build-windows.ps1 -Gnu
```

构建输出位于 `target\x86_64-pc-windows-gnu\release`。将 `Check-Windows.cmd` 放在生成的 EXE 旁即可使用。
