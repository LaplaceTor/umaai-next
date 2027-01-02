# 架构概览（ARCHITECTURE）

本仓是 `<剧本名>` 的 Rust 六 crate workspace 模板，按 `path` 或 `git` 依赖引用引擎稳定面（`umaai-core` / `umasim` / `umaai`）。领域术语见 [GLOSSARY.md](GLOSSARY.md)，机制公式与落点见 [docs/mechanism.md](docs/mechanism.md)。

## 1. Crate 拓扑与依赖边界

```text
scenario-cli      ──▶ scenario-ai ──┐
scenario-tools    ──▶ scenario-sim ─┼─▶ scenario-core ──▶ 引擎 crate (umaai-core / umasim / umaai)
scenario-launcher ──────────────────┴─▶ 引擎 umaai-launcher（发布组件）
```

- **单向依赖，禁止反向依赖**：`scenario-core` 不得依赖任何业务 crate；`scenario-sim`（离线模拟）与 `scenario-ai`（在线决策）互不依赖且不得依赖 `scenario-cli`；`scenario-launcher` 只依赖引擎 `umaai-launcher`，不被任何业务 crate 依赖。
- **不碰引擎仓**：接入与维护剧本时引擎仓 `git diff` 应为空；确需新能力时回引擎按「带默认实现、非破坏」加钩子（准入判据：**跨剧本复用**且与具体剧本、算法无关）。
- **按需加依赖**：重依赖各归其位（终端依赖只在 `scenario-cli`），对应业务真正用上之前不向 `Cargo.toml` 提前引入依赖或 feature。

## 2. 核心数据流

- **离线模拟**：`data/`（`ScenarioData` + `ScenarioConfig`）→ `ScenarioGame`（`Stage` 阶段机驱动）→ `ScenarioView` 只读快照 → `ScenarioTrainer` 决策 → `scenario-sim`（基线裁判 / 批量跑局）/ `scenario-cli`（终端运行与 `manual` 核对面板）/ `scenario-tools`（测卡 / 复盘）。
- **在线决策**：帧解析（引擎 `parse_base_status`）→ 局面还原（`ScenarioGame::from_frame`：通用段复用引擎 `to_base_game`，**剧本专属阶段 / 人头 / 检查点由剧本补**）→ 决策（`scenario-ai::decide_frame`，真实剧本替换为手写 / 搜索训练员）→ `protocol::output` 信封。`scenario-cli` 的 `online` 给终端示例循环、`search` 演示 `FlatSearch`（默认 Race）；Web / Android 宿主自建帧循环。

## 3. 各 Crate 与关键落点

### `crates/scenario-core`（宿主稳定面：剧本机制、训练员与核心装配）

- **入口与配置**：`lib.rs`（仅模块声明、常量与重导出，**不含实现**）、`data.rs`（剧本资产 schema / 校验）、`config.rs`（剧本配置段，覆盖层语义）、`testing.rs`（仓根与数据根定位件）。
- **局面与阶段（`src/game/`）**：
  - `mod.rs`：局面 `ScenarioGame`（字段 / `Deref` / 建局 / 快照 `ScenarioView`）+ 装配 `build_game`。
  - `stage.rs`：阶段机 `Stage`（含显式赋号的 `StageId` 投影）。
  - `action.rs`：`Action` + `Display` + `ActionEnum` + 动作结算入口。
  - `restore.rs`：帧 → 局面的在线还原（模板只接引擎通用段，剧本专属阶段 / 人头 / 检查点在此补）。
  - `traits.rs`：引擎契约 `impl`（`Game` / `TrainingValueSource` / `FlatSearchGame`）。
- **搜索接入**：`search.rs`（`FlatSearch` + 默认 `Race` 的最小示例，返回候选统计）。
- **训练员**：`trainer.rs`（样例训练员 `ScenarioTrainer`，真实剧本替换为手写 / 搜索训练员）。

### `crates/scenario-sim`（离线模拟 lib，骨架）

- 负责跑一局、批量跑局、固定种子基线裁判与测卡测量函数；只出 lib，终端入口由 `scenario-cli` 承载。

### `crates/scenario-ai`（在线决策 lib，最小接线）

- `lib.rs`：`decide_frame` 串起「帧 → `from_frame` 还原 → 样例训练员决策 → 10 字段信封」；`decision_example` 只演示信封形状；`luck_snapshot_example` 用 `umasim::luck` 推进一次决策点；`final_example` 解析 `protocol::final_score` 终局帧并产终局行。帧通道与帧循环归宿主，本 crate 不打印。

### `crates/scenario-cli`（终端入口，bin `scenario`）

- `main.rs`：命令行入口（切换 `scenario` / `random` / `manual` 训练员、`--version`、`online --root <目录>`、`search [--seed <n>]`）与静态 `DATA_ROOT` 注入；`online` 优先按真机目录监听（`<root>/.portable/PluginData/SendGameStatusPlugin` 存在），否则按回放目录读帧；回合帧还原后决策、终局帧解析后输出；`search` 在训练决策点跑一次 `FlatSearch` 示例。
- `manual.rs`：无颜色手动训练员（人工核对机制；消费 `ScenarioView`，不引终端重依赖）。

