# DevPulse `.git` 仓库大对象只读审计报告（2026-12-25）

> **声明**：本次审计全程仅使用只读 Git 命令（`git cat-file`、`git rev-list`、`git log --raw`、`git for-each-ref`、`git count-objects`、`du`），**未改写任何提交历史、未删除任何引用、未修改任何 pack/对象文件**。

---

## 1. 核心结论

1. **主线与公开分支完全干净**：`main`（v1 Go 封存）、`v2-rust` 与 `timonx-public/v2-rust` 中**均不包含任何 `target/` 或 `node_modules/` 构建产物**（`v2-rust` 全部可达 blob 压缩后仅 **2.93 MiB**，`main` 仅 **0.97 MiB**）。
2. **`.git` 膨胀根因 100% 来自 `refs/hermesh/checkpoints/*`**：
   - 全仓共 558 个 `refs/hermesh/*` 引用（跨 219 个会话），其中**仅 2 个会话的自动 checkpoint**（主体为 24 轮 Windows/macOS 打包会话 `s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/1..24`，以及 1 个早期会话 `s_y7uplljv_01maf6gv89x1av1jbhf5n2snkn/1`）将 worktree 内的 `target/x86_64-pc-windows-msvc/release/`、`target/release/build/`、`target/debug/` 与 `apps/desktop/node_modules/` 一并打进了 checkpoint tree。
   - 这些大 blob 原始大小合计超过 **13.3 GiB**，即使经过 zlib/delta 压缩仍占用 **1.52 GiB** 对象空间；在未完成单 pack 整合前（多 pack 冗余 + 自动 `git gc` 临时 pack `tmp_pack_*` 期间），`.git/` 体积一度达到 **2.3 GiB ~ 4.2 GiB**（审计期间背景 `git gc` 整合为单主 pack `pack-f79270e6...pack` 后回落至 **1.41 GiB**）。
3. **结论**：无需对 `main` 或 `v2-rust` 执行任何 `git filter-repo` / 历史重写，也不影响远端 GitHub 仓。若需回收 MacMini 本地约 **1.4 GiB** `.git` 空间，仅需后续在用户确认后清理上述 Hermesh checkpoint refs 并执行一次低线程 `git gc --prune=now` 即可（见第 6 节）。

---

## 2. 仓库体积与对象总览（快照时间：2026-12-25 00:01–00:05 CST）

### 2.1 对象库统计（`git cat-file --batch-all-objects`）

| 对象类型 | 数量 | 原始大小 (raw) | 压缩落盘大小 (disk) |
| :--- | ---: | ---: | ---: |
| `blob` | 11,681 | 13,325.74 MiB | 1,516.01 MiB |
| `tree` | 7,318 | 2.03 MiB | 0.90 MiB |
| `commit` | 867 | 0.21 MiB | 0.13 MiB |
| `tag` | 1 | 0.00 MiB | 0.00 MiB |
| **合计** | **19,867** | **13,327.98 MiB** | **1,517.04 MiB** |

- 可达 blobs：11,406 个（压缩 **1,515.34 MiB**）
- 不可达 blobs：275 个（压缩 **0.67 MiB**）
- 审计初查时 `.git` 实占 **2.3 GiB**（6 个 pack，2.24 GiB）；审计中段因并发会话触发 `git gc --auto` 生成 `tmp_pack_zsLxlg`（726.88 MiB）峰值达 **4.2 GiB**；重打包完成后收敛为 1 个主 pack（`1,407.79 MiB`）+ 2 个小 pack（`< 1 MiB`）。

### 2.2 业务分支可达体积核验

| 分支 / 引用 | 可达 Blob 压缩体积 | 含 `target/` Blob 数量 | 结论 |
| :--- | ---: | ---: | :--- |
| `main` | 0.97 MiB | 0 | 干净 |
| `archive/v1-pds` | 0.97 MiB | 0 | 干净 |
| `v2-rust` | 2.93 MiB | 0 | 干净 |
| `timonx-public/v2-rust` | 2.93 MiB | 0 | 干净 |

