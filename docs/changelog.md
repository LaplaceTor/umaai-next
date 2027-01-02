# 变更日志

本文件简要记录每次任务的修改内容（时间倒序，最新在前）。每条一行，不含代码细节。

## 2027-01-02
- `umaai-launcher` 运行设置改为写配置文件：`LauncherConfig` 新增 `settings_file`（空串 = 不启用，模板 `scenario-launcher` 填 `""`）；`OnlineOptionSpec` 改为 `label` / `short` / `OnlineSettingKind::Choice(OnlineChoiceSpec{writes,probe})` 或 `Integer{key,min,max,default,zero_label}`，新增 `SettingEntry` / `SettingValue` 导出；`app.rs` 的 `OnlineSelection` 换成 `SettingsState`（读默认层 `<data_dir>/<settings_file>` + 安装根覆盖层并递归合并，写盘只改目标键、保留其他键、不保留注释，复用 `toml` 依赖）；子菜单显示默认层 + 覆盖层的生效值，整数项用 inquire 文本输入（非 TTY 读行兜底），`run_online` 不再拼额外参数；单测补设置持久化与覆盖层缺失两例（33 条全绿，模板 workspace check 通过）

## 2026-12-29
- `BaseStatus` / `FinalScoreFrame` 新增留档字段 `inherit_status_pt`（JSON `inheritStatusPt`，`Vec<Option<[i32; 6]>>`，顺序速 / 耐 / 力 / 根 / 智 / PT；无基线元素为 `None`，旧帧缺字段为空数组）；只做协议留档，不进决策链路，补缺字段与逐元素 `null` 解析单测
- 智力训练失败无效果（用户 2026-12-29 指出）：`umasim::game::base::basic::BasicGame::do_train` 在首掷失败命中后，`train == 4` 直接 `Ok(())`，不再掷大失败、不触发 `training_fail` / `training_fail_low`，不进入失败事件结算；其余四种训练与成功路径不变；新增 `test_wiz_training_failure_is_noop`；`crates/umaai-tests/baselines/` 随智力训练失败路径重录（决策见 matsuri 仓 ADR-0015）

