# PengVIn Windows 10 x64 启动测试

本版用于 Windows 10 22H2、x86-64-v3 处理器和支持 Vulkan 的独立显卡。重点验证 Ryzen 7 7800X3D 配合 Radeon RX 6950 XT 的启动流程。实际进入游戏和稳定运行仍需在目标电脑验证。没有改动 HDR、RR 和游戏文件。

## 直接启动

1. 解压整个测试包。把 `PengVIn-Win10` 文件夹放在游戏目录下，或者直接把自己的 `game_scarlett_master.exe` 拖到 `pengvin.exe` 图标上。
2. 双击 `pengvin.exe` 时，程序依次查找同目录、上一级目录和 `C:\PA`。如果游戏放在其他位置，请使用拖放。建议单独保留本程序的文件夹。
3. 窗口会显示启动输出。首次使用跳过集中预编译，按需编译仍可能停顿。程序采用本机 Vulkan 驱动，不执行 Linux 驱动安装。配置文件位于 `%APPDATA%\PengVIn\config.toml`，默认使用顶层配置，启动参数不写回预编译选项。

游戏目录需要有 `game_scarlett_master.exe`、`shaders.rpf`、`msvcp140.dll`、`vcruntime140.dll`、`vcruntime140_1.dll`、`libHttpClient.GDK.dll` 和 `Bink2Scarlett.dll`，以及游戏所需的其余数据。这些文件由用户自行提供。

## 无需游戏的自检

双击 `Check-Windows.cmd`。测试依次检查子进程参数和管道、低地址内存读写、Vulkan 设备、Win32 窗口及 SDR 画面提交、D3D12X 后端。第 4 步应短暂显示红绿蓝三色。单有 Vulkan 1.3 不保证驱动具备后端需要的全部扩展。自检通过也不能代替游戏实测。

启动和自检日志均在 `%LOCALAPPDATA%\PengVIn\launch`。异常退出时请保留该目录中最新的启动日志和 `WinCheck-*.log`，并记录是否看到三色窗口和游戏首帧。

## 命令行

在程序目录打开 PowerShell。最后一条命令的路径请按实际目录调整。

```powershell
.\pengvin.exe win-check --cpu-only
.\pengvin.exe win-check
.\pengvin.exe run --profile default --precompile off --game "C:\PA"
```

## 从本分支构建

使用仓库固定版本的 Rust、MinGW-w64 和带有 `glslangValidator` 的 glslang。确保编译器和 glslangValidator 在 PATH 中。项目会自动从源文件生成嵌入的着色器。单独构建命令行版本可使用下列命令。

```powershell
rustup target add x86_64-pc-windows-gnu
.\build-windows.ps1 -Gnu
```

构建输出位于 `target\x86_64-pc-windows-gnu\release`。将 `Check-Windows.cmd` 放在生成的 EXE 旁即可使用。
