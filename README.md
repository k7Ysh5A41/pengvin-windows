# PengVIn Windows 10 x64 · RDNA2 光追阴影着色器测试版

[下载 Windows x64 测试包](https://raw.githubusercontent.com/k7Ysh5A41/pengvin-windows/refs/heads/downloads/PengVIn-Win10-x64.zip) · [源码补丁](https://raw.githubusercontent.com/k7Ysh5A41/pengvin-windows/refs/heads/downloads/PengVIn-Win10.patch) · [GitHub 预发布页](https://github.com/k7Ysh5A41/pengvin-windows/releases/tag/win10-shadow-test-42aca1b7)

针对约 70% 处反复触发访问冲突的光追阴影着色器 `Cs-c62f8300`。在 RX 6950 XT 使用的分段寻址路径上，改用跨分支的寄存器分析和控制流优化。由 SPIRV-Tools 重新编号并验证，避免再次改写已优化的寄存器。仍独占编译额度并由独立进程提交给 AMD 驱动。

保留全量预编译、可还原的管线预热与其他着色器的缓存键。本版不会关闭光追，也不会修改驱动超时设置。

## 更新和测试

1. 如果旧版仍在推进，可以让剩余任务跑完再更新。确认旧版已退出，将 ZIP 完整解压到原来的 `PengVIn-Win10` 目录，合并 `deps`，保留存档、配置及缓存。
2. 双击 `Start-Faster.cmd`，只运行一个实例。游戏主程序可留在上一级目录。
3. 日志中出现 `Windows AMD shadow Cs-c62f8300 imported` 表示这次已新编译并成功导入该着色器。后续缓存命中时不再打印。仅看到 `validated` 或进度超过 70% 仍不能确认导入。
4. 若看到 `deferred=1`，请让其余任务继续运行并保留日志。这轮不会把暂缓的任务记为成功或启动游戏。若驱动重置或程序异常退出，请停止重试并保留日志。

已通过 108 项本地测试和 [Windows CPU 自检](https://github.com/k7Ysh5A41/pengvin-windows/actions/runs/50660515387)。实际游戏着色器在 RX 6950 XT 上的编译与运行仍需实测。

随包附带来自 MSYS2 的 Khronos SPIRV-Tools 1.4.370.0 及运行库，许可文件位于 `deps/spirv-tools/licenses`。

ZIP SHA-256
```
a443d1b5e150ed506e68bbeeba754e2fec9bdf635f7743d37a28a6f90bc4a625
```

[完整源码 42aca1b7](https://github.com/k7Ysh5A41/pengvin-windows/tree/win10-shadow-test-42aca1b7) · 补丁基于 [main 的 520c0287](https://github.com/k7Ysh5A41/pengvin-windows/commit/520c0287894d5cb234418a2085382f64c6b719eb)。