## 2026-12-15
- deslop module-cycle 收敛（用户 2026-12-15 拍板 `data→gamedata`、manifest/source、frontend/runner 按推荐做）：①`ActionValue` 的 `Display`/`axis_name`（含测试）从 `gamedata/event.rs` 移到 `data/format.rs`，gamedata 保持纯 DTO（`data→gamedata` 单向）；②`MANIFEST_NAME` 定义移到 `data/source.rs`（与 `DataFile` 同处），`data/manifest.rs` 保留 `pub use` 兼容旧路径；③`Summary` 从 `umaai/runner.rs` 移到 `umaai/summary.rs`，`umaai::Summary` 与 `umaai::runner::Summary` 路径保持；三处公开行为与路径等价，模板源码零改动；实测 deslop 7 → 4（剩 `umasim::game` 契约环 + 2 tangle + 1 shallow-module）
- `SupportCard::calc_training_effect` 零下游改动归位（ADR-0008）：`impl SupportCard` 的该方法从 `game/support_card.rs` 移到契约侧 `game/traits.rs`，签名/行为/调用点不变，`support_card → traits` 边消除；module-cycle 收缩为 `traits ↔ base`（`ActionEnum::as_base_action` 返回 `BaseAction` + base 实现契约，待后续拍板）；备选（显式参数化 / `CardTrainingContext` blanket）与 `as_base_action` 去留记入 ADR-0008；deslop 维持 4 条
- 契约环 A2（ADR-0009）：`BaseAction` 枚举类型（含 `Display` 序列化）移到契约侧叶子模块 `game/action.rs`，`do_*` 与新增 inherent `apply_to_base` 留在 `game/base/action.rs`，`game::BaseAction` / `game::base::BaseAction` 路径 re-export 保持；删除 `impl ActionEnum for BaseAction`，`BasicAction::apply` 改调 `apply_to_base`、`as_base_action` 改 `Some(self.0.clone())`；`BaseAction` 不再实现动作契约（下游零改动）；deslop 4 → 3（module-cycle 清零，剩 2 tangle + 1 shallow-module）
## 2026-12-14
- deslop 口径：仓根新增 `.deslop-please.allow`（36 条底座状态与只读数据访问面 + `FileChannel::notes`），CI 的 deslop 步骤改 `--allow .deslop-please.allow` + `continue-on-error: true`（2026-12-14 拍板「即使 deslop 出错也能通过」）；`DecisionRecord` 加 `candidate_count()` 消除 `candidates` 字段泄漏；实测 45 → 7（剩 4 module-cycle + 2 tangle + 1 shallow-module）
- `RiskConfig` 补 `serde::Deserialize` 与 `#[serde(default, deny_unknown_fields)]`，与 `P90Config` 的配置契约一致；补缺省/未知键反序列化单测
- `umasim` 的 `BasicGame` 维持默认编入：端到端 2 个用例实测 0.16s、引用集中在搜索内核单测，feature 门控无收益；决策与触发条件写进 `Cargo.toml` feature 段注释
- 模板在线闭环落地：`ScenarioGame::from_frame` 只接引擎通用段（剧本专属阶段 / 人头 / 检查点留 stub 边界），`scenario-ai::decide_frame` 串起帧 → 还原 → 样例训练员 → 信封，`scenario-cli` 的 `online` 改真实决策并新增 `search` 子命令；新增 `scenario-core::search::search_example`（`FlatSearch` + 默认 Race）；模板 ARCHITECTURE / README / todo 同步
- `risk::ucvar_alpha` / `paired_median_loss` 改 `select_nth`（只取降序前缀 / 中位，不再整段排序）；正 λ 额外开销实测约 13% → 5%，结果逐位一致；`Objective::row_mean` 提取供 `mean_rank` 与 `risk::rank` 共用
- `ActionResult::cmp_weighted_mean`（`total_cmp` 内核）统一 result / SH / Race 的比较器：非 NaN 排序不变，含 NaN 时统一为全序（原 `partial_cmp` 视作相等）
- `StrategyRng::for_turn` 统一「`StreamTag::Strategy.derive` + 构造」的拼装，BasicGame 与模板改用；剧本仓 SH 风险排序的候选行改为借用切片（去掉整行 clone）
## 2026-12-11
- `luck` 从 `umaai-core` 迁入 `umasim`（core 层门槛只收与算法无关的原语）；同时泛化剧本语义命名：`DecisionSurface::Advice` → `Auxiliary`、`quit_on_missed_great_success` → `quit_on_hard_event`、`missed_great_success` → `hard_quit_triggered`、`QuitReason::HardCheckPointMissed` / `HardFreeRaceFailed` → `HardEventMissed` / `HardCareerFailed`；硬重开阈值改为 `P90Config::hard_quit_career_failed_rate`（默认 0.99）
- `P90Config::validate` 与 `LuckTracker` 全部入口统一 `anyhow::Result`，与 `RiskConfig` 的错误契约对齐；`RiskGate::checkpoint_tight` 改名 `scenario_blocked`（字段语义由调用方判定）
- 删除 `umaai-cli/src/setup.rs`（全仓零调用），`umasim` 降为 `umaai-cli` 的 dev-dependency
- `flat_search.rs` 内联单测拆到 `flat_search/tests.rs`（主文件 2871 → 1434 行），deslop `long-file` 清零；拆分后 `umasim` 118 条测试全绿
- `flat_search` 按策略拆分子模块：`flat_search/sh.rs`（ShRoundView / ShRanking / ShParams / ShOutcome + 默认排名与排列校验）、`flat_search/ucb.rs`（UCB 分配与选择器）；主文件 1365 → 976 行，公开路径由 `pub use sh::{ShRanking, ShRoundView}` 保持；默认与 `audit-arms` 两档测试、11 份 `search_root` 基线、剧本四行 baseline 均逐位不变
- 模板 `templates/umaai-scenario` 接入在线与发布面：新增 `scenario-launcher` 薄壳（注入 `LauncherConfig` 调 `umaai_launcher::run`）；`scenario-ai` 接 `protocol::output` / `final_score` / `umasim::luck` 最小示例；`scenario-cli` 支持 `--version` 与 `online --root`（真机监听 / 回放目录）；模板 workspace 升为 6 crate，模板 fmt / clippy / test 档通过
- 启动器配置全接线：`LauncherConfig` 33 个字段全部有消费点（页眉 / 窗口标题、exe 名与在线子命令、数据与便携目录、插件三层目录、帧白名单、自检开关与超时、本地清单路径、程序频道协议值 / 文件表 / 指纹 / 临时目录），删除写死的 `PROGRAM_FILES` / `LAUNCHER_REL` / `THUMBPRINTS` / `WORK_ROOT` 等模块常量
- 数据频道改由 `config.channels` 驱动：菜单项、启动自检与单频道更新都按 `ChannelSpec` 迭代，删除 `DataChannel` 三枚举与写死的频道顺序；新增 `channel.rs` 承载「落地目录 / 形态守卫 / schema 门控 / 本地版本标记」
- 启动器共享底座抽成 `ui.rs`（错误类型 / 路径结构 / 控制台与上色），消除模块环；deslop 48 → 47（launcher module-cycle 清零）
- 单测补第二套虚构配置（onsen：不同品牌 / 频道 / 帧名 / exe / 指纹），守住「只改数据即可换剧本」；骏大祭配置只新增 `local_version` 字段

## 2026-12-10
- 移除 `umaai-tools`（bench / probe / compare / deck / cardtest 样例面）：删 crate 本体与 `tools_smoke`、workspace 成员、`lexopt` 依赖；跑局装配主路径不受影响
- baseline 判定核从 `umaai-tools` 迁入 `umaai-tests::baseline`（模型 / 跑法 / 比对 / 读写 + 决策点推进与搜索探针辅助）；重录改 `UPDATE_BASELINES=1 cargo test -p umaai-tests --test baseline` 门控；`umaai-tools` 删除 baseline 模块与子命令，`tools_smoke` 相应收敛
- U8a 引擎精简：删除 `umaai::Session`（358 行）与 `session_basic` 测试；`umaai-cli` 去 bin（`main.rs` / `cli.rs` 删除，日志器迁 `logging.rs`、基础局装配迁 `setup.rs`）；`BaseGame::apply_event` 更名 `apply_base_event`（模板与剧本各 1 处调用同步）；deslop 56 → 54
- 新增 `umaai_core::race_grades`：`merge_by_aptitude` / `enabled_combinations` 从剧本仓 `game/race_table.rs` 整段平移（含 5 条单测），剧本仓删除原实现
- 新增 `umaai_core::stats::tolerance_allow`：均值漂移容差 = 合并标准误 × σ 与相对容差取大；剧本基线裁判改调
- `umaai::decision::Candidate` 增可选 `index` / `paired_se` / `eliminated`（serde 缺省跳过，旧 JSON 逐字节不变），并导出 `decision::weighted_baseline` 供剧本复用

