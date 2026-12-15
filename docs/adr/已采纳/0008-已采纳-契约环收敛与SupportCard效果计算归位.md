# ADR-0008: 契约环收敛与 SupportCard 效果计算归位

- **状态**：已采纳
- **日期**：2026-12-15
- **关联**：`crates/umasim/src/game/{traits.rs, support_card.rs}`、`crates/umaai-core/src/{gamedata/event.rs, data/format.rs}`、`crates/umaai/src/{runner.rs, frontend.rs, summary.rs}`、`crates/umaai-core/src/data/{source.rs, manifest.rs}`、`docs/scenario/contracts.md`、deslop-please

## 背景（Context）

引擎 `deslop-please --allow` 2026-12-15 实测剩 4 条：1 module-cycle（`umasim::game` 的 `base / support_card / traits` 互相引用）+ 2 tangle + 1 shallow-module。契约环由两个 2 环共享 `traits` 构成：

- `traits ↔ base`：`ActionEnum::as_base_action` 返回 `base/action.rs` 的 `BaseAction`；`base` 实现 `Game` / `ActionEnum`（`BaseAction` 与 `BasicAction`）。
- `traits ↔ support_card`：`Game` 契约引用 `SupportCard` / `CardTrainingEffect`；`SupportCard::calc_training_effect<G: Game>` 回调 `Game::deck` / `Game::shining_count`。

同日先按推荐修复三项：`data↔gamedata`（`ActionValue` 的 `Display` / `axis_name` 及测试移 `data/format.rs`）、`manifest↔source`（`MANIFEST_NAME` 定义移 `data/source.rs`，`data/manifest.rs` 保留 `pub use`）、`frontend↔runner`（`Summary` 移 `umaai/summary.rs`，`umaai::Summary` 与 `umaai::runner::Summary` 路径保持），deslop 7 → 4。

`SupportCard::calc_training_effect` 的 `G: Game` 只读取 `game.deck()` 与 `game.shining_count(train) > 0`；剧本专属闪彩判定已由 `Game::is_shining_at`（provided，可覆写）提供，不是剧本专属数据。用户 2026-12-15 拍板：`calc_training_effect` 采用零下游改动的方案，备选方案入 ADR 备查。

## 决策（Decision）

1. **`SupportCard::calc_training_effect` 保留签名与行为**：把 `impl SupportCard` 的该方法从 `game/support_card.rs` 移到契约侧 `game/traits.rs`（与 `Game` 定义同模块），方法体逐字不变；`support_card` 不再引用 `Game`，消除 `support_card → traits` 边。调用点（引擎生产 2 处、测试 4 处；剧本仓 matsuri 6 处）零改动。
2. **备选方案备查**（本次不取）：
   - 显式参数化 `calc_training_effect(&self, deck: &[SupportCard], shining: bool)`：把 `Game` 依赖变成纯函数输入，卡计算可脱离 `Game` 单测；代价是公开 API 变更（引擎生产 2 处 + 测试 4 处 + matsuri 6 处适配）与未来新增上下文时扩参；当前需求下不取。若未来卡固有类型需要更多运行时上下文，再评估本方案。
   - `CardTrainingContext` 小 trait（`deck()` / `shining_count()`）+ `impl<G: Game>` blanket：调用签名不变，但多一层抽象与公开类型，收益与决策 1 相同，不取。
3. **`ActionEnum::as_base_action` / `BaseAction`**（另行拍板）：`as_base_action` 目前唯一调用方是 `umasim::trainer::RandomTrainer` 的体力/干劲优先序，且被引擎 L4 基线依赖；直接删除会让参考训练员退化为纯随机或要求每个 `Game` 重复分类逻辑。分类楔子本身保留；待定的是 `BaseAction` 类型归属与是否保留 `impl ActionEnum for BaseAction`（不动 `docs/scenario/contracts.md` 的 `as_base_action` 默认实现红线）。

## 影响（Consequences）

- 行为与基线：纯搬移，零行为变化；引擎 `cargo test --workspace --release`（含 `umaai-tests` 基线）、clippy `-D warnings` 与模板仓守门（fmt / check / clippy / test --release）通过；剧本仓无需适配（matsuri 的 6 处调用仍解析到同名同签名方法）。
- 契约面：`SupportCard::calc_training_effect` 的签名与 `SupportCard` 类型路径不变，`ActionEnum::as_base_action` 默认实现不变；下游零改动。
- 剩余结构债：`umasim::game` module-cycle 收缩为 `traits ↔ base` 2 模块环（`ActionEnum::as_base_action → BaseAction` 与 `base` 实现契约）；tangle 1（data / GLOBAL / validate）与 tangle 2（契约 / 底座互知）、`umaai_cli::render` shallow-module 留待后续拍板。
- **2026-12-15 后续**：`ActionEnum::as_base_action` / `BaseAction` 已按 A2 拍板并落地（见 [ADR-0009](0009-已采纳-BaseAction类型归位与去ActionEnum实现.md)）：类型移 `game/action.rs`、删 `impl ActionEnum for BaseAction`；module-cycle 清零，tangle 2 仍在。
- 复核方式：`deslop-please --allow .deslop-please.allow`（2026-12-15 实测 4 条）；`cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --release`；模板仓同套命令（`--manifest-path templates/umaai-scenario/Cargo.toml --workspace`）。
