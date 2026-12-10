//! 扁平蒙特卡洛搜索
//!
//! 对每个合法动作执行多次模拟，统计分数分布后选最优动作。默认按 Race 动态分配，
//! 也支持均匀分配以及用于审计的 UCB / SH。
//!
//! 内核不认识任何剧本：**一次 rollout 怎么跑由调用方以闭包注入**，剧本特判留在
//! 剧本侧；候选分配、CRN 种子、统计与排序全走同一份实现。这样剧本侧的特殊分发不会
//! 静默退化成通用路径（泛型 impl 内调用同名方法时，解析只会落到泛型版本）。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use log::{debug, warn};
use rand::SeedableRng;
use rand::rngs::StdRng;
use umaai_core::RolloutSeeds;
use umaai_core::diag::DiagGuard;

use super::config::{SearchConfig, SearchScheme};
use super::objective::{Objective, RiskContext};
use super::par;
use super::result::{ActionResult, OrderedRollouts, SearchOutput};
use super::searchable::FlatSearchGame;
use super::terminal::{NoTerminal, RolloutOutcome, TerminalRecord};

mod race;
pub use race::{RaceFinish, RaceFirstRound, RacePrimed};

/// 单个候选在一次搜索中的全部累加结果
///
/// 建新类型而非元组：评分统计、终局统计、失败计数与有序缓冲一起被消费，
/// 位置参数已不可读。
struct CandidateAccum<D> {
    /// 本候选的评分分布（参与排序）
    score: ActionResult,
    /// 终局多维统计（不参与排序）
    terminal: D,
    /// rollout 失败次数
    failed: usize,
    /// 已**计划**的 rollout 次数（成功 + 失败；仅供成本探针读取）
    planned: usize,
    /// 按 rollout 序号对齐的原始分（开关关闭时为 `None`，不分配缓冲）
    ordered: Option<Vec<Option<f64>>>,
}

impl<D: Default> CandidateAccum<D> {
    /// 创建空累加器；`record_ordered` 为真时才分配有序缓冲
    fn new(record_ordered: bool) -> Self {
        Self {
            score: ActionResult::new(),
            terminal: D::default(),
            failed: 0,
            planned: 0,
            ordered: if record_ordered { Some(Vec::new()) } else { None },
        }
    }
}

impl<D> CandidateAccum<D> {
    /// 确保有序槽位覆盖到 `idx`（失败序号保持 `None`）
    fn ensure_ordered_slot(&mut self, idx: usize) {
        if let Some(ordered) = self.ordered.as_mut()
            && ordered.len() <= idx
        {
            ordered.resize(idx + 1, None);
        }
    }

    /// 并入一次成功 rollout 的结果
    ///
    /// 评分与终局统计在同一处推进，避免出现「评分记了、终局漏了」的样本集合错位。
    /// 失败项不走本方法，由调用方 [`Self::ensure_ordered_slot`] 留空。
    fn push<T>(&mut self, idx: usize, outcome: &RolloutOutcome<T>)
    where
        T: TerminalRecord<Stats = D>,
    {
        self.score.add(outcome.score);
        outcome.terminal.accumulate_into(&mut self.terminal);
        if let Some(ordered) = self.ordered.as_mut() {
            if ordered.len() <= idx {
                ordered.resize(idx + 1, None);
            }
            ordered[idx] = Some(outcome.score);
        }
    }
}

/// 同次搜索共享的种子及观测元数据
pub(super) struct SearchRoot {
    seeds: RolloutSeeds,
    radical_factor: f64,
    stage_key: u64,
    probe_started: Option<Instant>,
}

/// 探针的三份候选计数（`planned` / `succeeded` / `failed` 同序同长）
pub(super) struct ProbeCounts {
    /// 每候选**计划**的 rollout 次数
    planned: Vec<usize>,
    /// 每候选**成功**的 rollout 次数
    succeeded: Vec<usize>,
    /// 每候选**失败**的 rollout 次数
    failed: Vec<usize>,
}

/// SH 单轮淘汰或终局裁决交给自定义排名器的只读视图（按原始候选下标索引）
#[derive(Debug)]
pub struct ShRoundView<'a, D> {
    /// 当前轮号（从 0 开始）
    pub round: usize,
    /// 当前轮结束后，所有存活者已累计的 planned 样本数（存活者完全相同）
    pub n_planned: usize,
    /// 当前存活候选的原始下标列表（上一轮排序顺序）
    pub alive: &'a [usize],
    /// 全部候选累计聚合结果（下标与根 `actions` 对齐）
    pub action_results: &'a [ActionResult],
    /// 全部候选累计终局观测统计（下标与根 `actions` 对齐）
    pub terminal_results: &'a [D],
    /// 全部候选按 rollout 序号对齐的原始分（失败槽位为 `None`，同轮存活者长度一致）
    pub ordered_scores: &'a [Vec<Option<f64>>],
    /// 本次搜索激进度因子
    pub radical_factor: f64,
}

/// 自定义排名器对本轮存活集的裁决结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShRanking {
    /// 按优到劣排序后的存活候选下标（必须是 `view.alive` 的完整排列）
    pub ordered_alive: Vec<usize>,
    /// 本轮是否应用引擎内建的均值置信保留（`eliminate_z`）与决赛配对均值翻转守卫（`final_z`）
    ///
    /// 默认均值排名传 `true`；自定义非均值目标排名器可传 `false` 跳过纯均值守卫。
    pub apply_mean_racing_guards: bool,
}

/// SH 运行参数（从 [`SearchScheme::Sh`] 解包，供内部调度使用）
#[derive(Debug, Clone, Copy)]
#[cfg(feature = "audit-arms")]
struct ShParams {
    target_n: usize,
    eliminate_z: f64,
    final_z: f64,
}

/// SH 搜索的内部完整结果
#[cfg(feature = "audit-arms")]
struct ShOutcome<D> {
    action_results: Vec<ActionResult>,
    terminal_results: Vec<D>,
    ordered_scores: Vec<Vec<Option<f64>>>,
    planned: Vec<usize>,
    failed: Vec<usize>,
    best_action_idx: usize,
    sh_rounds: Vec<Vec<usize>>,
}

/// 一次搜索内核调用的成本记录（仅测量用）
///
/// 内核不暴露候选累加器（`CandidateAccum`），「每候选计划 / 成功 / 失败次数」正是预算核实要看的
/// 量。本结构把这些观测量原样带出，**不参与**任何判据。
#[derive(Debug, Clone)]
pub struct SearchProbe {
    /// 根局面回合
    pub turn: usize,
    /// 剧本阶段键
    pub stage_key: u64,
    /// 进入搜索的候选数
    pub candidates: usize,
    /// 每候选**计划**的 rollout 次数（成功 + 失败）
    pub planned: Vec<usize>,
    /// 每候选**成功**的 rollout 次数
    pub succeeded: Vec<usize>,
    /// 每候选**失败**的 rollout 次数
    pub failed: Vec<usize>,
    /// 本次搜索的激进度因子
    pub radical_factor: f64,
    /// 搜索内核中选的下标（观测量，不保证等于调用方实际执行的动作）
    pub best_action_idx: usize,
    /// SH 或 Race 每轮结束后的存活候选下标序列（UCB / 均匀分配下为空）
    pub sh_rounds: Vec<Vec<usize>>,
    /// 内核开始时刻（与外层链路对齐用）
    pub started: Instant,
    /// 内核墙钟耗时
    pub elapsed: Duration,
}

impl SearchProbe {
    /// 计划 rollout 总数
    pub fn total_planned(&self) -> usize {
        self.planned.iter().sum()
    }

    /// 成功 rollout 总数
    pub fn total_succeeded(&self) -> usize {
        self.succeeded.iter().sum()
    }

    /// 失败 rollout 总数
    pub fn total_failed(&self) -> usize {
        self.failed.iter().sum()
    }
}

/// rollout 批次归约与探针写出的共享部件
///
/// UCB / SH / Race 三条调度路径共用同一份「批次 → 累加器」和探针实现；
/// 独立成类型后，Race 子模块只认识本部件，不再反向引用 [`FlatSearch`]。
pub(super) struct RolloutRuntime {
    /// 是否并行执行 rollout
    parallel: bool,
    /// rollout 失败是否让整次搜索失败
    strict: bool,
    /// 成本探针出口（仅测量用；`Arc` 克隆，未挂探针时为零成本 `None`）
    probe: Option<Arc<Mutex<Vec<SearchProbe>>>>,
}

impl RolloutRuntime {
    /// 是否并行执行 rollout
    pub(super) fn is_parallel(&self) -> bool {
        self.parallel
    }

    /// 归约一批 rollout：保序累加成功项，失败按 strict 策略处理
    ///
    /// 失败槽位写 `None` 不压缩，成功项按传入顺序累加，浮点求和顺序与旧实现逐项一致。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_batch<T: TerminalRecord>(
        &self,
        stage: &str,
        candidate_idx: usize,
        offset: usize,
        outcomes: impl IntoIterator<Item = Result<RolloutOutcome<T>>>,
        action_result: &mut ActionResult,
        terminal_result: &mut T::Stats,
        ordered: &mut Vec<Option<f64>>,
        failed: &mut usize,
    ) -> Result<()> {
        for (k, outcome) in outcomes.into_iter().enumerate() {
            let slot = offset + k;
            match outcome {
                Ok(v) => {
                    action_result.add(v.score);
                    v.terminal.accumulate_into(terminal_result);
                    ordered.push(Some(v.score));
                }
                Err(e) => {
                    if self.strict {
                        return Err(e).with_context(|| {
                            format!("候选 {candidate_idx} rollout {slot} 失败（strict_rollout 已开启）")
                        });
                    }
                    debug!("[搜索][{stage}] 候选 {candidate_idx} rollout {slot} 失败: {e}");
                    *failed += 1;
                    ordered.push(None);
                }
            }
        }
        Ok(())
    }

    /// 搜索成功结束时向已挂载的探针写入一次完整记录
    pub(super) fn emit_probe(
        &self,
        turn: usize,
        root: &SearchRoot,
        counts: Option<ProbeCounts>,
        best_action_idx: usize,
        sh_rounds: Vec<Vec<usize>>,
    ) {
        if let (Some(sink), Some(counts), Some(started)) = (self.probe.as_ref(), counts, root.probe_started) {
            let probe = SearchProbe {
                turn,
                stage_key: root.stage_key,
                candidates: counts.planned.len(),
                planned: counts.planned,
                succeeded: counts.succeeded,
                failed: counts.failed,
                radical_factor: root.radical_factor,
                best_action_idx,
                sh_rounds,
                started,
                elapsed: started.elapsed(),
            };
            match sink.lock() {
                Ok(mut v) => v.push(probe),
                Err(e) => warn!("[搜索][探针] 记录失败（锁中毒）: {e}"),
            }
        }
    }
}

/// 汇总 rollout 失败次数并告警
///
/// 不中断搜索（避免偶发失败拖垮实时通道层），但必须在日志里留下痕迹：
/// 静默丢弃会把「跑失败」混同于「跑出来分低」。
pub(super) fn warn_rollout_failures(total_failed: usize, stage: &str) {
    if total_failed > 0 {
        warn!("[搜索][{stage}] {total_failed} 次 rollout 失败，对应候选的样本数少于计划值");
    }
}

/// Racing 的 Z 阈值：随累计样本量递增收紧
///
/// 触发淘汰所需的最小配对数见 `RACE_MIN_PAIRED`；本函数只定显著性倍数。
pub fn race_z_threshold(n_planned: usize) -> f64 {
    if n_planned < 128 {
        3.5
    } else if n_planned < 256 {
        3.25
    } else if n_planned < 1024 {
        3.0
    } else {
        2.75
    }
}

/// 在共同有效且有限的 CRN 槽位上计算 `a - b` 的配对差分统计
///
/// 返回 `(有效配对数, 差分均值, 配对标准误)`：只统计两侧都是 `Some` 且有限的槽位
/// （CRN 失败样本不成对，不能按 0 参与）；两遍法算方差，保持小差分下的数值精度。
pub fn race_paired_diff(a: &[Option<f64>], b: &[Option<f64>]) -> (usize, f64, f64) {
    let mut count = 0usize;
    let mut sum = 0.0;
    for (va, vb) in a.iter().zip(b.iter()) {
        if let (Some(x), Some(y)) = (*va, *vb)
            && x.is_finite()
            && y.is_finite()
        {
            sum += x - y;
            count += 1;
        }
    }
    if count == 0 {
        return (0, 0.0, 0.0);
    }
    let mean = sum / count as f64;
    if count == 1 {
        return (1, mean, 0.0);
    }
    let mut ss = 0.0;
    for (va, vb) in a.iter().zip(b.iter()) {
        if let (Some(x), Some(y)) = (*va, *vb)
            && x.is_finite()
            && y.is_finite()
        {
            let diff = (x - y) - mean;
            ss += diff * diff;
        }
    }
    let se = (ss / ((count - 1) as f64 * count as f64)).max(0.0).sqrt();
    (count, mean, se)
}
/// 计算 `ceil(log2(n))`（`n <= 1` 时返回 `0`）
#[cfg(feature = "audit-arms")]
fn ceil_log2(n: usize) -> usize {
    if n <= 1 {
        return 0;
    }
    (usize::BITS - (n - 1).leading_zeros()) as usize
}

/// 单个候选均值的标准误（样本数 `<= 1` 时返回 `0.0`）
#[cfg(feature = "audit-arms")]
fn action_se(result: &ActionResult) -> f64 {
    let n = result.count();
    if n <= 1 {
        return 0.0;
    }
    result.stdev() / (n as f64).sqrt()
}

/// 校验自定义排名器返回的 `ordered_alive` 是否为当前 `alive` 的精确排列
#[cfg(feature = "audit-arms")]
fn validate_sh_permutation(alive: &[usize], ordered: &[usize], num_actions: usize) -> Result<()> {
    ensure!(
        ordered.len() == alive.len(),
        "SH 自定义排名器返回的存活集长度 ({}) 与当前存活数 ({}) 不一致",
        ordered.len(),
        alive.len()
    );
    let mut expected = vec![false; num_actions];
    for &idx in alive {
        expected[idx] = true;
    }
    let mut seen = vec![false; num_actions];
    for &idx in ordered {
        ensure!(
            idx < num_actions && expected[idx],
            "SH 自定义排名器返回了不在当前存活集中的候选下标 {idx}"
        );
        ensure!(!seen[idx], "SH 自定义排名器返回了重复的候选下标 {idx}");
        seen[idx] = true;
    }
    Ok(())
}