## 2026-12-09
- 默认样本分配切到 Racing：`SearchScheme::default()` = `Race`，`gamedata/ai_config.toml` 显式 `scheme = { kind = "race" }`；`SearchConfig::default()` 仍走 UCB（只服务测试与探针；2026-12-10 修正：结构默认已改为 Race，与 serde 缺省一致）
- 新增 `search::objective`（Mean / Risk 风险目标、`RiskConfig` / `RiskGate` / `RiskContext`）、`TurnTraceBase`（逐回合 9 字段观测）与 `stats::t_quantile`（不完全 beta + 二分）
- `ActionResult` 改分数桶（`BTreeMap`）替代 clone + sort，`status_point` 加 4096 项预计算表；两处 bit-equal 单测
- 基线体系：`Kind::TurnTrace`、tier 由搜索预算推导、`search_root` 支持指定根回合；A 档 15 份（含 race），`search_smoke` 预算 512
- 零漂移运气追踪下沉到 `umaai_core::luck`（`LuckTracker`，总回合数改构造参数）；删除 `umaai` 旧 `luck` / `record` 模块与 `DecisionRecord.luck`，`Session` 不再挂运气分

## 2026-12-03
- `UmaData` 新增马娘场地 / 距离适性字段（`proper_ground` 草·泥、`proper_distance` 短·英里·中·长），协议原值 1–8 = G–S，缺失为空数组；`validate` 校验长度与取值范围

## 2026-11-18
- 移除合并残留的 `docs/issues.md`（上游文档 overhaul 已废除该文件）：帧人员级字段分层与帧卡组 `cardId` 合并值并入 `mechanism.md`，状态位结算归属与「换种子 = 规则主种子」并入 `ARCHITECTURE.md`，搜索根取决策点并入 `tests_overview.md`
- 运气分改为「调用方逐次传值 + 剧本基准」：新增 `LuckBaseline` trait（`baseline_delta`）与 `NoBaseline`，`LuckScorer::attach` 接收 `value` 与 `baseline`，不再用 `bonus` 换算式（显示分投影 `to_display` 保留）

## 2026-11-17
- 重构引擎仓与 `umaai-scenario` 模板文档体系：确立 `ARCHITECTURE.md` / `GLOSSARY.md` / `docs/README.md` / `docs/adr/` / `docs/todo.md` 单一事实源，移除过时 `docs/game/`、`docs/plan/`、`docs/notes/`、`docs/issues.md`、`docs/project_context.md`，剧本模板脱离 `docs/scenario/` 完全自持；同步精简 `AGENTS.md` 指针并校验全仓文档与最新源码、`Cargo.toml`、`gamedata/` 一致
- `umaai` 协议层 `FrameTarget` 补 `#[cfg(feature = "file-channel")]` 门控；CI（`.github/workflows/ci.yml`）限制 PR 至 `main` 并跳过纯文档变更（`docs/**`、`**.md`）
- 事件状态位结算下放到具体 `Game`（底座只算数值，引擎自带实现与剧本各自结算一次）、选项下标越界改为跳过并记诊断；马娘切者事件去掉引擎侧重复掷骰，改由事件数据自身的状态位生效
- 支援卡固有 20（巨匠 / 黄金旅程）改为「每张 +参数值、上限封顶」；卡种为负 / 越界时不再按下标直取
- 人头分配加防御：分配入参非法即报错、分布槽不足报错、灵感发生率夹到 [0,1]、闪彩与训练后处理遇到越界人头下标跳过（不再 panic）
- 支援卡「智力回体」（词条 31）改为只在闪彩时生效：同训练位有别的智卡闪彩、而本卡羁绊未满 80 时不再把它算进体力
- 随机种子派生改为逐段加法混合，回合固定流改用独立非零标签：消除「裸回合 / 回合+零标签」等价与相邻局奇偶回合流撞车
- 引擎基线重录（3 份）

## 2026-11-16
- 支援卡固有效果改为读时现算，移除 `deyilv` 回写 `effect` 的隐式缓存；灵感次数按当前羁绊计算（训练后涨羁绊立即生效）

## 2026-11-09
- 搜索根动作新增 `finish_root_stage` 默认钩子：剧本可在 `apply_root_action` 后补完当前阶段剩余逻辑，默认行为不变
- `ActionResult` 改按实际样本存储，移除 100,000 分直方图截断与每候选 400KB 分配（`radical=0` 与 ≤100k 排序逐位等价）
- 协议 `to_flags` 在 `failureRateBias > 0` 时同步 `Ill::BAD_TRAINER`，补上不擅长训练的双轨不变量

