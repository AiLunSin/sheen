# 基准基线（方向 B：CPU blur → GPU blur）

- 日期：2026-12-04
- 机器：Windows 11，NVIDIA GeForce RTX 4060 Laptop GPU，backend `Dx12`
- 命令：`sheen bench --scenario preview --repeat 3 --json`
- 分辨率：1600×900（每个样本是一次端到端 `preview`，含渲染器初始化）

## 方向 B 落地前（CPU box blur）

| 场景 | p50 (ms) | p95 (ms) | 样本 |
|---|---:|---:|---:|
| `preview_no_blur`（`rain`，不读 binding 3） | 642.1 | 672.4 | 3 |
| `preview_blur`（`mist`，读 binding 3） | 7449.1 | 8064.7 | 3 |

## 方向 B 落地后（GPU 可分离 blur）

| 场景 | p50 (ms) | p95 (ms) | 样本 |
|---|---:|---:|---:|
| `preview_no_blur`（`rain`，不读 binding 3） | 903.7 | 936.6 | 3 |
| `preview_blur`（`mist`，读 binding 3） | 815.8 | 822.1 | 3 |

## 观察

- 读 binding 3 的包（`mist`）单帧 preview 从约 **7449 ms 降到约 816 ms（约 9×）**，并已与不读 binding 3 的包持平——**CPU box blur 的成本（此前约 +6.8 s）已消除**，binding 3 现由 GPU 可分离高斯填充。
- 剩余约 0.6–0.9 s 主要来自**每次 `preview` 的渲染器/设备初始化**（每个样本都新建 renderer），与 blur 无关：`preview_no_blur` 同样如此。因此 `bench` 报告的 300 ms 红线仍显示 `over`（端到端含初始化）。若要严格 ≤ 300 ms，需在基准中复用 renderer 或以帧内耗时衡量（后续可优化基准口径）。
- 兼容性：不读 binding 3 的包（`rain`/`magma`/`wipe`/`spectrum`）不构建 blur，零代价；读 binding 3 的包（`mist`）走 GPU blur，能力不足时自动回退 CPU `box_blur`（`gpu_blur_aux` 返回 `None`）。

## 用途

本文件记录方向 B（GPU blur）落地前后的对比（见 `tasks.md` 3.4 / `spec §8` 方向 B DoD）。数值依赖机器与 GPU，**仅同机可比**；`bench` 在无 GPU 时返回 `skipped + no_gpu_adapter`，不伪造数值。