### `crates/scenario-tools`（外围工具，骨架）

- **计划形态**：单 bin 多子命令，负责测卡与复盘等外围离线工具；模板只留 `src/lib.rs`，真实剧本实现时再登记依赖与 `[[bin]]`。

### `crates/scenario-launcher`（发布启动器薄壳，bin `scenario-ai`）

- `main.rs`：只声明 `LauncherConfig` 常量（品牌 / exe 名 / 目录布局 / 帧契约 / 自检参数 / 更新源 / 频道表 / 程序文件表 / 运行设置表与覆盖层文件名）并调用 `umaai_launcher::run`；菜单、通道自检、运行设置写覆盖层、数据更新、整包程序更新与验签都在引擎。

## 4. 常见改动快速定位

| 改动诉求 | 优先查看的文件 |
|---|---|
| 剧本资产 schema 与配置覆盖层 | `scenario-core/src/{data.rs, config.rs}` |
| 局面状态、建局装配与 `ScenarioView` | `scenario-core/src/game/mod.rs` |
| 阶段流转与 `StageId` 投影 | `scenario-core/src/game/stage.rs` |
| 动作定义与结算入口 | `scenario-core/src/game/action.rs` |
| 引擎契约接缝（`Game` / `FlatSearchGame`） | `scenario-core/src/game/traits.rs` |
| 训练员决策逻辑 | `scenario-core/src/trainer.rs` |
| 终端运行、在线示例与手动核对面板 | `scenario-cli/src/{main.rs, manual.rs}` |
| 在线帧还原（通用段 / 剧本专属扩展点） | `scenario-core/src/game/restore.rs` |
| 搜索接入（`FlatSearch` / Race） | `scenario-core/src/search.rs` |
| 发布启动器常量（品牌 / 频道 / 程序文件表） | `scenario-launcher/src/main.rs` |
| 输出信封 / 终局帧 / 运气快照 / 在线决策 | `scenario-ai/src/lib.rs` |

## 5. 架构硬约束与引擎契约速查

> 具体 trait 签名与默认方法以引擎 crate（`umaai-core` / `umasim` / `umaai`）源码为准。

- **`Game`（`umasim::game::Game`）2 关联类型 + 22 必备方法**：关联类型（`Person` / `Action`）、回合（`turn` / `max_turn`）、规则流（`rule_master` / `set_rule_master`）、阶段（`stage` / `next` / `run_stage`）、决策面（`list_actions` / `generate_events` / `apply_event`）、人头（`persons` / `persons_mut` / `init_persons` / `deyilv`）、局面投影（`distribution` / `distribution_mut` / `absent_rate_drop` / `train_level` / `has_group_buff` / `uma` / `uma_mut` / `deck`）。`TrainingValueSource` 只实现 `training_basic_table()`。
- **契约 trait impl 不可拆文件**：同一个 trait（如 `Game`）的 `impl` 必须整体落在同一文件（`traits.rs`）；可拆的只有 inherent `impl`。
- **人头布局契约**：`persons[0..卡组长度]` 必须与 `deck` 逐槽同序（晚加入卡组人物开局建人头 + `person_is_available` 激活）；非卡人头只在尾部 `add_person` 追加。禁止写死 `person_index`，定位用 `person_index_of_type` / `person_index_of_card` / `deck_index_of`。
- **`Deref` 底座不得与契约同名**：`BaseGame` 的公开方法不得与 `Game` 契约方法同名（如底座用 `init_rule_streams` 而非 `set_rule_master`）；`take_rule_streams` / `put_rule_streams` 须成对使用。
- **`FlatSearchGame` 一致性**：`apply_root_action`（跨子阶段根动作可配合覆写 `finish_root_stage`）必须与 `run_stage` 内执行动作**逐字一致**；`fork_for_rollout` 是分支唯一入口（克隆 + 注入 rollout 种子 + 重置自持流）。
- **`StageId` 显式赋号**：对外投影枚举值只增不改，修改已有编号会导致旧种子与基线失效。
- **`ScenarioView`（形态 A 五条纪律）**：① 单一取数口（`game.view()`）② 只放引擎不知道的字段 ③ 值快照语义（owned、`Clone`、幂等无副作用）④ 可演进（`#[non_exhaustive]`）⑤ **不进契约 trait**。`manual.rs` 与前端的**剧本专属字段**只消费 `ScenarioView`（通用状态走 `Game` 与静态表）。
- **可见性与数据注入**：crate 内跨模块标 `pub(crate)`，跨 crate 消费面标 `pub`；lib 侧不写死路径，bin 数据根为代码级常量 `DATA_ROOT`，工作目录存在同名 `ai_config.toml` / `scenario_config.toml` 时字段级覆盖合并，未知键严格报错。