## 2026-11-06
- 五维属性评分改为纯公式 `score::status_point` 外推（`five_status_final_score` 仅保留反序列化兼容），消除 `>2803` 表末饱和截断（`0–2803` 逐位一致）
- 协议终局帧改为 `game{id}_finalScore.json` 局号文件名匹配，并新增 `actionSchemaVersion` / `actions` 复盘动作序列（E1/E2）

## 2026-11-05
- UCB 探索项新增按本次搜索实测标准差校准的口径（配置为正数时仍用常数）
- 诊断 guard 仅在开关值需要变化时写运行时开关，消除并行 rollout 下共享缓存行的反复失效（行为等价）
- 事件执行、训练后处理与选项结算的诊断文本改为开关门控：诊断关闭（含搜索 rollout 静默期）时不再构造文案与临时容器，默认行为等价；诊断开关新增「编译期且运行时」的统一查询出口与单测

## 2026-11-01
- 事件新增通用「随机 N 项属性 / 上次训练属性」额外数值效果（`ExtraStatus`，含载入校验），随机抽取走事件流、上次训练位由训练方记录；比赛面板乘算统一改 floor，URA 决赛 73/75/77 改用独立系统事件；`gamedata/events.json` 非目标赛按等级改为随机 1 项、补 URA 决赛三条事件；默认行为不等价，引擎基线重录

## 2026-10-25
- 空剧本仓模板升格为独立 workspace：按 `umaai-onsen` 同构拆 `scenario-core` / `scenario-sim` / `scenario-ai` / `scenario-cli` / `scenario-tools`，core 内按功能区拆 `game/*` 与 `data` / `config` / `trainer` / `testing`；新增 `data/` 剧本资产与配置默认层、模板 `AGENTS.md` 与纯逻辑单测；引擎 CI 模板档改 `--workspace` 并补 `fmt` / `test`
- 剧本仓文档体系补齐：新增仓库形态 / 开发流程 / 性能优化三份通用文档，明确机制核对闸门、MCTS 与 NN 特征接入规划、优化轨，并在接入指南补文档索引
- 空剧本仓模板补文档骨架（索引 / 开发计划 / 接入包 / 数值占位 / 机制 / 术语 / 测试 / 交接），并新增无颜色手动训练员档供机制核对
- 统一模板与引擎的文档入口：模板 README / AGENTS、引擎接入指南与通用文档互相链接，明确模板只固化通用接线、不预置剧本专属实现

## 2026-10-24
- 训练后红点默认口径补全：训练后处理的红点部分抽为基座可复用件并吸收完整口径（发生次数、等级双截断、单卡累计、超限只给属性红点）；默认行为不等价，引擎基线重录（整局直跑数值未变、搜索两份位移），温泉仓训练路径随之位移并重录基线
- 加权分桶采样提为公共原语（等价改动）；温泉仓删除其本地最小实现并改用引擎件，固定种子基线逐位不变
- 训练数值默认公式按表实际长度泛化：等级不再写死 1..5（越表沿用末行 / 末级阈值、表外训练点名拒绝、先查边界再取等级），基础局设施等级上限与小合宿拉满改为表顶，移除无调用且写死 5 级的基座等级方法（既有基线无位移）
- 组卡卡种数口径扩为全卡组 7 类（含友人 / 团队与必带卡）：min_types 语义、构成枚举门禁与 compose 呈现列同步，新增 deck_kinds / fixed_card_types 原语与构成级 kinds_with 判定（无必带卡时行为不变）
- 待决事项 #29 / #30 / #33 收口；miko 预告的引擎影响两条（组卡门禁表达、训练等级泛化）更新为已落地；#33 的 compositions 七类门禁口径按用户批注记存疑（实际剧本为一张固定友人 + 五训练卡，可能按剧本区分）
- 测试一览同步：新增九条用例、校准总计数并修正既有 update crate 一条计数漂移

## 2026-10-20
- 通用机制诊断埋点落地：事件执行与结算、羁绊出口、比赛构造、训练后处理、选项结算、自选比赛失败分支共七处走 diag 宏，rollout 期间沿用搜索边界的运行时静默
- 诊断埋点守门两条：整局产出计数（计数日志器只认 diagnostic 目标）与搜索期间静默；测试侧新增搜索串行锁，防进程级开关被并行 guard 互踩留死
- 核心层新增小值类型纯文本 Display（数值增减摘要、状态词、病位集），事件结算诊断改走标准 trait，模块注释统一「纯文本值形态在核心层、富呈现归 CLI」口径
- 训练轴名收敛为 GameConstants 的单一出口方法：数值 Display、终端五维行与终局表、红点事件名共用，消除三处重复取名与一处短表直索引隐患
- 人头布局契约定稿并写入剧本契约：卡片前缀逐槽同序、非卡只尾部追加、非卡定位反查、数据表不得写死人头下标；前缀不变式加守门测试
- 训练加成默认实现改按布局契约前缀直取卡组（热路径去线性反查），得意率注释同步引契约；数据根删除三处永不生效的写死人头下标
- 采样热路径去堆分配：休息分档与事件分布抽取改走零分配分桶采样，签名从 5 元素数组泛化为数值切片（整数与浮点同构），与 rand 加权索引抽样序列逐位一致并加守门
- 待决事项新增 Explain 文字解释机制拍板（Display + 分层、不做注入式格式化 trait、结构化解释等第二个富格式端触发）
- 测试一览同步：本批新增七条用例并校准总计数