/// SH 默认均值排序（按 `weighted_mean` 降序，平局保持上一轮顺序）
#[cfg(feature = "audit-arms")]
fn default_sh_ranking(alive: &[usize], action_results: &[ActionResult], radical_factor: f64) -> ShRanking {
    let mut ordered_alive = alive.to_vec();
    ordered_alive.sort_by(|&a, &b| {
        let wa = action_results[a].weighted_mean(radical_factor);
        let wb = action_results[b].weighted_mean(radical_factor);
        wb.partial_cmp(&wa).unwrap_or(std::cmp::Ordering::Equal)
    });
    ShRanking {
        ordered_alive,
        apply_mean_racing_guards: true,
    }
}

/// 本次搜索已收集样本的合并样本标准差（贝塞尔校正）
///
/// 每个候选各自持有一组样本，合并口径用「组内平方和之和 / (总样本数 − 组数)」。
/// 组数不足或样本退化时回落到 `1.0`：探索项不能取 0，否则 UCB 退化成贪心。
#[cfg(feature = "audit-arms")]
fn pooled_stdev<D>(collected: &[CandidateAccum<D>]) -> f64 {
    let mut ss = 0.0;
    let mut n = 0u64;
    let mut groups = 0u64;
    for acc in collected {
        let k = acc.score.count() as u64;
        if k == 0 {
            continue;
        }
        ss += acc.score.sample_ss();
        n += k;
        groups += 1;
    }
    if n <= groups || ss <= 0.0 {
        return 1.0;
    }
    (ss / (n - groups) as f64).sqrt()
}

/// 扁平蒙特卡洛搜索
pub struct FlatSearch<G: FlatSearchGame>
where
    G::Action: Send + Sync + Clone,
{
    /// rollout 决策器（由剧本指定）
    rollout_trainer: G::RolloutTrainer,
    /// 搜索配置
    config: SearchConfig,
    /// rollout 失败是否让整次搜索失败（默认 `false`，只计数并告警）
    ///
    /// ❗**换过 rollout 基策的实验必须打开**：失败若与状态相关，剩下的样本就是
    /// 「以成功为条件」的分布，各候选条件还互不相同，排序会被系统性污染而分数上看不出来。
    strict_rollout: bool,
    /// 是否并行执行 rollout；关闭后串行执行，结果逐位一致（对照与调试用）
    ///
    /// 未编入并行后端（crate 特性 `parallel` 关闭）时恒为 `false`。
    parallel: bool,
    /// 成本探针出口（仅测量用，默认 `None`）
    probe: Option<Arc<Mutex<Vec<SearchProbe>>>>,
    /// 排序目标（默认纯均值；`Risk` 仅在 `Race` 分配下生效）
    objective: Objective,
    /// 风险上下文（`objective = Risk` 时必需；由调用方冻结后传入）
    risk_ctx: Option<RiskContext>,
}

