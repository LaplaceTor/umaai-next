# 测试一览（<剧本名>）

> 分工：单元（内联，私有细节 / 纯函数，`assert`）/ 机制集成（`tests/`，打印 + `Result`）/
> 冒烟（`cli/tests/`）/ 基线（`baselines/`，自动判定）。
> 测试 cwd 在各 crate 目录；路径统一经 `<剧本>_core::testing` 取仓根。

## 1. 分 crate

> 下表是**真实剧本仓补齐 `<剧本>-tests` crate 后的目标形态**；模板本身不带基线设施（`scenario-sim` 只留骨架），照抄表格前先建 `tests/`。

| crate | 测试面 | 现状 |
|---|---|---|
| `<剧本>-core` | 内联单测 + `tests/mechanics.rs`（机制集成） | `<已有 / 待补>` |
| `<剧本>-sim` | `tests/baseline.rs`（固定种子基线） | `<待补>` |
| `<剧本>-cli` | `tests/smoke.rs`（一局冒烟 + 可复现） | `<待补>` |
| `<剧本>-ai` / `<剧本>-tools` | 骨架，暂无 | — |

## 2. 单元测试（内联）

| 文件 | 用例 | 守门内容 |
|---|---|---|
| `core/src/data.rs` | `<用例>` | `<数据 / 校验>` |
| `core/src/config.rs` | `<用例>` | `<默认层 / 覆盖层 / 未知键>` |
| `core/src/game/stage.rs` | `<用例>` | `<阶段号稳定>` |

## 3. 机制集成（`core/tests/mechanics.rs`）

> 每条机制至少一个用例；机制未确认前不写「按猜测实现」的测试。

| 用例 | 守门内容 | 对应机制文档 |
|---|---|---|
| `<机制>` | `<公式 / 边界 / 顺序>` | `<§>` |

## 4. 冒烟与基线

| 项 | 内容 | 判定 |
|---|---|---|
| 冒烟 | 固定种子跑满回合、两次逐位一致 | `Result` / 非零退出 |
| 基线 | 一基线一 JSON（`input` 自持、`expect` 逐项容差、`meta` 不含路径） | 自动比对，失败返回 `Err` |

- 重录命令（补齐 `<剧本>-tests` crate 后）：`UPDATE_BASELINES=1 cargo test -p <scenario>-tests --test baseline --release`
- 数值占位替换后必须重录，并在 [`changelog.md`](changelog.md) 记影响面。
