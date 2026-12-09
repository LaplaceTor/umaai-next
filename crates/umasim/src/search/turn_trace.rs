//! 逐回合搜索观测的基类型
//!
//! 一行 = 某个决策点上的一次搜索。字段只覆盖引擎能直接观测的量；剧本专属列
//! （手写对照分、运气分解、D-ARC 门控）由剧本仓在自己的扩展结构里补，不在这里占位。
//!
//! 本类型不跑局：构造方负责推进到决策点并调用搜索，这里只做观测的规范化。

use serde::Serialize;

use crate::search::{ActionResult, SearchOutput, SearchProbe};

/// 单个决策点的搜索观测（基类型）
///
/// `expected` / `selected` / `best` 三个分都是**搜索口径**（PT 项按 `pt_favor_rate` 放大），
/// 与终局得分不同量纲；换算归调用方。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TurnTraceBase {
    /// 回合（0 基）
    pub turn: usize,
    /// 规则主种子（同一局内各行相同）
    pub seed: u64,
    /// 决策面标签（基础局恒 "train"；剧本可填 "advice" / "event"）
    pub surface: &'static str,
    /// 参与本次搜索的候选数
    pub candidates: usize,
    /// 中选候选的加权均值（搜索排序口径）
    pub expected: f64,
    /// 中选候选的 rollout 样本标准差
    pub stdev: f64,
    /// 中选候选的算术均值
    pub selected: f64,
    /// 各候选算术均值的最大值
    pub best: f64,
    /// 决策点的阶段键
    pub stage_key: u64,
}

impl TurnTraceBase {
    /// 从一次搜索的探针与输出构造观测
    ///
    /// 中选候选按 `out.best_action_idx` 取（加权均值口径），不是调用方实际执行的动作。
    #[must_use]
    pub fn from_search<A, D>(seed: u64, surface: &'static str, probe: &SearchProbe, out: &SearchOutput<A, D>) -> Self {
        let chosen = out.action_results.get(out.best_action_idx);
        let expected = chosen.map_or(0.0, |result| result.weighted_mean(out.radical_factor));
        let stdev = chosen.map_or(0.0, ActionResult::stdev);
        let selected = chosen.map_or(0.0, ActionResult::mean);
        let best = out
            .action_results
            .iter()
            .map(ActionResult::mean)
            .fold(f64::NEG_INFINITY, f64::max);
        Self {
            turn: probe.turn,
            seed,
            surface,
            candidates: probe.candidates,
            expected,
            stdev,
            selected,
            best: if best.is_finite() { best } else { 0.0 },
            stage_key: probe.stage_key,
        }
    }
}