## 2026-10-19
- 引擎补齐温泉剧本前置的四个通用件（比赛事件构造入口、训练后默认处理、羁绊统一出口、配置「默认层 + 覆盖层」泛型解析）：全部带默认实现、默认行为不变、既有基线未位移
- 训练后处理从基础局抽到基座并定名（供剧本直接复用或自写实现），基础局改为转调；羁绊写入统一经基座出口，爱娇加成与卡面同步只留一处
- 配置解析抽出可复用的覆盖层接口与泛型入口，引擎配置改用它，剧本仓专属配置段可复用同一套「未知键严格报错、段缺失整段沿用」语义
- 修正比赛等级表口径：等级 0 表示该回合无比赛，现同时作用于动作可用性与事件构造（此前会列出比赛并构造不存在的事件）；决赛期不再猜等级，无可选比赛时明确报错
- 测试一览同步（新增六条用例，计数与分 crate 数字校准）
- 新增分发客户端公共库 `umaai-update`（workspace 第 7 个成员，零引擎依赖）：频道清单协议与发布侧清单生成、HTTP 与本地测试两种传输、逐文件哈希判定、先全下后装的备份回滚式安装
- 自动更新方案定稿（P6c′-a）：更新源为产品代码内常量、AI 数据与小黑板数据分频道独立更新、安装目标由宿主注入、判定与自愈都走无状态哈希
- 重建方案新增 P6c′ 执行定稿并改写「更新与分发」一节，阶段表拆出库 / 入口接线 / 自更新 / 发布侧四步，验收条款由 6 个 crate 改为 7 个
- 新增自动更新方案文档（含入口接线、自更新、发布侧三步的待开工设计与拍板记录），待决事项收口「更新器交互细节」
- 待决事项新增一则：基线数据版本字段只写不校验，数据更新后基线可能悄悄过期
- 修正两处既有 lint 失败（浮点常量无效精度位、按长度取下标的循环写法），工作区三档 clippy 门禁恢复全绿
- 测试一览新增更新库分节（单元 / 集成 / 文档示例共 29 条）并校准既有计数

## 2026-10-18
- `umaai-tools` 落地组卡 / 测卡工具（P8′）：卡池筛选与静态面板分、构成枚举、逐类型实测扫描、多臂同种子配对跑批与配对统计原语，新增 `deck` / `cardtest` 两个子命令
- `deck` 支持自持实验计划 JSON：阶段与种子必给、其余缺省取工具常量，实验变量只认计划（再给同名开关即报错）
- `cardtest` 支持逐槽贪婪：每步测「槽位 × 候选」，取最正向且越过零者替换一个槽位，逐步留轨迹
- 新增多重比较校正原语（正态近似 + Bonferroni / Holm），组卡扫描与测卡增校正口径开关（默认不校正、不改排序）
- 组卡 / 测卡口径收口：突破档 0–4 扫描不做（默认全满破），方案与待决事项相应更新
- 问题记录补两则（人头布局假设与「卡数 ≠ 6」触发面、引擎侧不查重复卡），工具文案与引擎注释同步真因
- 引擎底座构造期拒绝重复支援卡（按 `card_id` 判重、点名重复槽位），帧 / CLI / 剧本入口一次覆盖，组卡 / 测卡工具的判重同步改按 `card_id`
- 友人 / 理事长 / 记者的人头位置不再写死：点击与加练事件按类型动态定位，友人状态改存卡 ID、按身份反查，友人事件（含 `out` / `newyear`）的羁绊归属改在结算时统一解析
- 覆盖层目录改为可注入：单局入口与工具入口各加宿主目录参数（默认当前目录），端到端可在临时目录构造坏覆盖层，运行目录零污染
- `AGENTS.md` 增记 Cargo 操作纪律：碰 registry 前先请求提权，日常编译 / 测试 / lint 加 `--offline`，同一 target 目录不并发
- 问题记录补两则（cargo registry 只读的处置、cargo 卡死先看等锁），并校准基线输入自持与基线 JSON 形态两条的现状表述；测试一览与项目上下文随实现更新
- `umaai-tools` 落地分支推进对照子命令 `compare`：JSON 对照计划（回合坐标 + 单探测动作 + 探测回合数）对默认一选，逐回合 A/B/Δ 对照与机读行
- 空剧本仓模板落地（独立包，不进 workspace，CI 用 `--manifest-path` 守门）：局面 / 动作 / 阶段自持 / 三条随机轴 / 搜索接入 / 资源 View 占位与瘦 bin
- 新增剧本接入文档（接入指南 + 契约参考），剧本资源 View 取值与序列化定稿为「值快照 + 剧本自带序列化」，术语表补剧本侧词条
- 方案补 P6d′ / P7′ 执行定稿，open_items 相应收口与顺延