---

## 3. 按路径前缀聚合占用（Top 15）

| 路径前缀 | Blob 数量 | 压缩体积 (MiB) | 原始体积 (MiB) | 性质 |
| :--- | ---: | ---: | ---: | :--- |
| `target/x86_64-pc-windows-msvc/release` | 2,436 | **1,306.50** | 12,515.67 | Windows 交叉编译构建产物（误入 checkpoint） |
| `target/release/build` | 1,310 | **130.21** | 478.61 | macOS release 构建产物（误入 checkpoint） |
| `apps`（主体为 `apps/desktop/node_modules/`） | 5,521 | **36.54** | 156.60 | 前端依赖二进制（误入 checkpoint） |
| `target/debug/build` | 454 | **31.63** | 103.27 | debug 构建产物（误入 checkpoint） |
| `target/debug/incremental` | 6 | **7.29** | 16.50 | Cargo 增量缓存（误入 checkpoint） |
| `crates` | 535 | 1.54 | 24.41 | 正常 Rust 源码 |
| `backend` | 391 | 0.37 | 4.10 | 正常 v1 Go 源码 |
| `docs` | 191 | 0.34 | 1.71 | 正常文档 |
| `frontend` | 245 | 0.28 | 3.27 | 正常 v1 前端源码 |
| `<root>` | 70 | 0.15 | 2.92 | 正常根目录文件 |
| `.agents` | 79 | 0.14 | 0.84 | 正常工程笔记/技能 |
| `desktop` | 90 | 0.13 | 1.05 | 正常 v1 桌面源码 |
| `scripts` | 20 | 0.04 | 0.19 | 正常脚本 |
| `presentations` | 9 | 0.03 | 0.34 | 正常汇报稿 |
| `database` | 25 | 0.01 | 0.11 | 正常迁移脚本 |

---

## 4. 大 Blob 清单 Top 30（路径 / 大小 / 引入提交 / 引用）

> 按压缩落盘体积（disk）降序排列；共 236 个 blob 满足 `disk >= 1 MiB` 或 `raw >= 5 MiB`，全部来自 `refs/hermesh/checkpoints/*`。

