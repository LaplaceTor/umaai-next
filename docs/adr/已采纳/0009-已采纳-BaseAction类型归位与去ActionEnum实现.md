# ADR-0009: BaseAction 类型归位与去 ActionEnum 实现（契约环 A2）

- **状态**：已采纳
- **日期**：2026-12-15
- **关联**：`crates/umasim/src/game/{action.rs, traits.rs, base/action.rs, base/basic.rs}`、`docs/scenario/contracts.md`、[ADR-0008](0008-已采纳-契约环收敛与SupportCard效果计算归位.md)、deslop-please

## 背景（Context）

ADR-0008 用零下游改动方案消除 `support_card → traits` 后，`umasim::game` 的 module-cycle 收缩为 `traits ↔ base`：`ActionEnum::as_base_action` 返回 `base/action.rs` 的 `BaseAction` 类型，`base` 又实现 `Game` / `ActionEnum`。

`as_base_action` 仍被 `umasim::trainer::RandomTrainer` 的唯一优先序逻辑使用（体力低找 Sleep、干劲低找出游、否则找 Train），`umaai-tests` 的 L4 基线是 `BasicGame + RandomTrainer` 跑出的；删除分类楔子会导致参考训练员行为变化（基线重录）或要求每个 `Game` 重复分类逻辑，因此保留楔子本身。用户 2026-12-15 选择 A2：类型归位并去掉 `BaseAction` 对 `ActionEnum` 的实现。

## 决策（Decision）

1. **`BaseAction` 类型移到契约侧叶子模块**：`game/action.rs` 只定义枚举（含 `Display` / `Serialize` / `Deserialize` 等纯数据 impl）；`game/base/action.rs` 只留对 `BaseGame` 的 `do_*` 变换与 `apply_to_base`。`umasim::game::BaseAction` 与 `umasim::game::base::BaseAction` 路径经 re-export 保持不变。
2. **删除 `impl ActionEnum for BaseAction`**：原 `apply` 的 match 移为 inherent `BaseAction::apply_to_base(&mut BaseGame, rng)`；`BasicAction::apply` 对非 Train 动作调 `apply_to_base`，`BasicAction::as_base_action` 改为 `Some(self.0.clone())`。`ActionEnum::as_base_action` 默认实现保留（`docs/scenario/contracts.md` 红线）。
3. **`BaseAction` 只作底座动作原语**，不再实现动作契约；所有可作为 `Game::Action` 的类型仍通过自己的 `Action` / `BasicAction` 实现 `ActionEnum`。
4. **未选的备选**：A1 仅移类型、保留 `impl ActionEnum for BaseAction`（零 API 破坏但 tangle 2 不清）；B 新增契约内分类枚举 `ActionKind` 或改 `as_base_action` 返回类型（彻底移除契约对 `BaseAction` 的引用，但需改 contracts.md 红线、matsuri 覆写与 RandomTrainer）；C 删楔子并让 RandomTrainer 纯随机（行为变化，需重录引擎 L4 基线）。

## 影响（Consequences）

- **行为与基线**：无变化（`BasicAction` 仍走同一组 `do_*`；RandomTrainer 与剧本的 `as_base_action` 结果不变）；引擎 `cargo test --workspace --release`（含 L4 基线）、模板守门（fmt / check / clippy / test --release）与剧本仓（matsuri）测试均通过；matsuri 无需适配。
- **公开 API**：`BaseAction` 不再实现 `ActionEnum`，`BaseAction::apply` 被 inherent `apply_to_base` 取代（引擎内唯一调用点 `BasicAction::apply` 已适配）；已核查 matsuri 只用 `BaseAction::do_*` 与覆写 `ActionEnum::as_base_action`，模板不用 `BaseAction`。
- **deslop**：module-cycle 清零（7 → 3：剩 2 tangle + 1 shallow-module）。tangle 2（6 things / 5 modules）仍在：剩余边包括 `ActionEnum→BaseAction`（as_base_action 返回类型）、`BaseAction→BaseGame`（do_* 变换）、`BaseGame→Game`（impl）、`Game↔Trainer` 契约互指、`Game→ActionEnum`、`Game→SupportCard` 与 `SupportCard→Game`（calc_training_effect 泛型方法）；要再消需显式参数化 `calc_training_effect`（去掉 `SupportCard→Game`）与处理 `Game↔Trainer` 等契约互指，属另案。tangle 1（data / GLOBAL / validate）与 `umaai_cli::render` shallow-module 保留。
- **复核方式**：`deslop-please --allow .deslop-please.allow`（2026-12-15 实测 3 条）；`cargo fmt --all --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --release`；模板仓同套命令（`--manifest-path templates/umaai-scenario/Cargo.toml --workspace`）；matsuri `cargo test --workspace --offline` 与 `bench baseline`。