## 2026-10-17
- 定下 `Deref` 底座命名纪律：基座入口与契约方法不得同名（基座改叫 `init_rule_streams`），规则写进 `AGENTS.md`，不用 `base_` / `default_` 层次词缀
- 随机流分层升格为通用机制：决策流只给训练员，局面流与事件流归引擎、按「主种子 × 回合」每回合派生，剧本自己的机制随机由剧本自持并从同一主种子派生
- 规则主种子成为契约必备项：整局入口与搜索分支自动注入，未注入直接报错，不再有「回退到单流」的隐式路径
- 事件执行拆两条流：选项走决策流、结算走事件流，事件结算不再随决策抽签次数位移
- 搜索分支的克隆语义补齐为「克隆 + 注入 rollout 主种子」，各候选面对逐位一致的规则随机
- 删除外挂 CRN 一整套：阶段种子派生、按阶段重播种接口与搜索配置开关（含数据根默认层的同名键）
- 新增四类守门用例：决策流消耗不影响局面、fork 分支共享规则随机、未注入主种子即报错、取用-放回不重置流
- 三份基线按新随机语义重录（分流是语义升级，数值整体位移属预期）
- 方案补 P6e′ 执行定稿，并预登记 P6d′ 分支推进对照
- 工具入口的选项解析改用命令行解析库：选项可放在子命令前后，取值写法与「不认识就报错」交给库，入口只管子命令归属校验与文案
- 新增两个入口用例：选项顺序与取值写法等价、归属错误要点名具体选项
- `umaai-tools` 落地跑批设施：固定种子批量跑局、逐局终局汇总与评分分布统计、吞吐量具
- `umaai-tools` 落地固定根搜索成本探针：候选预算、成功 / 失败计数、中选动作、根局面评分与内核耗时
- `umaai-tools` 落地输出原语：人读摘要与脚本可解析的机读单行，呈现复用终端呈现件（宽度与折行只做一次）
- `umaai-tools` 拆为库内入口逻辑 + 瘦 bin，单 bin 多子命令（跑批 / 探针 / 基线校验与重录）；跑局装配复用入口层装配函数，选择器口径只留一处
- 基线框架落地：一基线一 JSON（输入自持、期望逐项带容差、元信息不含路径），判定用例自动判定并自带「改动即变红」的反自证守门
- 首批三份基线落地（整局 / 种子扫描 / 固定根搜索），重录走工具的基线子命令，跑法不变只刷期望与元信息
- 基线数据位置拍板落在测试 crate 的基线目录（一基线一 JSON，与测试源码分离）
- 数据与程序更新器拆出为独立阶段：依赖分发源与包格式，旧仓无可移植实现，暂不动入口形态
- 端到端新增两档守门：工具的跑批与探针逐位可复现、入口层的机读行与子命令分发
- 方案补 P6′ 执行定稿（范围切分 / 入口形态 / 依赖口径 / 输出口径 / 基线形态与判定），更新器另立阶段
- 测试一览与项目上下文随实现更新（工具 crate 从零条测试起记）
- 搜索并行库特性化 `parallel`（默认开）：关闭后批量 rollout 降级到已有的串行分支，并行依赖整链剪掉；下游关默认特性即可取无线程形态
- 静态数据加载新增来源抽象：目录 / 内存多源，内存源可收 JSON 值或 JSON 文本；全局初始化幂等改按来源标识比对，目录路径入口保持可用
- 配置统一命名 `ai_config.toml`：数据根内是默认层、工作目录内是覆盖层（同名不同位、存在才合并），去掉任意路径的覆盖层开关
- CI 增降级形态守门：全默认特性关闭仍无 warning 编过，串行引擎用例通过且依赖图中不含并行库
- 方案补「并行特性化」「数据源扩展」两份执行定稿，下游可用性改造进度同步；测试一览与项目上下文随实现更新
- 文件通道特性化并定名 `file-channel`（按传输类别命名，不按单个文件名）：帧形态常驻，目录监听与稳定读可整体关掉以去掉文件通知依赖，宿主自喂帧走 `Session::step`
- 剧本仓形态补齐：crate 命名定为 `umaai-<剧本>`、数据根与引擎各自独立且由宿主注入、三种依赖写法（开发期 path / 稳定期 git tag / 下游关默认特性）
- 修正「本仓测试支撑外仓拿不到」的旧说法：不进 crates.io，path 与 git 依赖照常可用，无需另抽薄包
- 方案新增「下游接入与契约分层」：引擎稳定面 / 主线样例面 / 测试支撑面 / 剧本面的承诺边界，剧本交付物定为 lib 为主、bin 为辅；并立项下游可用性改造（并行库特性化 / 数据源扩展 / 跨目标守门）
- 剧本快照 DTO 形态拍板：剧本自持纯数据 View + 单一取数 API，只放引擎不知道的字段，不进契约 trait（取值与序列化细节延后到 P7′）
- 呈现宽度统一收口：过程行与终局块一起按呈现宽度折行（转义序列不拆行），窄终端不再溢出
- 呈现宽度下限在入口严格校验、库层同步收敛，避免过窄宽度把表格里的 CJK 切坏
- 日志器级别改为共享状态，重复初始化时新级别即时生效
- 修正 `umasim` 测试夹具中与 `umaai-tests` 取值不符的注释
- 新增 `docs/tests_overview.md`：按 crate / 模块列出全部测试（一行一条），含分层统计、默认跳过项与运行口径；`AGENTS.md` 与项目上下文同步登记
- 精简 `docs/issues.md`：已闭环条目压成「坑 + 结论」速查，未闭环条目（事件成功失败口径）保留完整过程
- `umaai-cli` 拆为可依赖的呈现库与瘦 bin：入口逻辑入库以便集成测试与剧本仓复用，bin 只收参数、报错、给退出码
- 呈现原语落地：语义着色（编译期特性与运行时双重门禁）、领域词元、面板、表格渲染、终端宽度探测
- 表格渲染选定表格库并隔离在单一模块：行 / 列合并与按转义序列计宽随库而来，宽度由调用方显式给出
- 呈现样例落地：引擎事件渲染成人读文本，多档详细度（静默 / 每回合一行 / 每阶段一行加决策明细），只往注入的输出写
- 引擎前端新增局面摘要事件（带默认实现），运行器在阶段闭合后下发；剧本专属资源信息仍由剧本侧自持
- 入口层落地：参数解析、基础局与参考训练员的选择器映射（未知选择器严格报错）、消费输出级别的极简 stderr 日志器
- 基础局单局冒烟跑满回合并呈现过程与终局；批量统计不进入口层，归后续工具阶段
- 默认配置的马娘改用目标宽松的一只，随机训练员即可跑满回合；测试夹具与默认层同步
- 新增跨 crate 端到端：入口装配链跑满一局、呈现逐字节可复现、参数与选择器的严格口径
- 新增终端呈现与终端宽度探测依赖并登记到 workspace；日志门面启用标准库特性以支持装箱日志器
- `umaai` 落地帧通道：插件目录与两份帧文件名作代码常量、根目录由宿主注入、稳定读与内容去重、启动残留帧兜底、文件通知实时监听
- 通道错误分三层：目录缺失按配置问题报错，监听与读取的瞬时问题由通道自愈并留痕交宿主，通道关闭才中断消费
- 通道测试一律带显式超时；真监听写入链路的用例默认跳过，需手动执行
- `umaai` 落地帧驱动会话：一帧一重建、一帧一决策，帧内来源为事件时走事件决策、其余走训练决策
- 决策记录口径：仅多选项事件与训练帧记录，带评分决策挂运气分；终局帧走三道闸并汇总终局
- 新增跨 crate 端到端：合成基础局帧序列驱动「解析 → 决策 → 事件 → 记录 → 终局裁决」，另有真通道用例（默认跳过）
- 引擎新增文件通知依赖、测试支撑新增序列化依赖，均登记到 workspace
- 阶段与基座解耦：契约只留阶段位置标识（剧本自定数字，引擎只透传），剧本阶段自持
- 基础局阶段机改名并归基础局私有，局面底座不再携带阶段字段；CRN 阶段键默认取阶段标识（历史数值不变）
- 定稿剧本仓形态：剧本为独立仓、依赖引用本仓三个 crate、自带入口 bin，本仓不反向依赖；剧本仓内容与层级纪律写入方案
- 清理核心层诊断模块的文档链接告警（宏与模块同名需消歧）
- `umasim` 落地规则基座：通用枚举与友人状态、继承因子、马娘、支援卡、基础局状态 / 动作 / 无剧本基础局
- `umasim` 落地契约 trait：训练人头、动作、游戏、训练员与训练基础值表来源钩子（游戏契约继承表来源）
- 呈现与协议件不移植（解释文本、诊断输出、彩色、表格、视图 / 决策上下文 DTO），待上层阶段以默认实现加回
- 比赛等级表改为构造注入（归配置层）；生涯与自选比赛记录迁移到位段类型；评分链路因全局读取改为可失败返回
- 生病位集接入语义构造：加 / 减路径维护与不擅长训练同置同清，通配位按语境翻译
- 事件构造器（红点属性 / 红点技能 / 加练）随依赖全局数据归计算层
- 无剧本基础局的训练基础值表内置（数值复刻温泉剧本表）；集成测试落地检查器与固定种子端到端（可复现性守门）
- 计算与测试层新增依赖：随机分布、枚举遍历、快速哈希表、随机库；核心层数组模块补逐元素运算与六元组拆分工具
- 事件数据文件行尾规范化（内容无变化）
- 卡组构造改为可变长度（去掉固定六张的签名与布局假设，比较与索引随卡组长度）
- 羁绊口径按规则修正：训练羁绊按人头类型（支援卡 +7 / 理事长·记者 +5），爱娇对所有正向羁绊获取统一 +2（收口单一出口）
- 补齐支援卡固有效果类型 5（编成卡种加初始属性，构造期）与 21（编成卡种数达标训练加成）；类型 23 为无人岛剧本专属机制，拍板归剧本侧不实现
- `umasim` 落地搜索框架：剧本适配层、扁平搜索内核（均匀 / UCB 动态分配）、结果与配置，去剧本命名与默认泛型
- 搜索评分为单轴口径，PT 偏好折算率归搜索配置（代码默认沿用既有定档值）
- 终局多维观测量随评分一起累加（不参与排序），剧本经宏声明维度
- 激进度因子的总回合数改由局面提供（去掉硬编码常量），78 回合下数值不变
- 批量 rollout 后端、leaf 截断估值、NN 样本导出不移植（前两者延后，后者属神经阶段）
- `umaai-core` 新增诊断输出机制：日志宏 + 运行时开关 + 抑制 guard，编译期可整块裁剪
- `umaai-core` 补增量矩统计与按「回合 × 阶段」派生的 CRN 种子
- `umasim` 新增随机训练员（契约参考实现）与基础局搜索接入，配内核单测与端到端集成测试
- 计算层新增并行与日志依赖并登记到 workspace；核心层依赖白名单补日志门面
- 重建仓定为独立仓 `umaai-next`（原「完工并入 `umaai-rs/miko_next`」改判），收口方式推迟到 P7′ 验收后按实际替代情况再定
- `umaai` 落地配置层：默认值只存在于数据根配置文件，宿主覆盖层逐字段合并、段缺失整段沿用，缺字段与未知键严格报错
- 比赛等级表改为具名预设按名选择，剧本专属配置段移出本仓
- `umaai` 落地引擎前端契约与离线运行器：阶段事件成对下发、决策上下文经可选接缝注入、终局汇总，引擎自己不打印
- 计算层契约补当前回合阶段查询，搜索配置可序列化为配置 DTO（不给字段默认值，避免双真源）
- 集成测试夹具收拢到测试支撑模块，新增「经引擎运行与直接模拟逐位一致」的端到端守门
- 清理全仓 lint 与文档链接告警，本地门禁与 CI 口径一致
- `umaai` 落地运气分与记录装配：显示分换算、切局重置、累计与回合运气、逐候选偏差挂载；回合口径统一为 0 基
- `umaai` 落地协议层通用段解析：帧字段到局面底座、事件段、终局帧与三道闸（契约必填 / 全零判废 / 局号匹配）
- 关键事件按 ID 分族入账：支援卡事件归模拟段模板、角色与友人事件按真实 ID，修正按末位判段把角色事件误算成卡事件的旧逻辑
- 事件帧按成功/失败两支重建为待处理事件，决策与结算同源；数值缺失只跳过该事件并留下诊断，不牵连整帧
- 集成测试引入真机帧夹具（只保留通用段）与终局帧残留局号、事件缺失降级等守门用例
- 配置层新增运气分显示分换算的每回合加成