| # | Blob SHA | 压缩大小 (MiB) | 原始大小 (MiB) | 引入提交 | 提交时间 | 所属引用 | 路径 |
| :-: | :--- | ---: | ---: | :--- | :--- | :--- | :--- |
| 1 | `608e0b010457` | 73.46 | 369.90 | `6f043dc66c` | 2026-12-24 23:52:35 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/24` | `target/x86_64-pc-windows-msvc/release/build/devpulse-desktop/e85a2b97bb0d93b8/out/devpulse_desktop_lib.lib` |
| 2 | `c8c966eba9a0` | 30.90 | 336.50 | `ccbf68e1cd` | 2026-12-24 15:40:00 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/10` | `target/x86_64-pc-windows-msvc/release/build/devpulse-desktop/a149297901c8526e/out/devpulse_desktop_lib.lib` |
| 3 | `7fe1b9fce0c6` | 27.63 | 103.60 | `a55aa7963e` | 2026-12-24 09:47:04 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/1` | `target/x86_64-pc-windows-msvc/release/build/windows/9a80e409ad18ad83/out/libwindows-9a80e409ad18ad83.rlib` |
| 4 | `181a2213837f` | 27.45 | 364.23 | `0a00c3a440` | 2026-12-24 20:57:28 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/16` | `target/x86_64-pc-windows-msvc/release/build/devpulse-desktop/d40b41c56d63d6f6/out/devpulse_desktop_lib.lib` |
| 5 | `b409dc669b27` | 26.89 | 356.80 | `a3ba3b708b` | 2026-12-24 17:03:03 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/12` | `target/x86_64-pc-windows-msvc/release/build/devpulse-desktop/d40b41c56d63d6f6/out/devpulse_desktop_lib.lib` |
| 6 | `2a10a77c0977` | 26.13 | 335.90 | `7b107ec6a7` | 2026-12-24 15:22:13 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/9` | `target/x86_64-pc-windows-msvc/release/build/devpulse-desktop/dddaa5baed6849c0/out/devpulse_desktop_lib.lib` |
| 7 | `6066b525f1b4` | 25.51 | 88.92 | `a55aa7963e` | 2026-12-24 09:47:04 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/1` | `target/x86_64-pc-windows-msvc/release/build/windows/9a80e409ad18ad83/out/libwindows-9a80e409ad18ad83.rmeta` |
| 8 | `da38f03a4f4a` | 22.77 | 161.76 | `6f043dc66c` | 2026-12-24 23:52:35 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/24` | `target/x86_64-pc-windows-msvc/release/build/devpulse-desktop/e85a2b97bb0d93b8/out/libdevpulse_desktop_lib.rlib` |
| 9 | `d0d2ca298f29` | 22.70 | 366.52 | `5a128800af` | 2026-12-24 22:48:03 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/21` | `target/x86_64-pc-windows-msvc/release/build/devpulse-desktop/e85a2b97bb0d93b8/out/devpulse_desktop_lib.lib` |
| 10 | `d183daee86de` | 22.03 | 296.35 | `97eea95ead` | 2026-12-24 10:20:02 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/2` | `target/x86_64-pc-windows-msvc/release/build/devpulse-desktop/74cbb1d0169916b2/out/devpulse_desktop_lib.lib` |
| 11 | `b2182d0005a8` | 21.54 | 358.26 | `d08994bddb` | 2026-12-24 18:46:39 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/15` | `target/x86_64-pc-windows-msvc/release/build/devpulse-desktop/d40b41c56d63d6f6/out/devpulse_desktop_lib.lib` |
| 12 | `bc89c6f2bee6` | 20.64 | 307.81 | `04d7c464a3` | 2026-12-24 14:28:18 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/8` | `target/x86_64-pc-windows-msvc/release/build/devpulse-desktop/74cbb1d0169916b2/out/devpulse_desktop_lib.lib` |
| 13 | `cf81137fd803` | 19.46 | 354.53 | `3da13343dd` | 2026-12-24 16:20:55 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/11` | `target/x86_64-pc-windows-msvc/release/build/devpulse-desktop/d40b41c56d63d6f6/out/devpulse_desktop_lib.lib` |
| 14 | `14f1345754c6` | 18.39 | 154.09 | `a3ba3b708b` | 2026-12-24 17:03:03 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/12` | `target/x86_64-pc-windows-msvc/release/build/devpulse-desktop/d40b41c56d63d6f6/out/libdevpulse_desktop_lib.rlib` |
| 15 | `6a0710fa6953` | 18.19 | 157.56 | `1e756d16f2` | 2026-12-24 22:07:58 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/18` | `target/x86_64-pc-windows-msvc/release/build/devpulse-desktop/d40b41c56d63d6f6/out/libdevpulse_desktop_lib.rlib` |
| 16 | `989fbf911c95` | 17.53 | 147.51 | `ccbf68e1cd` | 2026-12-24 15:40:00 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/10` | `target/x86_64-pc-windows-msvc/release/build/devpulse-desktop/a149297901c8526e/out/libdevpulse_desktop_lib.rlib` |
| 17 | `612df3c03bb7` | 16.77 | 296.44 | `bac38fe92b` | 2026-12-24 12:43:53 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/6` | `target/x86_64-pc-windows-msvc/release/build/devpulse-desktop/74cbb1d0169916b2/out/devpulse_desktop_lib.lib` |
| 18 | `5d3c9a9f45ae` | 16.40 | 146.99 | `7b107ec6a7` | 2026-12-24 15:22:13 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/9` | `target/x86_64-pc-windows-msvc/release/build/devpulse-desktop/dddaa5baed6849c0/out/libdevpulse_desktop_lib.rlib` |
| 19 | `ea0bb6cb2896` | 16.33 | 306.86 | `cd0f215537` | 2026-12-24 13:54:05 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/7` | `target/x86_64-pc-windows-msvc/release/build/devpulse-desktop/74cbb1d0169916b2/out/devpulse_desktop_lib.lib` |
| 20 | `5577961442cf` | 15.77 | 159.51 | `d20d01e203` | 2026-12-24 22:29:58 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/20` | `target/x86_64-pc-windows-msvc/release/build/devpulse-desktop/e85a2b97bb0d93b8/out/libdevpulse_desktop_lib.rlib` |
| 21 | `23d3e63b98ad` | 15.26 | 154.44 | `d08994bddb` | 2026-12-24 18:46:39 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/15` | `target/x86_64-pc-windows-msvc/release/build/devpulse-desktop/d40b41c56d63d6f6/out/libdevpulse_desktop_lib.rlib` |
| 22 | `a8bcad4df3e6` | 15.06 | 128.87 | `04d7c464a3` | 2026-12-24 14:28:18 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/8` | `target/x86_64-pc-windows-msvc/release/build/devpulse-desktop/74cbb1d0169916b2/out/libdevpulse_desktop_lib.rlib` |
| 23 | `f3ca27024947` | 14.92 | 151.90 | `3da13343dd` | 2026-12-24 16:20:55 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/11` | `target/x86_64-pc-windows-msvc/release/build/devpulse-desktop/d40b41c56d63d6f6/out/libdevpulse_desktop_lib.rlib` |
| 24 | `fee408f400e7` | 14.86 | 55.41 | `6f043dc66c` | 2026-12-24 23:52:35 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/24` | `target/x86_64-pc-windows-msvc/release/build/devpulse-runner/7095cb8ed6bcf687/out/libdevpulse_runner-7095cb8ed6bcf687.rlib` |
| 25 | `de0b36e4b69d` | 14.74 | 121.75 | `97eea95ead` | 2026-12-24 10:20:02 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/2` | `target/x86_64-pc-windows-msvc/release/build/devpulse-desktop/74cbb1d0169916b2/out/libdevpulse_desktop_lib.rlib` |
| 26 | `b1b7ee7623e8` | 13.84 | 157.55 | `0a00c3a440` | 2026-12-24 20:57:28 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/16` | `target/x86_64-pc-windows-msvc/release/build/devpulse-desktop/d40b41c56d63d6f6/out/libdevpulse_desktop_lib.rlib` |
| 27 | `417c16f7ad13` | 13.59 | 296.35 | `b039e58cde` | 2026-12-24 11:25:13 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/4` | `target/x86_64-pc-windows-msvc/release/build/devpulse-desktop/74cbb1d0169916b2/out/devpulse_desktop_lib.lib` |
| 28 | `625985550eee` | 13.16 | 48.86 | `a3ba3b708b` | 2026-12-24 17:03:03 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/12` | `target/x86_64-pc-windows-msvc/release/build/devpulse-runner/bb0d649e509bb452/out/libdevpulse_runner-bb0d649e509bb452.rlib` |
| 29 | `88958a281859` | 13.10 | 48.59 | `ccbf68e1cd` | 2026-12-24 15:40:00 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/10` | `target/x86_64-pc-windows-msvc/release/build/devpulse-runner/c0d7b29c3b3ac825/out/libdevpulse_runner-c0d7b29c3b3ac825.rlib` |
| 30 | `c67ea9967123` | 12.53 | 364.21 | `1e756d16f2` | 2026-12-24 22:07:58 | `hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29/18` | `target/x86_64-pc-windows-msvc/release/build/devpulse-desktop/d40b41c56d63d6f6/out/devpulse_desktop_lib.lib` |

### 非 `target/` 最大 Blob Top 5（同样来自 `a55aa7963e` checkpoint）

| Blob SHA | 压缩大小 (MiB) | 原始大小 (MiB) | 引入提交 | 路径 |
| :--- | ---: | ---: | :--- | :--- |
| `8b97ea3a98` | 8.99 | 20.81 | `a55aa7963e` | `apps/desktop/node_modules/.pnpm/@rolldown+binding-darwin-arm64@1.5.1/.../rolldown-binding.darwin-arm64.node` |
| `365b8ff311` | 7.93 | 15.26 | `a55aa7963e` | `apps/desktop/node_modules/.pnpm/@tauri-apps+cli-darwin-arm64@2.13.1/.../cli.darwin-arm64.node` |
| `bf4e43d5ff` | 3.20 | 8.14 | `a55aa7963e` | `apps/desktop/node_modules/.pnpm/lightningcss-darwin-arm64@1.33.0/.../lightningcss.darwin-arm64.node` |
| `3ba0ce46aa` | 1.57 | 8.72 | `a55aa7963e` | `apps/desktop/node_modules/.pnpm/typescript@6.0.3/.../typescript.js` |
| `9a9c0ac10f` | 1.05 | 5.95 | `a55aa7963e` | `apps/desktop/node_modules/.pnpm/typescript@6.0.3/.../_tsc.js` |

---

## 5. 按引入提交汇总（22 个 Checkpoint 提交，均非业务分支）

| 提交 SHA | 时间 | 作者 | 大 Blob 数 | 压缩大小 (MiB) | 原始大小 (MiB) | 所属 Checkpoint 引用 |
| :--- | :--- | :--- | ---: | ---: | ---: | :--- |
| `a55aa7963e` | 2026-12-24 09:47:04 | Hermesh | 87 | 243.61 | 1,279.42 | `.../01majvf1zx0v5tnzg6y4e8xx29/1` |
| `ccbf68e1cd` | 2026-12-24 15:40:00 | Hermesh | 12 | 126.77 | 626.45 | `.../01majvf1zx0v5tnzg6y4e8xx29/10` |
| `6f043dc66c` | 2026-12-24 23:52:35 | Hermesh | 8 | 125.38 | 640.19 | `.../01majvf1zx0v5tnzg6y4e8xx29/24` |
| `3da13343dd` | 2026-12-24 16:20:55 | Hermesh | 28 | 121.25 | 822.74 | `.../01majvf1zx0v5tnzg6y4e8xx29/11` |
| `a3ba3b708b` | 2026-12-24 17:03:03 | Hermesh | 5 | 112.01 | 586.55 | `.../01majvf1zx0v5tnzg6y4e8xx29/12` |
| `7b107ec6a7` | 2026-12-24 15:22:13 | Hermesh | 11 | 69.13 | 597.37 | `.../01majvf1zx0v5tnzg6y4e8xx29/9` |
| `0a00c3a440` | 2026-12-24 20:57:28 | Hermesh | 8 | 63.19 | 626.40 | `.../01majvf1zx0v5tnzg6y4e8xx29/16` |
| `04d7c464a3` | 2026-12-24 14:28:18 | Hermesh | 6 | 49.72 | 503.32 | `.../01majvf1zx0v5tnzg6y4e8xx29/8` |
| `cd0f215537` | 2026-12-24 13:54:05 | Hermesh | 8 | 41.76 | 510.72 | `.../01majvf1zx0v5tnzg6y4e8xx29/7` |
| `bac38fe92b` | 2026-12-24 12:43:53 | Hermesh | 5 | 39.43 | 472.28 | `.../01majvf1zx0v5tnzg6y4e8xx29/6` |
| `97eea95ead` | 2026-12-24 10:20:02 | Hermesh | 3 | 38.59 | 432.62 | `.../01majvf1zx0v5tnzg6y4e8xx29/2` |
| `d08994bddb` | 2026-12-24 18:46:39 | Hermesh | 3 | 38.32 | 530.22 | `.../01majvf1zx0v5tnzg6y4e8xx29/15` |
| `d20d01e203` | 2026-12-24 22:29:58 | Hermesh | 8 | 38.22 | 631.34 | `.../01majvf1zx0v5tnzg6y4e8xx29/20` |
| `1e756d16f2` | 2026-12-24 22:07:58 | Hermesh | 4 | 34.28 | 550.94 | `.../01majvf1zx0v5tnzg6y4e8xx29/18` |
| `8871cdc99e` | 2026-12-24 18:03:06 | Hermesh | 5 | 30.26 | 590.16 | `.../01majvf1zx0v5tnzg6y4e8xx29/13` |
| `5a128800af` | 2026-12-24 22:48:03 | Hermesh | 3 | 26.04 | 543.91 | `.../01majvf1zx0v5tnzg6y4e8xx29/21` |
| `b039e58cde` | 2026-12-24 11:25:13 | Hermesh | 3 | 23.80 | 432.62 | `.../01majvf1zx0v5tnzg6y4e8xx29/4` |
| `4c9eb71dab` | 2026-12-22 23:50:06 | Hermesh | 13 | 20.77 | 57.37 | `.../01maf6gv89x1av1jbhf5n2snkn/1` |
| `18e7dd6e25` | 2026-12-24 18:09:43 | Hermesh | 5 | 17.42 | 590.21 | `.../01majvf1zx0v5tnzg6y4e8xx29/14` |
| `8b013168d0` | 2026-12-24 12:18:57 | Hermesh | 5 | 12.92 | 472.27 | `.../01majvf1zx0v5tnzg6y4e8xx29/5` |
| `bde6e92eb6` | 2026-12-24 22:15:04 | Hermesh | 3 | 7.07 | 539.44 | `.../01majvf1zx0v5tnzg6y4e8xx29/19` |
| `0d9f58f43d` | 2026-12-24 10:43:48 | Hermesh | 3 | 4.87 | 432.62 | `.../01majvf1zx0v5tnzg6y4e8xx29/3` |

---

## 6. 后续处置建议（仅供用户拍板后执行，本次未执行）

1. **治本（防止再膨胀）**：
   - 将 Windows 交叉编译与常规构建迁至 `ai-sandbox` / GitHub Actions（已配置 `.github/workflows/release.yml` 与 `scripts/sandbox-ci.sh`），避免在 Hermesh 会话 worktree 内留存数百 MB 的 `target/` 供 checkpoint 快照捕获。
   - 若确需在 MacMini 本地打包，打包结束后立刻执行 `rm -rf target`，或在打包命令前指定独立仓外 `CARGO_TARGET_DIR=/tmp/devpulse-release-target`（避免落在 worktree 内被 checkpoint 扫描）。
2. **治标（回收当前 ~1.4 GiB 空间，不改业务历史）**：
   - 确认不再需要回滚历史发布会话 `s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29` 与 `s_y7uplljv_01maf6gv89x1av1jbhf5n2snkn` 的 checkpoint 后，可在主仓无并发会话时执行：
     ```bash
     # 1) 仅预览待删除的 checkpoint 引用（只读）
     git for-each-ref --format='%(refname)' \
       refs/hermesh/checkpoints/s_y7uplljv_01majvf1zx0v5tnzg6y4e8xx29 \
       refs/hermesh/checkpoints/s_y7uplljv_01maf6gv89x1av1jbhf5n2snkn

     # 2) 用户确认后删除上述本地 checkpoint 引用并回收孤立对象（不影响 main / v2-rust）
     # git for-each-ref --format='delete %(refname)' ... | git update-ref --stdin
     # git -c pack.threads=4 gc --prune=now
     ```
   - 预期回收后 `.git` 总体积可从 ~1.4 GiB 降至 **< 15 MiB**。