impl<G: FlatSearchGame> FlatSearch<G>
where
    G::Action: Send + Sync + Clone,
{
    /// 创建搜索器
    pub fn new(config: SearchConfig) -> Self {
        Self {
            rollout_trainer: G::default_rollout_trainer(),
            config,
            strict_rollout: false,
            parallel: par::supported(),
            probe: None,
            objective: Objective::Mean,
            risk_ctx: None,
        }
    }

    /// 用默认配置创建搜索器
    pub fn default_search() -> Self {
        Self::new(SearchConfig::default())
    }

    /// 替换 rollout 基策
    ///
    /// 搜索出的分数是**对 rollout 基策的**动作价值，换掉它就是换掉整个教师；
    /// 换过基策的结果与旧基线不可比。
    pub fn with_rollout_trainer(mut self, trainer: G::RolloutTrainer) -> Self {
        self.rollout_trainer = trainer;
        self
    }

    /// 就地改写当前 rollout 基策（不整体替换，调用顺序无关）
    pub fn map_rollout_trainer(mut self, f: impl FnOnce(G::RolloutTrainer) -> G::RolloutTrainer) -> Self {
        let old = std::mem::replace(&mut self.rollout_trainer, G::default_rollout_trainer());
        self.rollout_trainer = f(old);
        self
    }

    /// 设置 rollout 失败时是否让整次搜索失败
    pub fn with_strict_rollout(mut self, strict: bool) -> Self {
        self.strict_rollout = strict;
        self
    }

    /// 设置是否并行执行 rollout（关闭后串行，结果与并行逐位一致）
    ///
    /// 未编入并行后端时（crate 特性 `parallel` 关闭）请求并行会被**降级为串行**；
    /// 当前构建是否编入并行后端见 [`parallel_supported`](super::parallel_supported)。
    pub fn with_parallel(mut self, parallel: bool) -> Self {
        self.parallel = parallel && par::supported();
        self
    }

    /// 当前是否走并行 rollout（未编入并行后端时恒为 `false`）
    pub fn is_parallel(&self) -> bool {
        self.parallel
    }

    /// 挂上成本探针出口（仅测量用；不改决策语义）
    pub fn with_probe(mut self, sink: Arc<Mutex<Vec<SearchProbe>>>) -> Self {
        self.probe = Some(sink);
        self
    }

    /// 摘出批次归约与探针部件（探针 `Arc` 克隆，未挂探针时为零成本）
    fn runtime(&self) -> RolloutRuntime {
        RolloutRuntime {
            parallel: self.parallel,
            strict: self.strict_rollout,
            probe: self.probe.clone(),
        }
    }

    /// 设置排序目标（`Risk` 需要配合 [`Self::with_risk_context`]）
    pub fn with_objective(mut self, objective: Objective) -> Self {
        self.objective = objective;
        self
    }

    /// 设置风险上下文（冻结值：运气 Z、剩余不确定度与门控）
    pub fn with_risk_context(mut self, ctx: RiskContext) -> Self {
        self.risk_ctx = Some(ctx);
        self
    }

    /// 搜索配置
    pub fn config(&self) -> &SearchConfig {
        &self.config
    }

    /// rollout 决策器
    pub fn rollout_trainer(&self) -> &G::RolloutTrainer {
        &self.rollout_trainer
    }

    /// 无终局观测的搜索入口（rollout 由闭包注入）
    pub fn search_with<F>(
        &self,
        game: &G,
        actions: &[G::Action],
        rng: &mut StdRng,
        rollout: F,
    ) -> Result<SearchOutput<G::Action>>
    where
        F: Fn(&G, &G::Action, u64) -> Result<f64> + Sync,
    {
        self.search_with_terminal(game, actions, rng, |g, a, seed| {
            Ok(RolloutOutcome {
                score: rollout(g, a, seed)?,
                terminal: NoTerminal,
            })
        })
    }

    /// 通用搜索入口：rollout 走通用路径，终局就地提取观测记录
    ///
    /// 剧本若有专属 rollout 路径（特殊动作分发、阶段重播种），改用
    /// [`Self::search_with_terminal`] 自行注入闭包。
    pub fn search<T, E>(
        &self,
        game: &G,
        actions: &[G::Action],
        rng: &mut StdRng,
        extract: E,
    ) -> Result<SearchOutput<G::Action, T::Stats>>
    where
        T: TerminalRecord,
        E: Fn(&G) -> T + Sync,
    {
        self.search_with_terminal(game, actions, rng, |g, a, seed| {
            self.simulate_common_extract(g, a, seed, seed, &extract)
        })
    }

    /// 通用搜索入口（带 SH 自定义排名器）：rollout 走通用路径，终局就地提取观测记录
    ///
    /// 当 `scheme` 为 [`SearchScheme::Ucb`] 时忽略 `ranker`，与 [`Self::search`] 行为一致。
    pub fn search_with_ranker<T, E, R>(
        &self,
        game: &G,
        actions: &[G::Action],
        rng: &mut StdRng,
        extract: E,
        ranker: R,
    ) -> Result<SearchOutput<G::Action, T::Stats>>
    where
        T: TerminalRecord,
        E: Fn(&G) -> T + Sync,
        R: FnMut(&ShRoundView<'_, T::Stats>) -> Result<ShRanking>,
    {
        self.search_with_terminal_and_ranker(
            game,
            actions,
            rng,
            |g, a, seed| self.simulate_common_extract(g, a, seed, seed, &extract),
            Some(ranker),
        )
    }

    /// 带终局多维记录的搜索入口（候选为动作列表）
    ///
    /// 与 [`Self::search_with`] 共用同一份实现（只差闭包多返回一个终局记录）：
    /// 候选分配、CRN 种子、失败处理与排序口径不会分叉。终局记录不参与中选判定。
    pub fn search_with_terminal<F, T>(
        &self,
        game: &G,
        actions: &[G::Action],
        rng: &mut StdRng,
        rollout: F,
    ) -> Result<SearchOutput<G::Action, T::Stats>>
    where
        T: TerminalRecord,
        F: Fn(&G, &G::Action, u64) -> Result<RolloutOutcome<T>> + Sync,
    {
        self.search_with_terminal_and_ranker(
            game,
            actions,
            rng,
            rollout,
            None::<fn(&ShRoundView<'_, T::Stats>) -> Result<ShRanking>>,
        )
    }

    /// 索引候选搜索入口（候选不是 [`G::Action`] 时用）
    ///
    /// 候选只以 `0..num_candidates` 的下标参与分配与排序，`rollout` 收到下标后自行解释
    /// （事件选项、计划项等）。返回的 `actions` 字段即下标列表，与各结果逐项对齐。
    pub fn search_indices<F>(
        &self,
        game: &G,
        num_candidates: usize,
        rng: &mut StdRng,
        rollout: F,
    ) -> Result<SearchOutput<usize>>
    where
        F: Fn(&G, usize, u64) -> Result<f64> + Sync,
    {
        self.search_indices_with_terminal(game, num_candidates, rng, |g, idx, seed| {
            Ok(RolloutOutcome {
                score: rollout(g, idx, seed)?,
                terminal: NoTerminal,
            })
        })
    }

    /// 索引候选搜索入口（带终局多维记录）
    pub fn search_indices_with_terminal<F, T>(
        &self,
        game: &G,
        num_candidates: usize,
        rng: &mut StdRng,
        rollout: F,
    ) -> Result<SearchOutput<usize, T::Stats>>
    where
        T: TerminalRecord,
        F: Fn(&G, usize, u64) -> Result<RolloutOutcome<T>> + Sync,
    {
        self.search_indices_with_terminal_and_ranker(
            game,
            num_candidates,
            rng,
            rollout,
            None::<fn(&ShRoundView<'_, T::Stats>) -> Result<ShRanking>>,
        )
    }

    /// 带终局多维记录与可选 SH 自定义排名器的搜索入口（候选为动作列表）
    ///
    /// 当 `scheme` 为 [`SearchScheme::Ucb`] 时忽略 `ranker`，走既有 UCB / 均匀分配路径（逐位不变）；
    /// 当 `scheme` 为 [`SearchScheme::Sh`] 时，每轮结束后在主线程调用 `ranker` 对存活集排序。
    pub fn search_with_terminal_and_ranker<F, T, R>(
        &self,
        game: &G,
        actions: &[G::Action],
        rng: &mut StdRng,
        rollout: F,
        ranker: Option<R>,
    ) -> Result<SearchOutput<G::Action, T::Stats>>
    where
        T: TerminalRecord,
        F: Fn(&G, &G::Action, u64) -> Result<RolloutOutcome<T>> + Sync,
        R: FnMut(&ShRoundView<'_, T::Stats>) -> Result<ShRanking>,
    {
        let core = self.search_indices_with_terminal_and_ranker(
            game,
            actions.len(),
            rng,
            |g, idx, seed| rollout(g, &actions[idx], seed),
            ranker,
        )?;
        Ok(SearchOutput {
            actions: actions.to_vec(),
            action_results: core.action_results,
            terminal_results: core.terminal_results,
            best_action_idx: core.best_action_idx,
            radical_factor: core.radical_factor,
            ordered_rollouts: core.ordered_rollouts,
        })
    }

    /// 索引候选的搜索内核（分配、CRN、失败处理与排序的唯一实现）
    pub fn search_indices_with_terminal_and_ranker<F, T, R>(
        &self,
        game: &G,
        num_candidates: usize,
        rng: &mut StdRng,
        rollout: F,
        ranker: Option<R>,
    ) -> Result<SearchOutput<usize, T::Stats>>
    where
        T: TerminalRecord,
        F: Fn(&G, usize, u64) -> Result<RolloutOutcome<T>> + Sync,
        R: FnMut(&ShRoundView<'_, T::Stats>) -> Result<ShRanking>,
    {
        let root = self.begin_search(game, num_candidates, rng)?;
        let seeds = &root.seeds;
        let radical_factor = root.radical_factor;
        // rollout 期间静默诊断输出（RAII，Err 提前返回同样恢复）
        let _diag_guard = DiagGuard::suppress();
        let record = self.config.record_ordered_rollouts;

        let (out, probe_counts, sh_rounds) = match self.config.scheme {
            SearchScheme::Ucb => {
                let collected = if self.config.use_ucb {
                    #[cfg(feature = "audit-arms")]
                    {
                        self.search_ucb(game, num_candidates, radical_factor, seeds, &rollout)?
                    }
                    #[cfg(not(feature = "audit-arms"))]
                    {
                        bail!(
                            "分配方案 ucb 未编入本构建（需 --features audit-arms）；生产请用 Race，或 use_ucb = false 的均匀分配"
                        );
                    }
                } else {
                    self.search_uniform(game, num_candidates, seeds, &rollout)?
                };

                // 某候选一次都没跑成功时统计全空，继续用下去等于拿垃圾数据排序
                for (i, acc) in collected.iter().enumerate() {
                    if acc.score.count() == 0 {
                        bail!("候选动作 {i} 的全部 rollout 均失败，搜索结果不可用");
                    }
                }

                let probe_counts: Option<ProbeCounts> = self.probe.as_ref().map(|_| ProbeCounts {
                    planned: collected.iter().map(|acc| acc.planned).collect(),
                    succeeded: collected.iter().map(|acc| acc.score.count() as usize).collect(),
                    failed: collected.iter().map(|acc| acc.failed).collect(),
                });
                let mut action_results = Vec::with_capacity(collected.len());
                let mut terminal_results = Vec::with_capacity(collected.len());
                let mut per_candidate = if record {
                    Some(Vec::with_capacity(collected.len()))
                } else {
                    None
                };
                for acc in collected {
                    action_results.push(acc.score);
                    terminal_results.push(acc.terminal);
                    if let Some(ref mut rows) = per_candidate {
                        rows.push(acc.ordered.unwrap_or_default());
                    }
                }

                let mut out = SearchOutput::with_terminals(
                    (0..num_candidates).collect(),
                    action_results,
                    terminal_results,
                    radical_factor,
                );
                if let Some(per_candidate) = per_candidate {
                    out.ordered_rollouts = Some(OrderedRollouts {
                        root_seed: seeds.root(),
                        per_candidate,
                    });
                }
                (out, probe_counts, Vec::new())
            }
            SearchScheme::Sh { target_n, eliminate_z, final_z } => {
                #[cfg(not(feature = "audit-arms"))]
                {
                    let _ = (target_n, eliminate_z, final_z);
                    let _ = ranker;
                    bail!("分配方案 sh 未编入本构建（需 --features audit-arms）");
                }
                #[cfg(feature = "audit-arms")]
                {
                    let params = ShParams { target_n, eliminate_z, final_z };
                    let outcome =
                        self.search_sh(game, num_candidates, radical_factor, seeds, &rollout, params, ranker)?;
                    let probe_counts = self.probe.as_ref().map(|_| ProbeCounts {
                        planned: outcome.planned,
                        succeeded: outcome.action_results.iter().map(|r| r.count() as usize).collect(),
                        failed: outcome.failed,
                    });
                    let mut out = SearchOutput::with_terminals_and_best(
                        (0..num_candidates).collect(),
                        outcome.action_results,
                        outcome.terminal_results,
                        radical_factor,
                        outcome.best_action_idx,
                    )?;
                    if record {
                        out.ordered_rollouts = Some(OrderedRollouts {
                            root_seed: seeds.root(),
                            per_candidate: outcome.ordered_scores,
                        });
                    }
                    (out, probe_counts, outcome.sh_rounds)
                }
            }
            SearchScheme::Race => {
                // 旧入口沿用搜索器预配的上下文；没有上下文时保持纯均值。
                let risk = match (&self.objective, self.risk_ctx) {
                    (Objective::Risk(config), Some(context)) => Some((config, context)),
                    _ => None,
                };
                let primed = RacePrimed::start(
                    self.runtime(),
                    game,
                    num_candidates,
                    root,
                    rollout,
                    self.config.search_n.max(1),
                    self.config.record_ordered_rollouts,
                )?;
                return Ok(primed.finish(risk)?.output);
            }
        };

        self.runtime().emit_probe(
            game.turn() as usize,
            &root,
            probe_counts,
            out.best_action_idx,
            sh_rounds,
        );
        Ok(out)
    }

    /// 采样 Race 首轮并保序归约，剔除零成功候选后暂停在统计淘汰前。
    ///
    /// 候选以原始下标传入 rollout；所有候选的同序号 rollout 共用同一 CRN 种子。
    /// 仅在 Race 方案下可用。开始采样时从决策 RNG 取一字，续跑不再访问 RNG。
    pub fn sample_race_first<'a, F, T>(
        &'a self,
        game: &'a G,
        num_candidates: usize,
        rng: &mut StdRng,
        rollout: F,
    ) -> Result<RacePrimed<'a, G, F, T>>
    where
        T: TerminalRecord,
        F: Fn(&G, usize, u64) -> Result<RolloutOutcome<T>> + Sync,
    {
        ensure!(self.config.scheme == SearchScheme::Race, "首轮暂停仅支持 Race 分配方案");
        let root = self.begin_search(game, num_candidates, rng)?;
        let _diag_guard = DiagGuard::suppress();
        RacePrimed::start(
            self.runtime(),
            game,
            num_candidates,
            root,
            rollout,
            self.config.search_n.max(1),
            self.config.record_ordered_rollouts,
        )
    }

    fn begin_search(&self, game: &G, num_candidates: usize, rng: &mut StdRng) -> Result<SearchRoot> {
        if num_candidates == 0 {
            bail!("没有可用动作");
        }
        ensure!(
            G::SUPPORTS_TRUNCATED_LEAF || self.config.max_depth == 0,
            "本剧本没有 leaf 估值器，max_depth 必须为 0（当前 {}）",
            self.config.max_depth
        );

        let radical_factor = self.compute_radical_factor(game);
        // 本次搜索的 rollout 种子表：所有候选共享，由传入 rng 派生（可复现性入口）
        let seeds = RolloutSeeds::from_rng(rng);
        // 阶段键只求值一次：探针与重播种共用同一值，避免「挂探针会改变行为」
        let stage_key = game.crn_stage_key();
        debug!(
            "[回合 {}] 开始搜索: {} 个动作, search_n={}, max_depth={}, radical_factor={:.1}, scheme={:?}, ucb={}, 根种子={:#018x}",
            game.turn(),
            num_candidates,
            self.config.search_n,
            self.config.max_depth,
            radical_factor,
            self.config.scheme,
            self.config.use_ucb,
            seeds.root()
        );

        Ok(SearchRoot {
            seeds,
            radical_factor,
            stage_key,
            probe_started: self.probe.as_ref().map(|_| Instant::now()),
        })
    }

    /// 单次 rollout，并在终局就地提取观测记录
    ///
    /// `extract` 在**终局局面尚存活时**调用：局面跑完即弃，多维事实无法事后补取。
    /// 决策 RNG 与规则层 `rule_master` 分开传入，生产路径两者相同。
    pub fn simulate_common_extract<T, E>(
        &self,
        game: &G,
        action: &G::Action,
        decision_seed: u64,
        rule_master: u64,
        extract: E,
    ) -> Result<RolloutOutcome<T>>
    where
        T: TerminalRecord,
        E: Fn(&G) -> T,
    {
        let rng = &mut StdRng::seed_from_u64(decision_seed);
        let mut sim_game = game.fork_for_rollout(rule_master);
        // 必须走剧本的真实对局路径，不能用通用 apply_action 顶替
        sim_game.apply_root_action(action, rng)?;
        // 根动作可能停在阶段中途（如教诲分配），由剧本补完剩余阶段逻辑
        sim_game.finish_root_stage(action, &self.rollout_trainer, rng)?;
        while sim_game.next() {
            sim_game.run_stage(&self.rollout_trainer, rng)?;
        }
        sim_game.on_simulation_end(&self.rollout_trainer, rng)?;
        Ok(RolloutOutcome {
            score: sim_game.search_score(self.config.pt_favor_rate)?,
            terminal: extract(&sim_game),
        })
    }

    /// 双种子 rollout：决策 RNG 与规则层 `rule_master` 可分开
    ///
    /// 生产路径 [`Self::simulate_common`] 传入相同的两个值，保持既有 CRN。
    pub fn simulate_common_with_seeds(
        &self,
        game: &G,
        action: &G::Action,
        decision_seed: u64,
        rule_master: u64,
    ) -> Result<f64> {
        Ok(self
            .simulate_common_extract(game, action, decision_seed, rule_master, |_| NoTerminal)?
            .score)
    }

    /// 通用单次 rollout：执行动作后跑到终局
    ///
    /// 决策 RNG 与规则层 `rule_master` 使用同一 `seed`（生产 CRN：各候选第 j 次
    /// rollout 共享 `seed_at(j)`）。对照实验请走 [`Self::simulate_common_with_seeds`]。
    pub fn simulate_common(&self, game: &G, action: &G::Action, seed: u64) -> Result<f64> {
        self.simulate_common_with_seeds(game, action, seed, seed)
    }

    /// 计算激进度因子（确定式，无随机性）
    ///
    /// `(剩余回合 / 总回合)^0.5 × 上限`，总回合取 `max_turn() + 1`（78 回合下与既有
    /// 基准逐位一致；直接用 `max_turn()` 会让全表偏移并改变近似平局的决策）。
    fn compute_radical_factor(&self, game: &G) -> f64 {
        let total = game.max_turn() as usize + 1;
        let remain = total.saturating_sub(game.turn() as usize) as f64;
        (remain / total as f64).powf(0.5) * self.config.radical_factor_max
    }

    /// 均匀分配搜索：每个候选都从 rollout 0 开始，天然完全配对
    fn search_uniform<F, T>(
        &self,
        game: &G,
        num_candidates: usize,
        seeds: &RolloutSeeds,
        rollout: &F,
    ) -> Result<Vec<CandidateAccum<T::Stats>>>
    where
        T: TerminalRecord,
        F: Fn(&G, usize, u64) -> Result<RolloutOutcome<T>> + Sync,
    {
        let n = self.config.search_n;
        let record = self.config.record_ordered_rollouts;
        let run = |candidate: usize| -> Result<CandidateAccum<T::Stats>> {
            let mut acc = CandidateAccum::<T::Stats>::new(record);
            self.simulate_many(game, candidate, n, seeds, 0, &mut acc, rollout, "")?;
            Ok(acc)
        };

        let collected: Vec<CandidateAccum<T::Stats>> = if self.parallel {
            par::try_map_range(num_candidates, run)?
        } else {
            (0..num_candidates).map(run).collect::<Result<Vec<_>>>()?
        };

        Self::warn_failures(&collected, "均匀分配");
        Ok(collected)
    }

    /// UCB 动态分配搜索
    ///
    /// `search_value = value + cpuct × expected_stdev × sqrt(total_n) / n`。
    /// 分配决策是串行的（保确定性），每组模拟内部可并行。
    #[cfg(feature = "audit-arms")]
    fn search_ucb<F, T>(
        &self,
        game: &G,
        num_candidates: usize,
        radical_factor: f64,
        seeds: &RolloutSeeds,
        rollout: &F,
    ) -> Result<Vec<CandidateAccum<T::Stats>>>
    where
        T: TerminalRecord,
        F: Fn(&G, usize, u64) -> Result<RolloutOutcome<T>> + Sync,
    {
        let num_actions = num_candidates;
        let record = self.config.record_ordered_rollouts;
        ensure!(
            self.config.search_group_size > 0,
            "search_group_size 不能为 0（UCB 分配会死循环）"
        );
        // 首组不得越过 search_n：只收紧本函数的局部步长，不改配置对象
        let group_size = self.config.search_group_size.min(self.config.search_n).max(1);

        // 种子偏移用**计划**次数而非成功次数：后者会因失败而少计，导致同一 rollout
        // 序号在不同候选上错位，破坏配对
        let mut planned = vec![group_size; num_actions];

        let run_initial = |candidate: usize| -> Result<CandidateAccum<T::Stats>> {
            let mut acc = CandidateAccum::<T::Stats>::new(record);
            self.simulate_many(game, candidate, group_size, seeds, 0, &mut acc, rollout, "")?;
            Ok(acc)
        };
        let mut collected: Vec<CandidateAccum<T::Stats>> = if self.parallel {
            par::try_map_range(num_candidates, run_initial)?
        } else {
            (0..num_candidates).map(run_initial).collect::<Result<Vec<_>>>()?
        };

        let mut total_n = (group_size * num_actions) as f64;

        loop {
            // 终止判据用计划次数：用成功次数会在稳定失败时死循环
            let max_planned = planned.iter().copied().max().unwrap_or(0);
            if max_planned >= self.config.search_n {
                break;
            }
            let best_action_idx = self.select_ucb_action(&collected, radical_factor, total_n);
            // 该候选已计划 offset 次，本组取 seeds[offset..offset+group_size]：两个候选
            // 在 0..min(n_a, n_b) 上完全配对（不等样本数下 CRN 的标准做法）
            let offset = planned[best_action_idx];
            self.simulate_many(
                game,
                best_action_idx,
                group_size,
                seeds,
                offset,
                &mut collected[best_action_idx],
                rollout,
                "[UCB]",
            )?;
            planned[best_action_idx] += group_size;
            total_n += group_size as f64;
        }

        Self::warn_failures(&collected, "UCB");
        Ok(collected)
    }

    /// 按 UCB 公式选下一个要搜索的候选（平局取最小下标，与历史行为一致）
    #[cfg(feature = "audit-arms")]
    fn select_ucb_action<D>(&self, collected: &[CandidateAccum<D>], radical_factor: f64, total_n: f64) -> usize {
        let sqrt_total = total_n.sqrt();
        let cpuct = self.config.search_cpuct;
        // 探索项的量纲：`expected_search_stdev > 0` 用配置常数；`0` 用**本次搜索实测的
        // 合并样本标准差**。评分标准差随剩余回合大幅变化（下游实测早期约 3300、末期约
        // 900），单一常数必然在其中一端错配；实测口径让探索项与当前分数尺度同步。
        let expected_stdev = if self.config.expected_search_stdev > 0.0 {
            self.config.expected_search_stdev
        } else {
            pooled_stdev(collected)
        };

        let mut best_idx = 0;
        let mut best_search_value = f64::NEG_INFINITY;
        for (i, acc) in collected.iter().enumerate() {
            let n = acc.score.count() as f64;
            if n == 0.0 {
                // 未搜索的动作优先级最高
                return i;
            }
            let value = acc.score.weighted_mean(radical_factor);
            let delta = cpuct * expected_stdev * sqrt_total / n;
            let search_value = value + delta;
            if search_value > best_search_value {
                best_search_value = search_value;
                best_idx = i;
            }
        }
        best_idx
    }

    /// 固定组 CRN 配对 Successive Halving / Racing 搜索
    ///
    /// 每轮所有存活候选共享同一段 `seeds[offset..offset+g]`，终局只在同 `n` 的存活候选间裁决，
    /// 彻底避免不等样本数终局比较带来的倒挂。
    #[allow(clippy::too_many_arguments)]
    #[cfg(feature = "audit-arms")]
    fn search_sh<F, T, R>(
        &self,
        game: &G,
        num_candidates: usize,
        radical_factor: f64,
        seeds: &RolloutSeeds,
        rollout: &F,
        params: ShParams,
        mut ranker: Option<R>,
    ) -> Result<ShOutcome<T::Stats>>
    where
        T: TerminalRecord,
        F: Fn(&G, usize, u64) -> Result<RolloutOutcome<T>> + Sync,
        R: FnMut(&ShRoundView<'_, T::Stats>) -> Result<ShRanking>,
    {
        ensure!(params.target_n > 0, "SH target_n 必须大于 0");
        ensure!(
            params.eliminate_z.is_finite() && params.eliminate_z >= 0.0,
            "SH eliminate_z 必须为有限非负数（当前 {}）",
            params.eliminate_z
        );
        ensure!(
            params.final_z.is_finite() && params.final_z >= 0.0,
            "SH final_z 必须为有限非负数（当前 {}）",
            params.final_z
        );

        let num_actions = num_candidates;
        let mut action_results: Vec<ActionResult> = (0..num_actions).map(|_| ActionResult::new()).collect();
        let mut terminal_results: Vec<T::Stats> = (0..num_actions).map(|_| T::Stats::default()).collect();
        let mut ordered_scores: Vec<Vec<Option<f64>>> = (0..num_actions).map(|_| Vec::new()).collect();
        let mut planned = vec![0usize; num_actions];
        let mut failed = vec![0usize; num_actions];

        // 单候选：直接跑 target_n 次，不做淘汰
        if num_actions == 1 {
            let outcomes = self.simulate_batch(game, 0, params.target_n, seeds, 0, rollout);
            planned[0] += params.target_n;
            self.runtime().apply_batch(
                "SH",
                0,
                0,
                outcomes,
                &mut action_results[0],
                &mut terminal_results[0],
                &mut ordered_scores[0],
                &mut failed[0],
            )?;
            if action_results[0].count() == 0 {
                bail!("候选动作 0 的全部 rollout 均失败，搜索结果不可用");
            }
            warn_rollout_failures(failed[0], "SH");
            return Ok(ShOutcome {
                action_results,
                terminal_results,
                ordered_scores,
                planned,
                failed,
                best_action_idx: 0,
                sh_rounds: vec![vec![0]],
            });
        }

        let (rounds, group_size) = if num_actions == 2 {
            (1, params.target_n)
        } else {
            let align = self.config.search_group_size.max(1);
            let r = ceil_log2(num_actions);
            let raw_g = (params.target_n / r).max(1);
            let g = if raw_g >= align { (raw_g / align) * align } else { raw_g };
            (r, g)
        };
        let final_min_n = rounds.saturating_mul(group_size);
        let max_rounds = rounds.saturating_add(2);

        let mut alive: Vec<usize> = (0..num_actions).collect();
        let mut n_planned = 0usize;
        let mut round = 0usize;
        let mut incumbent: Option<usize> = None;
        let mut sh_rounds: Vec<Vec<usize>> = Vec::new();
        let best_action_idx: usize;

        loop {
            let offset = n_planned;
            let batches: Vec<Vec<Result<RolloutOutcome<T>>>> = if self.parallel {
                par::try_map_range(alive.len(), |i| {
                    Ok(self.simulate_batch(game, alive[i], group_size, seeds, offset, rollout))
                })?
            } else {
                alive
                    .iter()
                    .map(|&idx| self.simulate_batch(game, idx, group_size, seeds, offset, rollout))
                    .collect()
            };
            for (&idx, outcomes) in alive.iter().zip(batches) {
                planned[idx] += group_size;
                self.runtime().apply_batch(
                    "SH",
                    idx,
                    offset,
                    outcomes,
                    &mut action_results[idx],
                    &mut terminal_results[idx],
                    &mut ordered_scores[idx],
                    &mut failed[idx],
                )?;
            }
            n_planned += group_size;

            // 剔除本轮后仍零成功的存活候选；全部失败则报错
            alive.retain(|&idx| action_results[idx].count() > 0);
            if alive.is_empty() {
                bail!("所有存活候选动作的 rollout 均失败，搜索结果不可用");
            }
            if let Some(inc) = incumbent
                && !alive.contains(&inc)
            {
                incumbent = None;
            }
            if alive.len() == 1 {
                sh_rounds.push(alive.clone());
                best_action_idx = alive[0];
                break;
            }

            let ranking = match ranker.as_mut() {
                Some(f) => {
                    let view = ShRoundView {
                        round,
                        n_planned,
                        alive: &alive,
                        action_results: &action_results,
                        terminal_results: &terminal_results,
                        ordered_scores: &ordered_scores,
                        radical_factor,
                    };
                    let r = f(&view)?;
                    validate_sh_permutation(&alive, &r.ordered_alive, num_actions)?;
                    r
                }
                None => default_sh_ranking(&alive, &action_results, radical_factor),
            };

            let ordered = ranking.ordered_alive;
            if ordered.len() > 2 {
                let base_keep = ordered.len().div_ceil(2);
                let mut keep = base_keep;
                if ranking.apply_mean_racing_guards
                    && params.eliminate_z > 0.0
                    && n_planned < params.target_n
                    && round + 1 < max_rounds
                {
                    while keep + 1 < ordered.len() {
                        let prev = ordered[keep - 1];
                        let next = ordered[keep];
                        let gap = (action_results[prev].weighted_mean(radical_factor)
                            - action_results[next].weighted_mean(radical_factor))
                        .abs();
                        let indep_se = action_se(&action_results[prev]).hypot(action_se(&action_results[next]));
                        if gap < params.eliminate_z * indep_se {
                            keep += 1;
                        } else {
                            break;
                        }
                    }
                }
                if n_planned >= params.target_n || round + 1 >= max_rounds {
                    keep = base_keep;
                }
                alive = ordered[..keep].to_vec();
                incumbent = Some(alive[0]);
                sh_rounds.push(alive.clone());
                round += 1;
                continue;
            }

            // 恰好 2 名存活者
            alive = ordered;
            sh_rounds.push(alive.clone());
            if round + 1 < rounds && n_planned < final_min_n {
                incumbent = Some(alive[0]);
                round += 1;
                continue;
            }

            let leader = alive[0];
            best_action_idx = if !ranking.apply_mean_racing_guards {
                leader
            } else if let Some(inc) = incumbent
                && inc != leader
                && params.final_z > 0.0
            {
                let (pair_count, mean_d, paired_se) = race_paired_diff(&ordered_scores[leader], &ordered_scores[inc]);
                if pair_count > 0 && mean_d > 0.0 && mean_d >= params.final_z * paired_se {
                    leader
                } else {
                    inc
                }
            } else {
                leader
            };
            break;
        }

        let total_failed: usize = failed.iter().sum();
        warn_rollout_failures(total_failed, "SH");

        Ok(ShOutcome {
            action_results,
            terminal_results,
            ordered_scores,
            planned,
            failed,
            best_action_idx,
            sh_rounds,
        })
    }

    /// 对单个候选保序执行一批 `n` 次 rollout（供 SH 轮次并行调度复用）
    #[cfg(feature = "audit-arms")]
    fn simulate_batch<F, T>(
        &self,
        game: &G,
        candidate: usize,
        n: usize,
        seeds: &RolloutSeeds,
        offset: usize,
        rollout: &F,
    ) -> Vec<Result<RolloutOutcome<T>>>
    where
        T: TerminalRecord,
        F: Fn(&G, usize, u64) -> Result<RolloutOutcome<T>> + Sync,
    {
        let run_one = |k: usize| rollout(game, candidate, seeds.seed_at(offset + k));
        if self.parallel {
            par::map_range(n, run_one)
        } else {
            (0..n).map(run_one).collect()
        }
    }

    /// 对同一候选执行 `n` 次 rollout，保序收集后累加进 `acc`
    ///
    /// 第 k 次取 `seeds.seed_at(offset + k)` 播种。并行收集必须保序、逐项累加：
    /// 顺序变化会改变浮点求和顺序，让所有历史基准失效。
    // 参数多但每个都是独立引用，聚成结构体只会在热路径上多一层间接；保持签名直观
    #[allow(clippy::too_many_arguments)]
    fn simulate_many<F, T>(
        &self,
        game: &G,
        candidate: usize,
        n: usize,
        seeds: &RolloutSeeds,
        offset: usize,
        acc: &mut CandidateAccum<T::Stats>,
        rollout: &F,
        log_context: &str,
    ) -> Result<()>
    where
        T: TerminalRecord,
        F: Fn(&G, usize, u64) -> Result<RolloutOutcome<T>> + Sync,
    {
        // 只在挂了探针时记账：关闭时这里是每组一次的分支，而非每条 rollout
        if self.probe.is_some() {
            acc.planned += n;
        }
        let run_one = |k: usize| rollout(game, candidate, seeds.seed_at(offset + k));
        let outcomes: Vec<Result<RolloutOutcome<T>>> = if self.parallel {
            par::map_range(n, run_one)
        } else {
            (0..n).map(run_one).collect()
        };
        for (k, outcome) in outcomes.into_iter().enumerate() {
            let idx = offset + k;
            match outcome {
                Ok(v) => acc.push(idx, &v),
                Err(e) => {
                    if self.strict_rollout {
                        return Err(e).with_context(|| format!("rollout {idx} 失败（strict_rollout 已开启）"));
                    }
                    debug!("[搜索]{log_context} rollout {idx} 失败: {e}");
                    acc.failed += 1;
                    acc.ensure_ordered_slot(idx);
                }
            }
        }
        Ok(())
    }

    /// 汇总 rollout 失败次数并告警
    ///
    /// 不中断搜索（避免偶发失败拖垮实时通道层），但必须在日志里留下痕迹：
    /// 静默丢弃会把「跑失败」混同于「跑出来分低」。
    fn warn_failures<D>(collected: &[CandidateAccum<D>], stage: &str) {
        let total_failed: usize = collected.iter().map(|acc| acc.failed).sum();
        warn_rollout_failures(total_failed, stage);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use rand::RngCore;

    use super::race::RACE_INIT_N;
    use super::*;
    use crate::game::Game;
    use crate::game::base::BaseAction;
    use crate::game::base::basic::{BasicAction, BasicGame};
    #[cfg(feature = "audit-arms")]
    use crate::search::NoTerminalStats;
    use crate::search::objective::{RiskConfig, RiskGate};
    use crate::testutil;

    crate::define_terminal_record!(
        /// 测试用终局记录
        StubTerminal,
        /// 测试用终局统计
        StubTerminalStats {
            seed_low => { key: "seed_low", label: "种子低位", unit: "flag" },
        }
    );

    /// 桩基数：只由动作**身份**决定，与候选下标无关——候选顺序因此不影响统计
    fn stub_base(action: &BasicAction) -> f64 {
        match action.0 {
            BaseAction::Train(i) => 1000.0 * (i as f64 + 1.0),
            BaseAction::Race => 100.0,
            BaseAction::Sleep => 200.0,
            BaseAction::FriendOuting => 300.0,
            BaseAction::NormalOuting => 400.0,
            BaseAction::Clinic => 500.0,
        }
    }

    /// 桩分数：动作身份 + rollout 种子扰动，便于逐位核对 CRN 与统计
    fn stub_score(action: &BasicAction, seed: u64) -> f64 {
        stub_base(action) + (seed % 997) as f64
    }

    /// 搜索串行锁句柄（说明见 `testutil::SEARCH_SERIAL`：guard 是进程级开关，防并行互踩）
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        crate::testutil::SEARCH_SERIAL
            .lock()
            .unwrap_or_else(|err| err.into_inner())
    }

    /// 用桩 rollout 跑一次搜索（串行，避免线程调度影响桩计数）
    fn run_stub(cfg: SearchConfig, seed: u64) -> Result<SearchOutput<BasicAction>> {
        let game = testutil::basic_game()?;
        let actions = game.list_actions()?;
        let mut rng = StdRng::seed_from_u64(seed);
        let fs = FlatSearch::<BasicGame>::new(cfg).with_parallel(false);
        fs.search_with(&game, &actions, &mut rng, |_g, a, s| Ok(stub_score(a, s)))
    }

    /// 层1：同种子可复现（中选下标与各候选统计逐项一致）
    #[test]
    fn test_search_reproducible() -> Result<()> {
        let _serial = serial();
        let cfg = SearchConfig::default().with_ucb(false).with_search_n(8);
        let a = run_stub(cfg.clone(), 7)?;
        let b = run_stub(cfg, 7)?;
        assert_eq!(a.best_action_idx, b.best_action_idx);
        assert_eq!(a.action_results.len(), b.action_results.len());
        for (x, y) in a.action_results.iter().zip(b.action_results.iter()) {
            assert_eq!(x.count(), y.count());
            assert_eq!(x.mean(), y.mean());
            assert_eq!(x.weighted_mean(a.radical_factor), y.weighted_mean(b.radical_factor));
        }
        Ok(())
    }

    /// 层1：换种子必须换到不同的随机未来（否则种子形同虚设）
    #[test]
    fn test_seed_actually_used() -> Result<()> {
        let _serial = serial();
        let cfg = SearchConfig::default().with_ucb(false).with_search_n(8);
        let a = run_stub(cfg.clone(), 1)?;
        let b = run_stub(cfg, 2)?;
        let changed = a
            .action_results
            .iter()
            .zip(b.action_results.iter())
            .any(|(x, y)| x.mean() != y.mean());
        assert!(changed, "桩分数依赖 rollout 种子，换入口种子后各候选均分不应完全相同");
        Ok(())
    }

    /// 层1：均匀分配下候选顺序不影响各动作统计（每候选独立取 seeds[0..n]）
    #[test]
    fn test_action_order_invariance() -> Result<()> {
        let _serial = serial();
        let cfg = SearchConfig::default().with_ucb(false).with_search_n(6);
        let game = testutil::basic_game()?;
        let actions = game.list_actions()?;
        let mut rev = actions.clone();
        rev.reverse();

        let run = |acts: &[BasicAction]| -> Result<SearchOutput<BasicAction>> {
            let mut rng = StdRng::seed_from_u64(11);
            let fs = FlatSearch::<BasicGame>::new(cfg.clone()).with_parallel(false);
            fs.search_with(&game, acts, &mut rng, |_g, a, s| Ok(stub_score(a, s)))
        };
        let fwd = run(&actions)?;
        let bwd = run(&rev)?;
        for (i, action) in actions.iter().enumerate() {
            let j = rev.iter().position(|x| x == action).unwrap_or(0);
            assert_eq!(
                fwd.action_results[i].mean(),
                bwd.action_results[j].mean(),
                "动作 {action:?} 的均分不应随候选顺序变化"
            );
        }
        assert_eq!(
            fwd.actions[fwd.best_action_idx], bwd.actions[bwd.best_action_idx],
            "中选动作不随候选顺序变化"
        );
        Ok(())
    }

    /// 层1：有序原始分按 rollout 序号对齐，且各候选共享同一张 CRN 种子表
    #[test]
    fn test_ordered_rollouts_align_with_crn() -> Result<()> {
        let _serial = serial();
        let cfg = SearchConfig::default()
            .with_ucb(false)
            .with_search_n(4)
            .with_record_ordered_rollouts(true);
        let game = testutil::basic_game()?;
        let actions = game.list_actions()?;
        let mut rng = StdRng::seed_from_u64(3);
        let fs = FlatSearch::<BasicGame>::new(cfg).with_parallel(false);
        let out = fs.search_with(&game, &actions, &mut rng, |_g, a, s| Ok(stub_score(a, s)))?;

        let ordered = out.ordered_rollouts.as_ref().expect("已开启有序原始分");
        let seeds = RolloutSeeds::from_root(ordered.root_seed);
        assert_eq!(ordered.per_candidate.len(), actions.len());
        for (i, row) in ordered.per_candidate.iter().enumerate() {
            assert_eq!(row.len(), 4);
            for (k, got) in row.iter().enumerate() {
                assert_eq!(
                    *got,
                    Some(stub_score(&actions[i], seeds.seed_at(k))),
                    "候选 {i} 第 {k} 次 rollout 的种子未与 CRN 对齐"
                );
            }
        }
        Ok(())
    }

    /// 层1：均匀分配的预算与探针计数（每候选恰好 search_n 次）
    #[test]
    fn test_uniform_budget_and_probe() -> Result<()> {
        let _serial = serial();
        let n = 5;
        let cfg = SearchConfig::default().with_ucb(false).with_search_n(n);
        let game = testutil::basic_game()?;
        let actions = game.list_actions()?;
        let sink = Arc::new(Mutex::new(Vec::new()));
        let mut rng = StdRng::seed_from_u64(21);
        let fs = FlatSearch::<BasicGame>::new(cfg)
            .with_parallel(false)
            .with_probe(sink.clone());
        let _out = fs.search_with(&game, &actions, &mut rng, |_g, a, s| Ok(stub_score(a, s)))?;

        let probes = sink.lock().expect("探针锁");
        assert_eq!(probes.len(), 1);
        let probe = &probes[0];
        assert!(probe.planned.iter().all(|&p| p == n));
        assert!(probe.succeeded.iter().all(|&s| s == n));
        assert!(probe.failed.iter().all(|&f| f == 0));
        assert_eq!(probe.total_planned(), n * actions.len());
        assert_eq!(probe.turn, game.turn() as usize);
        assert_eq!(probe.stage_key, game.crn_stage_key());
        Ok(())
    }

    /// 层1：Racing 的 Z 阈值阶梯与配对差分公式
    #[test]
    fn race_z_threshold_and_paired_diff_math() {
        assert_eq!(race_z_threshold(64), 3.5);
        assert_eq!(race_z_threshold(127), 3.5);
        assert_eq!(race_z_threshold(128), 3.25);
        assert_eq!(race_z_threshold(255), 3.25);
        assert_eq!(race_z_threshold(256), 3.0);
        assert_eq!(race_z_threshold(1023), 3.0);
        assert_eq!(race_z_threshold(1024), 2.75);

        let a = vec![Some(100.0), Some(110.0), None, Some(120.0), Some(130.0)];
        let b = vec![Some(90.0), Some(102.0), Some(99.0), Some(108.0), Some(120.0)];
        let (n, mean, se) = race_paired_diff(&a, &b);
        assert_eq!(n, 4);
        assert!((mean - 10.0).abs() < 1e-12);
        assert!((se - (2.0_f64 / 3.0).sqrt()).abs() < 1e-12);
    }

    #[test]
    fn race_paused_view_preserves_all_candidates_at_budget_limit() -> Result<()> {
        let _serial = serial();
        let game = testutil::basic_game()?;
        let cfg = SearchConfig::default()
            .with_search_n(8)
            .with_record_ordered_rollouts(true);
        let sink = Arc::new(Mutex::new(Vec::new()));
        let search = FlatSearch::<BasicGame>::new(cfg)
            .with_parallel(false)
            .with_probe(sink.clone());
        let mut rng = StdRng::seed_from_u64(27);
        let mut expected_rng = rng.clone();
        let seeds = RolloutSeeds::from_rng(&mut expected_rng);
        let calls = Mutex::new(Vec::new());
        let diag_before = umaai_core::diag::enabled();
        let primed = search.sample_race_first(&game, 3, &mut rng, |_g, idx, seed| {
            assert!(!umaai_core::diag::enabled());
            calls.lock().expect("调用记录锁").push((idx, seed));
            if idx == 0 || (idx == 2 && seed == seeds.seed_at(3)) {
                bail!("synthetic rollout failure");
            }
            Ok(RolloutOutcome {
                score: 100.0 - idx as f64,
                terminal: StubTerminal { seed_low: (seed % 2) as f64 },
            })
        })?;
        assert_eq!(umaai_core::diag::enabled(), diag_before);
        assert_eq!(rng.next_u64(), expected_rng.next_u64());
        assert!(sink.lock().expect("探针锁").is_empty(), "暂停时不应该终结探针");
        let first = primed.first_round();
        assert_eq!(first.leader_idx, 1);
        assert_eq!(
            first.action_results.iter().map(ActionResult::count).collect::<Vec<_>>(),
            vec![0, 8, 7]
        );
        assert_eq!(first.terminal_results[1].seed_low.count(), 8);
        assert_eq!(first.terminal_results[2].seed_low.count(), 7);
        let risk_config = RiskConfig::default();
        let done = primed.finish(Some((&risk_config, RiskContext::default())))?;
        assert_eq!(umaai_core::diag::enabled(), diag_before);
        assert_eq!(rng.next_u64(), expected_rng.next_u64());
        assert_eq!(done.mean_best_action_idx, 1);
        assert_eq!(done.output.best_action_idx, 1);
        let pick = done.risk_pick.expect("零 λ 也应返回可追踪的裁决");
        assert_eq!(pick.index, 1, "风险裁决使用非连续存活集的原候选下标");
        assert_eq!(pick.lambda.to_bits(), 0.0_f64.to_bits());
        assert_eq!(pick.delta, risk_config.delta_floor);
        let ordered = done.output.ordered_rollouts.expect("有序分数");
        assert_eq!(ordered.root_seed, seeds.root());
        assert_eq!(ordered.per_candidate[0], vec![None; 8]);
        assert_eq!(ordered.per_candidate[2][3], None);
        assert_eq!(ordered.per_candidate[2][4], Some(98.0));
        let expected_calls: Vec<_> = (0..3)
            .flat_map(|idx| (0..8).map(move |slot| (idx, slot)))
            .map(|(idx, slot)| (idx, seeds.seed_at(slot)))
            .collect();
        assert_eq!(*calls.lock().expect("调用记录锁"), expected_calls);
        let probes = sink.lock().expect("探针锁");
        assert_eq!(probes.len(), 1);
        assert_eq!(probes[0].sh_rounds, vec![vec![1, 2]]);
        assert_eq!(probes[0].planned, vec![8, 8, 8]);
        assert_eq!(probes[0].succeeded, vec![0, 8, 7]);
        assert_eq!(probes[0].failed, vec![8, 0, 1]);
        Ok(())
    }

    #[test]
    fn race_paused_resume_matches_one_shot_with_aligned_failures() -> Result<()> {
        let _serial = serial();
        let game = testutil::basic_game()?;
        let cfg = SearchConfig::default()
            .with_search_n(128)
            .with_record_ordered_rollouts(true);
        let sink = Arc::new(Mutex::new(Vec::new()));
        let search = FlatSearch::<BasicGame>::new(cfg).with_probe(sink.clone());
        let mut rng = StdRng::seed_from_u64(31);
        let mut serial_rng = rng.clone();
        let rollout = |_g: &BasicGame, idx: usize, seed: u64| {
            if idx == 0 && seed % 8 == 3 {
                bail!("synthetic rollout failure");
            }
            Ok(RolloutOutcome {
                score: 100.0 + (seed % 1000) as f64 / 10.0,
                terminal: StubTerminal { seed_low: (seed % 2) as f64 },
            })
        };
        let paused = search.sample_race_first(&game, 3, &mut rng, rollout)?;
        assert_eq!(paused.first_round().action_results[1].count() as usize, RACE_INIT_N);
        let a = paused.finish(None)?.output;
        let b = search
            .with_parallel(false)
            .search_indices_with_terminal(&game, 3, &mut serial_rng, rollout)?;
        assert_eq!(rng.next_u64(), serial_rng.next_u64());
        assert_eq!(a.best_action_idx, b.best_action_idx);
        assert_eq!(a.actions, b.actions);
        for (x, y) in a.action_results.iter().zip(&b.action_results) {
            assert_eq!(x.count(), y.count());
            assert_eq!(x.mean().to_bits(), y.mean().to_bits());
            assert_eq!(x.stdev().to_bits(), y.stdev().to_bits());
        }
        for (x, y) in a.terminal_results.iter().zip(&b.terminal_results) {
            assert_eq!(x.seed_low.count(), y.seed_low.count());
            assert_eq!(x.seed_low.mean().to_bits(), y.seed_low.mean().to_bits());
        }
        let x = a.ordered_rollouts.expect("暂停路径有序分数");
        let y = b.ordered_rollouts.expect("单次路径有序分数");
        assert_eq!(x.root_seed, y.root_seed);
        assert_eq!(x.per_candidate, y.per_candidate);
        assert_eq!(x.per_candidate[1].len(), 128);
        let probes = sink.lock().expect("探针锁");
        assert_eq!(probes.len(), 2);
        assert_eq!(probes[0].planned, probes[1].planned);
        assert_eq!(probes[0].planned, vec![128, 128, 128]);
        assert_eq!(probes[0].succeeded, probes[1].succeeded);
        assert_eq!(probes[0].failed, probes[1].failed);
        assert_eq!(probes[0].sh_rounds, probes[1].sh_rounds);
        Ok(())
    }

    #[test]
    fn race_paused_strict_failure_restores_diagnostics_in_both_stages() -> Result<()> {
        let _serial = serial();
        let diag_before = umaai_core::diag::enabled();
        let game = testutil::basic_game()?;
        let cfg = SearchConfig::default().with_search_n(128);
        let search = FlatSearch::<BasicGame>::new(cfg).with_strict_rollout(true);
        for (failed_slot, first_round_fails) in [(0, true), (RACE_INIT_N, false)] {
            let mut rng = StdRng::seed_from_u64(41);
            let seeds = RolloutSeeds::from_rng(&mut rng.clone());
            let primed = search.sample_race_first(&game, 2, &mut rng, |_g, idx, seed| {
                if idx == 1 && seed == seeds.seed_at(failed_slot) {
                    bail!("synthetic rollout failure");
                }
                Ok(RolloutOutcome {
                    score: 100.0,
                    terminal: NoTerminal,
                })
            });
            assert_eq!(umaai_core::diag::enabled(), diag_before);
            assert_eq!(primed.is_err(), first_round_fails);
            let err = match primed {
                Ok(primed) => primed.finish(None).expect_err("续跑时严格报错"),
                Err(err) => err,
            };
            assert!(err.to_string().contains(&format!("候选 1 rollout {failed_slot} 失败")));
            assert_eq!(umaai_core::diag::enabled(), diag_before);
        }
        let search = search.with_strict_rollout(false);
        let mut rng = StdRng::seed_from_u64(41);
        let result = search.sample_race_first::<_, NoTerminal>(&game, 2, &mut rng, |_g, _idx, _seed| {
            bail!("synthetic rollout failure");
        });
        assert!(
            result
                .err()
                .expect("全候选失败不可选头名")
                .to_string()
                .contains("所有存活候选")
        );
        assert_eq!(umaai_core::diag::enabled(), diag_before);
        Ok(())
    }

    /// 层1：索引候选入口——候选不必是 `G::Action`，按 `0..n` 分配与排序，`actions` 即下标
    #[cfg(feature = "audit-arms")]
    #[test]
    fn search_indices_ranks_non_action_candidates() -> Result<()> {
        let _serial = serial();
        let cfg = SearchConfig::default().with_search_n(32).with_scheme(SearchScheme::Ucb);
        let game = testutil::basic_game()?;
        let mut rng = StdRng::seed_from_u64(9901);
        let fs = FlatSearch::<BasicGame>::new(cfg).with_parallel(false);
        // 候选是「事件选项」这类不由 G::Action 表示的对象：分数只按下标 + CRN 种子合成
        let out = fs.search_indices(&game, 3, &mut rng, |_g, idx, seed| {
            let noise = ((seed % 1000) as f64) - 500.0;
            Ok(match idx {
                0 => 85_000.0 + noise,
                1 => 84_500.0 + noise,
                _ => 83_000.0 + noise,
            })
        })?;

        assert_eq!(out.actions, vec![0, 1, 2], "actions 字段即候选下标");
        assert_eq!(out.action_results.len(), 3);
        assert!(out.action_results.iter().all(|r| r.count() > 0), "每个候选都应拿到样本");
        assert_eq!(out.best_action_idx, 0, "头名应为合成分数最高的候选 0");
        Ok(())
    }

    /// 合成分数：动作相关噪声（差分有方差，避免恒被淘汰）
    fn synth_score(action_idx: usize, seed: u64) -> f64 {
        let mut h = seed ^ (action_idx as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        h ^= h >> 33;
        h = h.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
        h ^= h >> 33;
        (h % 10_000) as f64
    }

    /// 层1：显著劣势候选在首轮即被淘汰，预算提前终止
    #[test]
    fn race_eliminates_dominated_candidate_and_early_stops() -> Result<()> {
        let _serial = serial();
        let cfg = SearchConfig::default()
            .with_search_n(512)
            .with_scheme(SearchScheme::Race);
        let game = testutil::basic_game()?;
        let actions = vec![
            BasicAction(BaseAction::Train(0)),
            BasicAction(BaseAction::Train(1)),
            BasicAction(BaseAction::Sleep),
        ];
        let sink = Arc::new(Mutex::new(Vec::new()));
        let mut rng = StdRng::seed_from_u64(8802);
        let fs = FlatSearch::<BasicGame>::new(cfg)
            .with_parallel(false)
            .with_probe(sink.clone());
        let out = fs.search_with(&game, &actions, &mut rng, |_g, action, seed| {
            // 共享噪声模拟 CRN：动作 0 显著领先动作 1 (+500) 与动作 2 (+2000)
            let noise = ((seed % 1000) as f64) - 500.0;
            let bonus = match action.0 {
                BaseAction::Train(0) => 85_000.0,
                BaseAction::Train(1) => 84_500.0,
                _ => 83_000.0,
            };
            Ok(bonus + noise)
        })?;

        assert_eq!(out.best_action_idx, 0, "头名必须为动作 0");
        for (i, result) in out.action_results.iter().enumerate() {
            assert_eq!(result.count(), RACE_INIT_N as u32, "候选 {i} 应在首轮 64 局即早停");
        }
        let probes = sink.lock().expect("探针锁");
        assert_eq!(probes[0].planned, vec![RACE_INIT_N; actions.len()]);
        assert_eq!(probes[0].sh_rounds, vec![vec![0]], "首轮淘汰后只剩头名");
        Ok(())
    }

    /// 层1：无显著落后时预算按 64→128→256→512 走满
    #[test]
    fn race_budget_doubles_to_target() -> Result<()> {
        let _serial = serial();
        let cfg = SearchConfig::default()
            .with_search_n(512)
            .with_scheme(SearchScheme::Race);
        let game = testutil::basic_game()?;
        let actions: Vec<BasicAction> = (0..4).map(|i| BasicAction(BaseAction::Train(i))).collect();
        let sink = Arc::new(Mutex::new(Vec::new()));
        let mut rng = StdRng::seed_from_u64(11);
        let fs = FlatSearch::<BasicGame>::new(cfg)
            .with_parallel(false)
            .with_probe(sink.clone());
        let out = fs.search_with(&game, &actions, &mut rng, |_g, action, seed| {
            let idx = match action.0 {
                BaseAction::Train(i) => i as usize,
                _ => 0,
            };
            Ok(synth_score(idx, seed))
        })?;

        let probes = sink.lock().expect("探针锁");
        assert_eq!(probes[0].planned, vec![512; actions.len()], "预算应走满 512");
        assert_eq!(probes[0].succeeded, vec![512; actions.len()]);
        assert_eq!(probes[0].failed, vec![0; actions.len()]);
        assert!(out.best_action_idx < actions.len());
        Ok(())
    }

    /// 层1：单候选只跑首轮批次（与剧本一致，不做特殊满额）
    #[test]
    fn race_single_candidate_stops_at_first_batch() -> Result<()> {
        let _serial = serial();
        let cfg = SearchConfig::default()
            .with_search_n(512)
            .with_scheme(SearchScheme::Race);
        let game = testutil::basic_game()?;
        let actions = vec![BasicAction(BaseAction::Train(0))];
        let mut rng = StdRng::seed_from_u64(3);
        let fs = FlatSearch::<BasicGame>::new(cfg).with_parallel(false);
        let out = fs.search_with(&game, &actions, &mut rng, |_g, _a, seed| Ok(synth_score(0, seed)))?;
        assert_eq!(out.best_action_idx, 0);
        assert_eq!(out.action_results[0].count(), RACE_INIT_N as u32);
        Ok(())
    }

    /// 层1：同种子逐位可复现，并行与串行结果一致
    #[test]
    fn race_reproducible_and_parallel_matches_serial() -> Result<()> {
        let _serial = serial();
        let cfg = SearchConfig::default()
            .with_search_n(256)
            .with_scheme(SearchScheme::Race);
        let game = testutil::basic_game()?;
        let actions: Vec<BasicAction> = (0..4).map(|i| BasicAction(BaseAction::Train(i))).collect();
        let run = |parallel: bool, seed: u64| -> Result<SearchOutput<BasicAction>> {
            let mut rng = StdRng::seed_from_u64(seed);
            let fs = FlatSearch::<BasicGame>::new(cfg.clone()).with_parallel(parallel);
            fs.search_with(&game, &actions, &mut rng, |_g, action, s| {
                let idx = match action.0 {
                    BaseAction::Train(i) => i as usize,
                    _ => 0,
                };
                Ok(synth_score(idx, s))
            })
        };
        let a = run(false, 7)?;
        let b = run(false, 7)?;
        let c = run(true, 7)?;
        assert_eq!(a.best_action_idx, b.best_action_idx);
        assert_eq!(a.best_action_idx, c.best_action_idx, "并行与串行必须逐位一致");
        for (x, y) in a.action_results.iter().zip(b.action_results.iter()) {
            assert_eq!(x.count(), y.count());
            assert_eq!(x.mean(), y.mean());
        }
        Ok(())
    }

    /// 层1：与剧本 `run_race_search` 同参数导出向量逐位一致（早停场景）
    #[test]
    fn race_matches_scenario_vector() -> Result<()> {
        let _serial = serial();
        let cfg = SearchConfig::default()
            .with_search_n(512)
            .with_scheme(SearchScheme::Race);
        let game = testutil::basic_game()?;
        let actions = vec![
            BasicAction(BaseAction::Train(0)),
            BasicAction(BaseAction::Train(1)),
            BasicAction(BaseAction::Sleep),
        ];
        let mut rng = StdRng::seed_from_u64(8802);
        let fs = FlatSearch::<BasicGame>::new(cfg).with_parallel(false);
        let out = fs.search_with(&game, &actions, &mut rng, |_g, action, seed| {
            let noise = ((seed % 1000) as f64) - 500.0;
            let bonus = match action.0 {
                BaseAction::Train(0) => 85_000.0,
                BaseAction::Train(1) => 84_500.0,
                _ => 83_000.0,
            };
            Ok(bonus + noise)
        })?;
        // 剧本侧 `run_race_search` 同参数（rng 8802）导出的向量
        assert_eq!(out.best_action_idx, 0);
        let counts: Vec<u32> = out.action_results.iter().map(|r| r.count()).collect();
        assert_eq!(counts, vec![64, 64, 64]);
        let means: Vec<f64> = out.action_results.iter().map(|r| r.mean()).collect();
        assert_eq!(means, vec![85_025.531_25, 84_525.531_25, 83_025.531_25]);
        Ok(())
    }

    /// 层1：λ = 0 时 Race + Risk 与纯均值 Race 逐位一致
    #[test]
    fn race_risk_lambda_zero_matches_mean() -> Result<()> {
        let _serial = serial();
        let cfg = SearchConfig::default()
            .with_search_n(128)
            .with_scheme(SearchScheme::Race);
        let game = testutil::basic_game()?;
        let actions = vec![
            BasicAction(BaseAction::Train(0)),
            BasicAction(BaseAction::Train(1)),
            BasicAction(BaseAction::Sleep),
        ];
        let run = |risk: bool| -> Result<SearchOutput<BasicAction>> {
            let mut rng = StdRng::seed_from_u64(8901);
            let fs = FlatSearch::<BasicGame>::new(cfg.clone()).with_parallel(false);
            let fs = if risk {
                fs.with_objective(Objective::Risk(RiskConfig {
                    lambda_max: 0.0,
                    ..RiskConfig::default()
                }))
                .with_risk_context(RiskContext::default())
            } else {
                fs
            };
            fs.search_with(&game, &actions, &mut rng, |_g, action, seed| {
                let idx = match action.0 {
                    BaseAction::Train(i) => i as usize,
                    _ => 2,
                };
                Ok(synth_score(idx, seed))
            })
        };
        let mean = run(false)?;
        let risk0 = run(true)?;
        assert_eq!(mean.best_action_idx, risk0.best_action_idx);
        let a: Vec<u32> = mean.action_results.iter().map(|r| r.count()).collect();
        let b: Vec<u32> = risk0.action_results.iter().map(|r| r.count()).collect();
        assert_eq!(a, b, "λ = 0 时预算分配必须逐位相同");
        Ok(())
    }

    /// 层1：复现剧本场景——劣势候选首轮淘汰、高右尾候选存活并在终局翻选
    #[test]
    fn race_risk_protects_right_tail_and_flips() -> Result<()> {
        let _serial = serial();
        let cfg = SearchConfig::default()
            .with_search_n(256)
            .with_scheme(SearchScheme::Race);
        let game = testutil::basic_game()?;
        let actions = vec![
            BasicAction(BaseAction::Train(0)),
            BasicAction(BaseAction::Train(1)),
            BasicAction(BaseAction::Sleep),
        ];
        let risk = RiskConfig {
            lambda_max: 0.5,
            delta_ratio: 0.5,
            ..RiskConfig::default()
        };
        let ctx = RiskContext {
            z_luck: Some(2.5),
            sigma_rem: Some(2000.0),
            gate: RiskGate::default(),
        };
        let mut rng = StdRng::seed_from_u64(8902);
        let fs = FlatSearch::<BasicGame>::new(cfg)
            .with_parallel(false)
            .with_objective(Objective::Risk(risk))
            .with_risk_context(ctx);
        let out = fs.search_with(&game, &actions, &mut rng, |_g, action, seed| {
            let common = ((seed % 400) as f64) - 200.0;
            let bucket = seed % 10;
            let score = match action.0 {
                BaseAction::Train(0) => 85_000.0 + common,
                BaseAction::Train(1) => {
                    let tail = if bucket < 2 { 1200.0 } else { -400.0 };
                    85_000.0 + common + tail
                }
                _ => 82_000.0 + common,
            };
            Ok(score)
        })?;
        assert_eq!(
            out.action_results[2].count(),
            RACE_INIT_N as u32,
            "劣势候选应在首轮淘汰"
        );
        assert_eq!(out.action_results[0].count(), 256, "均值头名应存活至满额");
        assert_eq!(out.action_results[1].count(), 256, "高右尾候选应存活至终局");
        assert_eq!(out.best_action_idx, 1, "终局风险裁决应翻选高右尾候选");
        Ok(())
    }

    /// 层1：均值显著落后但右尾极高的候选靠 D-ARC 保护存活（否则会被 z 检验淘汰）
    #[test]
    fn race_risk_protection_keeps_significantly_behind_tail() -> Result<()> {
        let _serial = serial();
        let cfg = SearchConfig::default()
            .with_search_n(256)
            .with_scheme(SearchScheme::Race);
        let game = testutil::basic_game()?;
        let actions = vec![
            BasicAction(BaseAction::Train(0)),
            BasicAction(BaseAction::Train(1)),
            BasicAction(BaseAction::Sleep),
        ];
        let risk = RiskConfig {
            lambda_max: 0.5,
            delta_ratio: 0.5,
            ..RiskConfig::default()
        };
        let ctx = RiskContext {
            z_luck: Some(2.5),
            sigma_rem: Some(2000.0),
            gate: RiskGate::default(),
        };
        let mut rng = StdRng::seed_from_u64(8903);
        let fs = FlatSearch::<BasicGame>::new(cfg)
            .with_parallel(false)
            .with_objective(Objective::Risk(risk))
            .with_risk_context(ctx);
        let out = fs.search_with(&game, &actions, &mut rng, |_g, action, seed| {
            let common = ((seed % 400) as f64) - 200.0;
            let bucket = seed % 10;
            let score = match action.0 {
                BaseAction::Train(0) => 85_000.0 + common,
                BaseAction::Train(1) => {
                    let tail = if bucket < 2 { 1500.0 } else { -300.0 };
                    85_000.0 - 300.0 + common + tail
                }
                _ => 82_000.0 + common,
            };
            Ok(score)
        })?;
        assert_eq!(
            out.action_results[1].count(),
            256,
            "均值差 240 > z×se 会被淘汰，只有 D-ARC 保护能让它存活"
        );
        assert_eq!(out.best_action_idx, 1, "终局应翻选高右尾候选");
        Ok(())
    }
    /// 层1：UCB 按组分配（跨过 search_n 即停），且分配结果可复现
    ///
    /// 组大小 4、预算 10 → 首轮每候选 4 次，之后按 UCB 追加，直到某候选达到 12。
    #[cfg(feature = "audit-arms")]
    #[test]
    fn test_ucb_budget_reproducible() -> Result<()> {
        let _serial = serial();
        let cfg = SearchConfig::default()
            .with_ucb(true)
            .with_scheme(SearchScheme::Ucb)
            .with_search_n(10)
            .with_search_group_size(4);
        let game = testutil::basic_game()?;
        let actions = game.list_actions()?;

        let run = || -> Result<(SearchOutput<BasicAction>, Vec<usize>, Vec<usize>)> {
            let sink = Arc::new(Mutex::new(Vec::new()));
            let mut rng = StdRng::seed_from_u64(5);
            let fs = FlatSearch::<BasicGame>::new(cfg.clone())
                .with_parallel(false)
                .with_probe(sink.clone());
            let out = fs.search_with(&game, &actions, &mut rng, |_g, a, s| Ok(stub_score(a, s)))?;
            let probes = sink.lock().expect("探针锁");
            Ok((out, probes[0].planned.clone(), probes[0].succeeded.clone()))
        };
        let (out_a, planned_a, succeeded_a) = run()?;
        let (out_b, planned_b, _) = run()?;

        assert_eq!(planned_a, planned_b, "同种子下 UCB 分配必须可复现");
        assert!(planned_a.iter().all(|&p| p >= 4), "首轮每候选至少一组");
        assert_eq!(planned_a.iter().copied().max(), Some(12), "追加到跨过 search_n 为止");
        assert_eq!(planned_a, succeeded_a, "无失败时计划次数等于成功次数");
        assert_eq!(out_a.best_action_idx, out_b.best_action_idx);
        let total: usize = planned_a.iter().sum();
        assert!(total > 4 * actions.len(), "UCB 应至少追加过一组");
        Ok(())
    }

    /// 层1：`strict_rollout` 让失败显式报错；默认路径只计数不中断
    #[test]
    fn test_strict_rollout() -> Result<()> {
        let _serial = serial();
        let cfg = SearchConfig::default().with_ucb(false).with_search_n(6);
        let game = testutil::basic_game()?;
        let actions = game.list_actions()?;

        let run = |strict: bool| -> (Result<SearchOutput<BasicAction>>, usize) {
            let fails = AtomicUsize::new(0);
            let mut rng = StdRng::seed_from_u64(9);
            let fs = FlatSearch::<BasicGame>::new(cfg.clone())
                .with_parallel(false)
                .with_strict_rollout(strict);
            let out = fs.search_with(&game, &actions, &mut rng, |_g, a, s| {
                let calls = fails.fetch_add(1, Ordering::Relaxed);
                if calls.is_multiple_of(3) {
                    bail!("桩 rollout 失败");
                }
                Ok(stub_score(a, s))
            });
            (out, fails.load(Ordering::Relaxed))
        };

        let (strict_out, strict_fails) = run(true);
        assert!(strict_fails > 0, "桩必须真的失败过，否则本用例无意义");
        assert!(strict_out.is_err(), "strict_rollout 打开时失败必须冒泡");

        let (lenient_out, lenient_fails) = run(false);
        assert!(lenient_fails > 0);
        let out = lenient_out?;
        // 每候选 6 次调用中第 0、3 次失败 → 成功 4 次，样本数少于计划值但不中断
        assert!(out.action_results.iter().all(|r| r.count() == 4));
        Ok(())
    }

    /// 层1：并行与串行的结果逐位一致（保序收集 + 每条 rollout 独立种子）
    #[test]
    fn test_parallel_matches_serial() -> Result<()> {
        let _serial = serial();
        let cfg = SearchConfig::default().with_ucb(false).with_search_n(16);
        let game = testutil::basic_game()?;
        let actions = game.list_actions()?;

        let run = |parallel: bool| -> Result<SearchOutput<BasicAction>> {
            let mut rng = StdRng::seed_from_u64(13);
            let fs = FlatSearch::<BasicGame>::new(cfg.clone()).with_parallel(parallel);
            fs.search_with(&game, &actions, &mut rng, |_g, a, s| Ok(stub_score(a, s)))
        };
        let par = run(true)?;
        let ser = run(false)?;
        assert_eq!(par.best_action_idx, ser.best_action_idx);
        for (x, y) in par.action_results.iter().zip(ser.action_results.iter()) {
            assert_eq!(x.mean(), y.mean());
            assert_eq!(x.stdev(), y.stdev());
        }
        Ok(())
    }

    /// 层1：并行开关跟随特性 —— 未编入并行后端时请求并行被降级为串行
    #[test]
    fn test_parallel_flag_follows_feature() {
        let supported = crate::search::parallel_supported();
        assert_eq!(
            FlatSearch::<BasicGame>::new(SearchConfig::default()).is_parallel(),
            supported,
            "默认开关应等于本构建的并行后端能力"
        );
        assert_eq!(
            FlatSearch::<BasicGame>::new(SearchConfig::default())
                .with_parallel(true)
                .is_parallel(),
            supported,
            "显式请求并行不得绕过特性缺失"
        );
        assert!(
            !FlatSearch::<BasicGame>::new(SearchConfig::default())
                .with_parallel(false)
                .is_parallel(),
            "显式关闭并行必须生效"
        );
    }

    /// 层1：剧本未声明支持截断估值时，`max_depth > 0` 在入口被拒
    #[test]
    fn test_max_depth_rejected() -> Result<()> {
        let cfg = SearchConfig::default()
            .with_ucb(false)
            .with_search_n(2)
            .with_max_depth(1);
        let game = testutil::basic_game()?;
        let actions = game.list_actions()?;
        let mut rng = StdRng::seed_from_u64(1);
        let fs = FlatSearch::<BasicGame>::new(cfg).with_parallel(false);
        let out = fs.search_with(&game, &actions, &mut rng, |_g, _a, _s| Ok(0.0));
        assert!(out.is_err(), "基础局不支持截断估值，应直接报错而非静默降级");
        Ok(())
    }

    /// 层1：空候选直接报错
    #[test]
    fn test_empty_actions_rejected() -> Result<()> {
        let game = testutil::basic_game()?;
        let mut rng = StdRng::seed_from_u64(1);
        let fs = FlatSearch::<BasicGame>::new(SearchConfig::default());
        let out = fs.search_with(&game, &[], &mut rng, |_g, _a, _s| Ok(0.0));
        assert!(out.is_err());
        Ok(())
    }

    /// 层1：终局多维记录随评分一起累加（不参与排序），均值与 CRN 种子表一致
    #[test]
    fn test_terminal_stats_accumulate() -> Result<()> {
        let _serial = serial();
        let cfg = SearchConfig::default().with_ucb(false).with_search_n(4);
        let game = testutil::basic_game()?;
        let actions = game.list_actions()?;
        let mut rng = StdRng::seed_from_u64(17);
        let fs = FlatSearch::<BasicGame>::new(cfg).with_parallel(false);
        let out = fs.search_with_terminal(&game, &actions, &mut rng, |_g, a, s| {
            Ok(RolloutOutcome {
                score: stub_score(a, s),
                terminal: StubTerminal { seed_low: (s % 97) as f64 },
            })
        })?;

        // 根种子是入口 rng 的第一次抽样，测试里可独立复算
        let mut entry = StdRng::seed_from_u64(17);
        let seeds = RolloutSeeds::from_root(entry.next_u64());
        let expect: f64 = (0..4).map(|k| (seeds.seed_at(k) % 97) as f64).sum::<f64>() / 4.0;

        assert_eq!(out.terminal_results.len(), actions.len());
        assert_eq!(out.terminal_results[0].seed_low.count(), 4);
        assert_eq!(out.terminal_results[0].seed_low.mean(), expect);
        Ok(())
    }

    /// 层1：真实 rollout 同种子逐位可复现（基础局 + RandomTrainer）
    #[test]
    fn test_simulate_common_reproducible() -> Result<()> {
        let (game, actions) = testutil::decision_root()?;
        let fs = FlatSearch::<BasicGame>::default_search();
        let first = fs.simulate_common(&game, &actions[0], 42)?;
        let second = fs.simulate_common(&game, &actions[0], 42)?;
        assert_eq!(first, second, "同种子同动作的 rollout 必须逐位可复现");
        assert!(first.is_finite());
        Ok(())
    }

    /// 层1：搜索期间诊断输出被静默（rollout 边界的 `DiagGuard`）
    ///
    /// 持搜索串行锁：开关是进程级的，并行 guard 互踩会污染本测试的观测值。
    /// 「guard 释放后恢复」的语义归 `umaai-core` 的 diag 单测守门，此处不断言。
    #[test]
    fn test_diag_suppressed_during_search() -> Result<()> {
        let _serial = serial();
        let game = testutil::basic_game()?;
        let actions = game.list_actions()?;
        let mut rng = StdRng::seed_from_u64(31);
        let cfg = SearchConfig::default().with_ucb(false).with_search_n(4);
        let fs = FlatSearch::<BasicGame>::new(cfg).with_parallel(false);
        // rollout 闭包内观测诊断开关：本测试自持 guard，观测值必须全程为 false
        let observed = Arc::new(Mutex::new(Vec::<bool>::new()));
        let sink = observed.clone();
        let _out = fs.search_with(&game, &actions, &mut rng, |_g, _a, _s| {
            sink.lock().expect("观测锁").push(umaai_core::diag::enabled());
            Ok(0.0)
        })?;
        let observed = observed.lock().expect("观测锁");
        assert!(!observed.is_empty(), "至少执行一次 rollout，否则本用例无意义");
        assert!(
            observed.iter().all(|on| !on),
            "rollout 期间诊断输出必须被静默（DiagGuard 边界）"
        );
        Ok(())
    }

    /// 构造 `n` 个互异的桩动作（`Train(0..n)`）
    fn stub_actions(n: usize) -> Vec<BasicAction> {
        (0..n).map(|i| BasicAction(BaseAction::Train(i as i32))).collect()
    }

    /// 提取桩动作的序号（测试辅助）
    #[cfg(feature = "audit-arms")]
    fn stub_action_id(action: &BasicAction) -> usize {
        match action.0 {
            BaseAction::Train(i) => i as usize,
            _ => 0,
        }
    }

    /// 层1：SH 预算公式校验（`N ∈ {1, 2, 4, 8, 12, 16, 32}`）与全平局下有界收敛
    #[cfg(feature = "audit-arms")]
    #[test]
    fn sh_budget_schedule_matches_formula() -> Result<()> {
        let _serial = serial();
        let game = testutil::basic_game()?;
        // 用按比例缩小的 target_n=64, align=4 精确检验公式（与 4096/256 等比 1/64）
        let target_n = 64usize;
        let align = 4usize;
        let cases: &[(usize, usize, usize, usize)] = &[
            // (N, R, g, G(N))
            (1, 1, 64, 1),
            (2, 1, 64, 2),
            (4, 2, 32, 4 + 2),
            (8, 3, 20, 8 + 4 + 2),
            (12, 4, 16, 12 + 6 + 3 + 2),
            (16, 4, 16, 16 + 8 + 4 + 2),
            (32, 5, 12, 32 + 16 + 8 + 4 + 2),
        ];

        for &(n, expected_r, expected_g, expected_groups) in cases {
            let actions = stub_actions(n);
            let cfg = SearchConfig::default()
                .with_radical_factor_max(0.0)
                .with_search_group_size(align)
                .with_scheme(SearchScheme::sh(target_n));
            let sink = Arc::new(Mutex::new(Vec::new()));
            let mut rng = StdRng::seed_from_u64(42);
            let fs = FlatSearch::<BasicGame>::new(cfg)
                .with_parallel(false)
                .with_probe(sink.clone());
            // 候选间明显拉开差距，消除 eliminate_z 额外保留，精确核对标准减半公式
            let out = fs.search_with(&game, &actions, &mut rng, |_g, a, s| {
                let id = stub_action_id(a) as f64;
                Ok(id * 10_000.0 + (s % 17) as f64)
            })?;
            let probes = sink.lock().expect("探针锁");
            let probe = &probes[0];
            assert_eq!(probe.sh_rounds.len(), expected_r, "N={n} 的轮数不符");
            assert_eq!(
                probe.total_planned(),
                expected_groups * expected_g,
                "N={n} 的总 planned 不符"
            );
            assert_eq!(out.best_action_idx, n - 1, "N={n} 应选中真实最高分候选");
            if n >= 2 {
                let finalists = probe.sh_rounds.last().expect("终局轮存活集");
                assert_eq!(finalists.len(), 2, "N={n} 终局应为 2 名候选");
                assert_eq!(
                    probe.planned[finalists[0]], probe.planned[finalists[1]],
                    "N={n} 终局双雄 planned 必须相等"
                );
                assert_eq!(
                    probe.planned[finalists[0]],
                    expected_r * expected_g,
                    "N={n} 终局样本数应等于 R * g"
                );
            }
        }

        // 小预算（target_n / R < search_group_size）时不得被 align 反向放大：
        // target_n=32, search_group_size=256, N=8 → R=3, raw_g=10 < 256 → g=10（而非 256）
        let actions_small = stub_actions(8);
        let cfg_small = SearchConfig::default()
            .with_radical_factor_max(0.0)
            .with_search_group_size(256)
            .with_scheme(SearchScheme::sh(32));
        let sink_small = Arc::new(Mutex::new(Vec::new()));
        let mut rng_small = StdRng::seed_from_u64(42);
        let fs_small = FlatSearch::<BasicGame>::new(cfg_small)
            .with_parallel(false)
            .with_probe(sink_small.clone());
        let out_small = fs_small.search_with(&game, &actions_small, &mut rng_small, |_g, a, s| {
            Ok(stub_action_id(a) as f64 * 10_000.0 + (s % 17) as f64)
        })?;
        let probes_small = sink_small.lock().expect("探针锁");
        assert_eq!(probes_small[0].sh_rounds.len(), 3);
        assert_eq!(
            probes_small[0].total_planned(),
            (8 + 4 + 2) * 10,
            "target_n < search_group_size 时 g 应取 raw_g=10 而非被 align=256 放大"
        );
        assert_eq!(out_small.best_action_idx, 7);

        // 全候选完全同分 + eliminate_z > 0 时每轮严格至少淘汰末位 1 名（无零淘汰空转），有界收敛
        let actions = stub_actions(8);
        let cfg = SearchConfig::default()
            .with_radical_factor_max(0.0)
            .with_search_group_size(4)
            .with_scheme(SearchScheme::Sh {
                target_n: 32,
                eliminate_z: 10.0,
                final_z: 1.5,
            });
        let sink = Arc::new(Mutex::new(Vec::new()));
        let mut rng = StdRng::seed_from_u64(99);
        let fs = FlatSearch::<BasicGame>::new(cfg)
            .with_parallel(false)
            .with_probe(sink.clone());
        let out = fs.search_with(&game, &actions, &mut rng, |_g, _a, s| Ok((s % 500) as f64))?;
        let probes = sink.lock().expect("探针锁");
        let rounds_trace = &probes[0].sh_rounds;
        assert!(rounds_trace.len() <= 8, "全平局下也必须有界收敛");
        let mut prev_len = actions.len();
        for surviving in rounds_trace {
            if prev_len > 2 {
                assert!(
                    surviving.len() < prev_len,
                    "alive.len() > 2 时每轮必须至少淘汰 1 名（前 {prev_len}，后 {}）",
                    surviving.len()
                );
            }
            prev_len = surviving.len();
        }
        assert_eq!(rounds_trace.last().map(Vec::len), Some(2));
        assert!(out.best_action_idx < actions.len());
        Ok(())
    }

    /// 层1：SH 同轮共享 CRN 种子偏移，失败槽位写 `None` 不压缩，全失败候选被剔除
    #[cfg(feature = "audit-arms")]
    #[test]
    fn sh_shared_crn_offset_and_failed_slot_alignment() -> Result<()> {
        let _serial = serial();
        let game = testutil::basic_game()?;
        let actions = stub_actions(4);
        let cfg = SearchConfig::default()
            .with_radical_factor_max(0.0)
            .with_search_group_size(4)
            .with_record_ordered_rollouts(true)
            .with_scheme(SearchScheme::Sh {
                target_n: 16,
                eliminate_z: 0.0,
                final_z: 0.0,
            });
        let mut rng = StdRng::seed_from_u64(123);
        let fs = FlatSearch::<BasicGame>::new(cfg).with_parallel(false);
        let out = fs.search_with(&game, &actions, &mut rng, |_g, a, s| {
            let id = stub_action_id(a);
            // 候选 0 全部失败，应在首轮后被剔除
            if id == 0 {
                bail!("候选 0 必然失败");
            }
            // 其他候选在偶数组合下偶尔失败，检验 None 槽位不压缩
            if s.is_multiple_of(5) {
                bail!("偶发失败");
            }
            Ok(id as f64 * 1000.0 + (s % 97) as f64)
        })?;

        let ordered = out.ordered_rollouts.as_ref().expect("已开启有序原始分");
        let seeds = RolloutSeeds::from_root(ordered.root_seed);
        assert_eq!(ordered.per_candidate.len(), 4);
        // 候选 0 跑了一轮（8 次），全为 None
        assert_eq!(ordered.per_candidate[0].len(), 8);
        assert!(ordered.per_candidate[0].iter().all(Option::is_none));
        // 终局两位存活者（候选 2、3）均跑满 16 次，且每个非失败槽位都与 seeds[k] 精确对齐
        for &cand in &[2usize, 3usize] {
            let row = &ordered.per_candidate[cand];
            assert_eq!(row.len(), 16);
            for (k, val) in row.iter().enumerate() {
                let seed = seeds.seed_at(k);
                if seed.is_multiple_of(5) {
                    assert!(val.is_none(), "失败槽位 {k} 必须保留 None 而不压缩");
                } else {
                    assert_eq!(*val, Some(cand as f64 * 1000.0 + (seed % 97) as f64));
                }
            }
        }
        assert_eq!(out.best_action_idx, 3);

        // 所有候选均失败时必须返回 Err
        let mut rng_fail = StdRng::seed_from_u64(123);
        let all_fail = fs.search_with(&game, &actions, &mut rng_fail, |_g, _a, _s| bail!("全失败"));
        assert!(all_fail.is_err());
        Ok(())
    }

    /// 层1：已淘汰候选即使早轮均值高于终局存活者，也绝不会被 `best_action_idx` 选中
    #[cfg(feature = "audit-arms")]
    #[test]
    fn sh_best_action_never_picks_eliminated_candidate() -> Result<()> {
        let _serial = serial();
        let game = testutil::basic_game()?;
        let actions = stub_actions(4);
        let cfg = SearchConfig::default()
            .with_radical_factor_max(0.0)
            .with_search_group_size(4)
            .with_scheme(SearchScheme::Sh {
                target_n: 16,
                eliminate_z: 0.0,
                final_z: 0.0,
            });
        let mut rng = StdRng::seed_from_u64(77);
        let fs = FlatSearch::<BasicGame>::new(cfg).with_parallel(false);
        // 候选 0 的真实均值最高（9000），但自定义排名器在首轮将它排在末尾淘汰；
        // 终局 best_action_idx 必须落在存活集 {2, 3} 中，绝不能选回候选 0。
        let out = fs.search_with_terminal_and_ranker(
            &game,
            &actions,
            &mut rng,
            |_g, a, _s| {
                let score = match stub_action_id(a) {
                    0 => 9000.0,
                    1 => 8000.0,
                    2 => 2000.0,
                    _ => 3000.0,
                };
                Ok(RolloutOutcome { score, terminal: NoTerminal })
            },
            Some(|view: &ShRoundView<'_, NoTerminalStats>| {
                let mut ordered = view.alive.to_vec();
                // 故意把高下标放前面，淘汰 0 和 1
                ordered.sort_by(|a, b| b.cmp(a));
                Ok(ShRanking {
                    ordered_alive: ordered,
                    apply_mean_racing_guards: false,
                })
            }),
        )?;
        assert_eq!(out.action_results[0].mean(), 9000.0);
        assert_eq!(out.best_action_idx, 3, "已淘汰的高均分候选绝不能被选中");
        Ok(())
    }

    /// 层1：决赛配对 `final_z` 守卫：大共因噪声下小配对差不误翻，真实配对优势正常翻转
    #[cfg(feature = "audit-arms")]
    #[test]
    fn sh_final_paired_z_guard_prevents_noisy_flip() -> Result<()> {
        let _serial = serial();
        let game = testutil::basic_game()?;
        let actions = stub_actions(4);
        let cfg = SearchConfig::default()
            .with_radical_factor_max(0.0)
            .with_search_group_size(4)
            .with_scheme(SearchScheme::Sh {
                target_n: 16,
                eliminate_z: 0.0,
                final_z: 1.5,
            });
        let seeds_ref = {
            let mut rng = StdRng::seed_from_u64(555);
            RolloutSeeds::from_rng(&mut rng)
        };
        let all_seeds: Vec<u64> = (0..16).map(|k| seeds_ref.seed_at(k)).collect();

        // 场景 A：首轮候选 0 领先（成为 incumbent）；第二轮候选 1 略微反超但配对差极小且带噪声，
        // mean_d = +1.25 < 1.5 * paired_se → 守卫阻止翻转，保留候选 0。
        let fs = FlatSearch::<BasicGame>::new(cfg.clone()).with_parallel(false);
        let mut rng_a = StdRng::seed_from_u64(555);
        let out_a = fs.search_with(&game, &actions, &mut rng_a, |_g, a, s| {
            let id = stub_action_id(a);
            let common_noise = ((s % 2000) as f64 - 1000.0) * 5.0;
            let slot = all_seeds.iter().position(|&x| x == s).unwrap_or(0);
            let delta = match id {
                0 => 1000.0,
                1 => {
                    if slot < 8 {
                        990.0
                    } else if slot % 2 == 0 {
                        1060.0
                    } else {
                        965.0
                    }
                }
                _ => 0.0,
            };
            Ok(5000.0 + common_noise + delta)
        })?;
        assert!(
            out_a.action_results[1].mean() > out_a.action_results[0].mean(),
            "场景 A 前提：候选 1 总均值略高于候选 0"
        );
        assert_eq!(
            out_a.best_action_idx, 0,
            "噪声反超应被 final_z 守卫拦住并保留 incumbent"
        );

        // 场景 B：首轮候选 0 略领先，但第二轮候选 1 在每个 CRN 槽位都稳定高出 +200，
        // mean_d >= 1.5 * paired_se → 正常翻转为候选 1。
        let mut rng_b = StdRng::seed_from_u64(555);
        let out_b = fs.search_with(&game, &actions, &mut rng_b, |_g, a, s| {
            let id = stub_action_id(a);
            let common_noise = ((s % 2000) as f64 - 1000.0) * 5.0;
            let slot = all_seeds.iter().position(|&x| x == s).unwrap_or(0);
            let delta = match id {
                0 => 1000.0,
                1 => {
                    if slot < 8 {
                        995.0
                    } else {
                        1200.0
                    }
                }
                _ => 0.0,
            };
            Ok(5000.0 + common_noise + delta)
        })?;
        assert_eq!(out_b.best_action_idx, 1, "显著配对优势应通过 final_z 守卫并翻转");
        Ok(())
    }

    /// 层1：自定义排名器可覆盖轮次排序并跳过均值守卫；非法排列返回 `Err`
    #[cfg(feature = "audit-arms")]
    #[test]
    fn sh_custom_ranker_overrides_round_order_and_skips_mean_guard() -> Result<()> {
        let _serial = serial();
        let game = testutil::basic_game()?;
        let actions = stub_actions(4);
        let cfg = SearchConfig::default()
            .with_radical_factor_max(0.0)
            .with_search_group_size(4)
            .with_scheme(SearchScheme::Sh {
                target_n: 16,
                eliminate_z: 100.0,
                final_z: 100.0,
            });
        let fs = FlatSearch::<BasicGame>::new(cfg).with_parallel(false);

        // 即使 eliminate_z / final_z 极大，apply_mean_racing_guards=false 仍严格按排名器减半并选首位
        let sink = Arc::new(Mutex::new(Vec::new()));
        let fs_probed = FlatSearch::<BasicGame>::new(fs.config().clone())
            .with_parallel(false)
            .with_probe(sink.clone());
        let mut rng = StdRng::seed_from_u64(88);
        let out = fs_probed.search_with_terminal_and_ranker(
            &game,
            &actions,
            &mut rng,
            |_g, _a, s| {
                Ok(RolloutOutcome {
                    score: (s % 100) as f64,
                    terminal: NoTerminal,
                })
            },
            Some(|view: &ShRoundView<'_, NoTerminalStats>| {
                let mut ordered = view.alive.to_vec();
                if view.round == 0 {
                    // 首轮保留 [0, 1]（incumbent = 0）
                    ordered.sort();
                } else {
                    // 决赛将 1 排到 0 前面；若均值守卫未跳过则会被 final_z=100 拦住
                    ordered.sort_by(|a, b| b.cmp(a));
                }
                Ok(ShRanking {
                    ordered_alive: ordered,
                    apply_mean_racing_guards: false,
                })
            }),
        )?;
        assert_eq!(out.best_action_idx, 1, "关闭均值守卫时应直接采纳排名器首位");
        let probes = sink.lock().expect("探针锁");
        assert_eq!(probes[0].sh_rounds, vec![vec![0, 1], vec![1, 0]]);

        // 非法排列（缺项、重复、越界/已淘汰）均必须报错
        for bad_order in [vec![0usize], vec![0, 0, 1, 2], vec![0, 1, 2, 99]] {
            let mut rng_bad = StdRng::seed_from_u64(88);
            let res = fs.search_with_terminal_and_ranker(
                &game,
                &actions,
                &mut rng_bad,
                |_g, _a, _s| {
                    Ok(RolloutOutcome {
                        score: 1.0,
                        terminal: NoTerminal,
                    })
                },
                Some(move |_view: &ShRoundView<'_, NoTerminalStats>| {
                    Ok(ShRanking {
                        ordered_alive: bad_order.clone(),
                        apply_mean_racing_guards: false,
                    })
                }),
            );
            assert!(res.is_err(), "非法存活集排列必须返回 Err");
        }
        Ok(())
    }

    /// 层1：SH 并行与串行结果逐位一致（含终局下标、统计均值/标准差、轮次轨迹与有序原始分）
    #[cfg(feature = "audit-arms")]
    #[test]
    fn sh_parallel_serial_bitwise_identical() -> Result<()> {
        let _serial = serial();
        let game = testutil::basic_game()?;
        let actions = stub_actions(8);
        let cfg = SearchConfig::default()
            .with_radical_factor_max(0.0)
            .with_search_group_size(4)
            .with_record_ordered_rollouts(true)
            .with_scheme(SearchScheme::sh(24));

        let run = |parallel: bool| -> Result<(SearchOutput<BasicAction>, Vec<Vec<usize>>)> {
            let sink = Arc::new(Mutex::new(Vec::new()));
            let mut rng = StdRng::seed_from_u64(314);
            let fs = FlatSearch::<BasicGame>::new(cfg.clone())
                .with_parallel(parallel)
                .with_probe(sink.clone());
            let out = fs.search_with(&game, &actions, &mut rng, |_g, a, s| Ok(stub_score(a, s)))?;
            let rounds = sink.lock().expect("探针锁")[0].sh_rounds.clone();
            Ok((out, rounds))
        };

        let (par, par_rounds) = run(true)?;
        let (ser, ser_rounds) = run(false)?;
        assert_eq!(par.best_action_idx, ser.best_action_idx);
        assert_eq!(par_rounds, ser_rounds);
        for (x, y) in par.action_results.iter().zip(ser.action_results.iter()) {
            assert_eq!(x.count(), y.count());
            assert_eq!(x.mean().to_bits(), y.mean().to_bits());
            assert_eq!(x.stdev().to_bits(), y.stdev().to_bits());
        }
        assert_eq!(
            par.ordered_rollouts.as_ref().map(|o| &o.per_candidate),
            ser.ordered_rollouts.as_ref().map(|o| &o.per_candidate)
        );
        Ok(())
    }

    /// 层1：代码构造的默认方案与 serde 缺省一致（Race）
    #[test]
    fn default_scheme_is_race() {
        assert_eq!(SearchConfig::default().scheme, SearchScheme::Race);
    }

    /// 层1：未编入 `audit-arms` 时选中 UCB / SH 必须明确报错，不静默退回；均匀分配仍可用
    #[cfg(not(feature = "audit-arms"))]
    #[test]
    fn audit_arms_missing_is_loud() -> Result<()> {
        let _serial = serial();
        let game = testutil::basic_game()?;
        let actions = stub_actions(2);

        let ucb = FlatSearch::<BasicGame>::new(SearchConfig::default().with_scheme(SearchScheme::Ucb));
        let mut rng = StdRng::seed_from_u64(7);
        let err = ucb
            .search_with(&game, &actions, &mut rng, |_g, a, s| Ok(stub_score(a, s)))
            .expect_err("ucb 未编入应报错")
            .to_string();
        assert!(err.contains("audit-arms"), "错误信息应指明所需 feature：{err}");

        let sh = FlatSearch::<BasicGame>::new(SearchConfig::default().with_scheme(SearchScheme::sh(8)));
        let mut rng = StdRng::seed_from_u64(7);
        let err = sh
            .search_with(&game, &actions, &mut rng, |_g, a, s| Ok(stub_score(a, s)))
            .expect_err("sh 未编入应报错")
            .to_string();
        assert!(err.contains("audit-arms"), "错误信息应指明所需 feature：{err}");

        // 均匀分配（Ucb + use_ucb = false）是生产可选路径，不随对照臂门控
        let uniform = FlatSearch::<BasicGame>::new(
            SearchConfig::default()
                .with_scheme(SearchScheme::Ucb)
                .with_ucb(false)
                .with_search_n(4),
        );
        let mut rng = StdRng::seed_from_u64(7);
        assert!(
            uniform
                .search_with(&game, &actions, &mut rng, |_g, a, s| Ok(stub_score(a, s)))
                .is_ok(),
            "均匀分配是生产路径"
        );
        Ok(())
    }
    /// 层1：显式 UCB 时逐位不变，且忽略 SH ranker、探针 `sh_rounds` 为空
    #[cfg(feature = "audit-arms")]
    #[test]
    fn ucb_default_golden_unchanged() -> Result<()> {
        let _serial = serial();
        let game = testutil::basic_game()?;
        let actions = game.list_actions()?;
        let cfg = SearchConfig::default()
            .with_search_n(12)
            .with_search_group_size(4)
            .with_scheme(SearchScheme::Ucb);
        assert_eq!(cfg.scheme, SearchScheme::Ucb);

        let sink_base = Arc::new(Mutex::new(Vec::new()));
        let mut rng_base = StdRng::seed_from_u64(2026);
        let fs_base = FlatSearch::<BasicGame>::new(cfg.clone())
            .with_parallel(false)
            .with_probe(sink_base.clone());
        let base = fs_base.search_with(&game, &actions, &mut rng_base, |_g, a, s| Ok(stub_score(a, s)))?;

        let sink_ranker = Arc::new(Mutex::new(Vec::new()));
        let mut rng_ranker = StdRng::seed_from_u64(2026);
        let fs_ranker = FlatSearch::<BasicGame>::new(cfg)
            .with_parallel(false)
            .with_probe(sink_ranker.clone());
        let with_ranker = fs_ranker.search_with_terminal_and_ranker(
            &game,
            &actions,
            &mut rng_ranker,
            |_g, a, s| {
                Ok(RolloutOutcome {
                    score: stub_score(a, s),
                    terminal: NoTerminal,
                })
            },
            Some(|_view: &ShRoundView<'_, NoTerminalStats>| -> Result<ShRanking> {
                bail!("Ucb 模式下不得调用 SH ranker")
            }),
        )?;

        assert_eq!(base.best_action_idx, with_ranker.best_action_idx);
        for (x, y) in base.action_results.iter().zip(with_ranker.action_results.iter()) {
            assert_eq!(x.count(), y.count());
            assert_eq!(x.mean().to_bits(), y.mean().to_bits());
            assert_eq!(
                x.weighted_mean(base.radical_factor).to_bits(),
                y.weighted_mean(with_ranker.radical_factor).to_bits()
            );
        }
        assert!(sink_base.lock().expect("探针锁")[0].sh_rounds.is_empty());
        assert!(sink_ranker.lock().expect("探针锁")[0].sh_rounds.is_empty());
        Ok(())
    }
}