## 2026-10-16
- `umaai-core` 落地静态数据层：通用数据的纯 schema/DTO、载入与清单/语义校验、全局便捷层
- `umaai-core` 新增零依赖纯函数件：通用统计原语、CRN rollout 种子表、属性数组别名
- `umaai-core` 新增局面状态标识类型；生病由布尔改为位集（记录种类，另留「未知」「通配」位）
- 数据根新增清单文件（schema 版本 + 必需文件），作为数据与程序一致性的唯一校验入口
- 核心层依赖口径放宽为「轻量、跨平台、通用」，新增整数枚举库依赖
- 订正 `AGENTS.md` 数据约定中的加载模块归属，并同步方案文档的依赖口径与阶段状态
- 游戏机制文档补充「生病（状态异常）」小节（种类与效果，未实测标定）并更新术语表
- 基础依赖版本核对：除按决策锚定的 `rand` 外，其余按当前最新已发布版本钉下限并刷新锁文件
- `umaai-core` 新增比赛回合位段类型，收敛生涯比赛表 / 自由比赛区间 / 局面比赛记录三处手写移位（不引位段库）

## 2026-10-15
- 细化 `AGENTS.md` 的 Git 与文档规则：不自动提交 / 推送（push 由用户手动执行），提交前统一更新三份文档，并明确 changelog / issues / project_context 各自口径
- 新增 `docs/project_context.md`：记录最新版代码结构
- `umaai-core` 收敛为「与游戏无关的通用机制层」：逐字移植 RNG 三流（含单元测试），新增统一错误类型，crate 文档与模块声明同步
- 核心层引入 `rand` 依赖（锚定 0.9 线，同步到 workspace）
- 工具链钉死版本上调，CI 与方案文档同步

## 2026-10-14
- 初始化 miko_next 项目骨架：独立 git 仓 + workspace（6 crate：umaai-core / umasim / umaai / umaai-cli / umaai-tools / umaai-tests）+ rust-toolchain / rustfmt / .gitignore / CI
- 建立 `docs/` 目录结构（plan / game / notes + changelog / issues），迁入游戏机制文档（规则 / 实现细节 / 术语 / 固有效果）
- 迁入通用数据 `gamedata/`（cardDB / umaDB / events / text_data_dict / constants / default_config，排除剧本数据）
- 新增 `AGENTS.md` 与重建方案 v2（`docs/plan/miko_next_plan.md`），记录本轮讨论定稿决策；v1 方案作参考随仓保留
- 工具链统一 stable：`rust-toolchain.toml` 由 nightly 改为钉死 stable（1.99.0），`rustfmt.toml` 精简为稳定可用选项（放弃 nightly 专属风格），CI 同步；解除「禁用 `cargo fmt`」限制
