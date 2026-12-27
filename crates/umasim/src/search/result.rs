//! 搜索结果
//!
//! 单轴评分分布统计与搜索输出。排序只用一条评分口径（见 `FlatSearchGame::search_score`），
//! 终局多维观测另由 `search::terminal` 承载，两者互不影响。

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::fmt::Display;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use super::terminal::NoTerminalStats;

/// 单个动作的搜索结果
///
/// 统计多次模拟的分数样本，支持均值、标准差与排名加权平均分。加权口径按
/// 「同分样本共用一个排名中点」实现，与旧直方图逐位一致；不再受分数上界约束。
#[derive(Debug, Clone)]
pub struct ActionResult {
    /// 非负整数截断后的分数样本（按需惰性排序）
    scores: RefCell<Vec<u32>>,
    /// `scores` 当前是否已升序排列
    sorted: Cell<bool>,
    /// 模拟次数
    num: u32,
    /// 分数总和
    pub sum: f64,
    /// 分数平方和
    pub sum_sq: f64,
    /// 最小分数
    min_score: f64,
    /// 最大分数
    max_score: f64,
    /// 缓存的加权平均分：`(radical_factor, result)`
    cached_weighted: Cell<Option<(f64, f64)>>,
}

impl Default for ActionResult {
    fn default() -> Self {
        Self::new()
    }
}

impl ActionResult {
    /// 创建空的搜索结果
    pub fn new() -> Self {
        Self::with_capacity(0)
    }

    /// 创建空的搜索结果并预留样本容量
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self {
            scores: RefCell::new(Vec::with_capacity(capacity)),
            sorted: Cell::new(true),
            num: 0,
            sum: 0.0,
            sum_sq: 0.0,
            min_score: f64::MAX,
            max_score: f64::MIN,
            cached_weighted: Cell::new(None),
        }
    }

    /// 加入一次模拟结果
    ///
    /// 样本按非负整数截断保存；均值 / 标准差仍用原始分数。
    pub fn add(&mut self, score: f64) {
        self.num += 1;
        self.sum += score;
        self.sum_sq += score * score;
        self.min_score = self.min_score.min(score);
        self.max_score = self.max_score.max(score);
        self.scores.get_mut().push(score.max(0.0) as u32);
        self.sorted.set(false);
        self.cached_weighted.set(None);
    }

    /// 模拟次数
    pub fn count(&self) -> u32 {
        self.num
    }

    /// 算术平均值；无样本时返回 `0`
    pub fn mean(&self) -> f64 {
        if self.num == 0 {
            return 0.0;
        }
        self.sum / self.num as f64
    }

    /// 样本标准差（贝塞尔校正）；样本数 ≤ 1 时返回 `0`
    pub fn stdev(&self) -> f64 {
        if self.num <= 1 {
            return 0.0;
        }
        let n = self.num as f64;
        let variance = (self.sum_sq - self.sum * self.sum / n) / (n - 1.0);
        variance.max(0.0).sqrt()
    }

    /// 组内样本平方和（`Σ(x−x̄)²`），用于合并方差估计
    ///
    /// 供搜索内核按实测分数尺度校准 UCB 的探索项；不参与排序。
    pub fn sample_ss(&self) -> f64 {
        if self.num == 0 {
            return 0.0;
        }
        let n = self.num as f64;
        (self.sum_sq - self.sum * self.sum / n).max(0.0)
    }

    /// 排名加权平均分：按 `rank_ratio^radical_factor` 加权，越大越偏高分尾部
    ///
    /// `radical_factor = 0` 时退化为普通均值。结果按 `radical_factor` 缓存，
    /// 同一次搜索内多候选共用同一因子，故每个候选只算一次。
    pub fn weighted_mean(&self, radical_factor: f64) -> f64 {
        if self.num == 0 {
            return 0.0;
        }
        if radical_factor.abs() < 1e-6 {
            return self.mean();
        }
        if let Some((cached_rf, cached_result)) = self.cached_weighted.get()
            && (cached_rf - radical_factor).abs() < 1e-9
        {
            return cached_result;
        }
        let result = self.compute_weighted_mean(radical_factor);
        self.cached_weighted.set(Some((radical_factor, result)));
        result
    }

    /// 按排名加权均值的全序比较（`total_cmp` 内核，含 NaN 时也是全序）
    ///
    /// 只统一「两个候选的加权均值谁大」这一比较；平局后的优先级（`engine_pick`、
    /// 上一轮顺序、下标）仍由各调度器自己决定。
    pub fn cmp_weighted_mean(&self, other: &Self, radical_factor: f64) -> Ordering {
        self.weighted_mean(radical_factor)
            .total_cmp(&other.weighted_mean(radical_factor))
    }

    /// 不含缓存的加权平均分计算
    ///
    /// `rank_ratio` 取「累计到当前同分样本组的样本比例」，组内样本按中点计权。
    /// 仅在尚未排序时原地执行一次不稳定排序，随后按升序扫描连续同分组，
    /// 浮点累加顺序逐项一致。
    fn compute_weighted_mean(&self, radical_factor: f64) -> f64 {
        if !self.sorted.get() {
            self.scores.borrow_mut().sort_unstable();
            self.sorted.set(true);
        }
        let scores = self.scores.borrow();
        let n_inv = 1.0 / self.num as f64;
        let mut index = 0usize;
        let mut weighted_sum = 0.0;
        let mut weight_total = 0.0;
        while index < scores.len() {
            let score = scores[index];
            let mut end = index + 1;
            while end < scores.len() && scores[end] == score {
                end += 1;
            }
            let count = (end - index) as f64;
            let rank_ratio = (index as f64 + 0.5 * count) * n_inv;
            let weight = rank_ratio.powf(radical_factor);
            weighted_sum += weight * count * f64::from(score);
            weight_total += weight * count;
            index = end;
        }

        if weight_total > 0.0 {
            weighted_sum / weight_total
        } else {
            self.mean()
        }
    }

    /// 最小分数；无样本时返回 `0`
    pub fn min(&self) -> f64 {
        if self.num == 0 { 0.0 } else { self.min_score }
    }

    /// 最大分数；无样本时返回 `0`
    pub fn max(&self) -> f64 {
        if self.num == 0 { 0.0 } else { self.max_score }
    }
}

/// 按 rollout 序号对齐的原始分
///
/// 教师数据采集用：一次搜索内各候选的第 k 次 rollout 共享 CRN 种子，只有按下标
/// 对齐才能做 cross-fitting、对抗 winner curse。失败序号必须留 `None`，不能从
/// `Vec` 里删掉，否则后续元素会与其他候选错位。
#[derive(Debug, Clone)]
pub struct OrderedRollouts {
    /// 本次搜索的根种子（CRN 起点）
    pub root_seed: u64,
    /// 候选下标 → 按 rollout 序号的原始分（失败为内层 `None`）
    pub per_candidate: Vec<Vec<Option<f64>>>,
}

/// 搜索输出
///
/// 第二个类型参数是终局统计（不参与排序）：未接入观测的剧本为 ZST
/// [`NoTerminalStats`]，占用为零——注意**不是**空 `Vec`。
#[derive(Debug, Clone)]
pub struct SearchOutput<A, D = NoTerminalStats> {
    /// 动作列表
    pub actions: Vec<A>,
    /// 各动作的搜索结果（下标与 `actions` 对齐）
    pub action_results: Vec<ActionResult>,
    /// 各动作的终局多维统计（下标与 `actions` 对齐）
    pub terminal_results: Vec<D>,
    /// 最优动作索引（按加权平均分）
    pub best_action_idx: usize,
    /// 本次搜索使用的激进度因子
    pub radical_factor: f64,
    /// 按 rollout 序号保留的有序原始分；未开启采集时为 `None`
    pub ordered_rollouts: Option<OrderedRollouts>,
}

/// 手写而非 `derive(Default)`：后者会给泛型参数加上多余的 `A: Default` 约束，
/// 而空 `Vec<A>` 本就不需要 `A` 可默认构造。
impl<A, D> Default for SearchOutput<A, D> {
    fn default() -> Self {
        Self {
            actions: Vec::new(),
            action_results: Vec::new(),
            terminal_results: Vec::new(),
            best_action_idx: 0,
            radical_factor: 0.0,
            ordered_rollouts: None,
        }
    }
}

impl<A, D> SearchOutput<A, D> {
    /// 创建不带终局统计的搜索输出
    pub fn new(actions: Vec<A>, action_results: Vec<ActionResult>, radical_factor: f64) -> Self {
        Self::with_terminals(actions, action_results, Vec::new(), radical_factor)
    }

    /// 创建带终局多维统计的搜索输出（顺带算出最优动作下标）
    pub fn with_terminals(
        actions: Vec<A>,
        action_results: Vec<ActionResult>,
        terminal_results: Vec<D>,
        radical_factor: f64,
    ) -> Self {
        let best_action_idx = action_results
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| a.cmp_weighted_mean(b, radical_factor))
            .map(|(i, _)| i)
            .unwrap_or(0);

        Self {
            actions,
            action_results,
            terminal_results,
            best_action_idx,
            radical_factor,
            ordered_rollouts: None,
        }
    }

    /// 创建带终局多维统计且由调用方显式指定最优动作下标的搜索输出
    ///
    /// 用于仅在存活集内裁决的场景（如 SH），避免已淘汰候选被选为最优动作。
    pub fn with_terminals_and_best(
        actions: Vec<A>,
        action_results: Vec<ActionResult>,
        terminal_results: Vec<D>,
        radical_factor: f64,
        best_action_idx: usize,
    ) -> Result<Self> {
        ensure!(
            best_action_idx < action_results.len(),
            "best_action_idx ({best_action_idx}) 超出候选数 ({})",
            action_results.len()
        );
        Ok(Self {
            actions,
            action_results,
            terminal_results,
            best_action_idx,
            radical_factor,
            ordered_rollouts: None,
        })
    }

    /// 获取最优动作
    pub fn best_action(&self) -> &A {
        &self.actions[self.best_action_idx]
    }

    /// 获取最优动作的搜索结果
    pub fn best_result(&self) -> &ActionResult {
        &self.action_results[self.best_action_idx]
    }
}

impl<A: Display, D> SearchOutput<A, D> {
    /// 各动作的均分 / 加权均分 / 标准差（供上层输出与对照）
    pub fn to_scores(&self) -> Vec<ScoreEntry> {
        self.actions
            .iter()
            .enumerate()
            .map(|(i, action)| {
                let r = &self.action_results[i];
                ScoreEntry {
                    action: action.to_string(),
                    radical_factor: self.radical_factor,
                    count: r.count() as i64,
                    mean: r.mean(),
                    weighted_mean: r.weighted_mean(self.radical_factor),
                    stdev: r.stdev(),
                }
            })
            .collect()
    }
}

/// 动作的分数统计条目
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScoreEntry {
    /// 动作的展示文本
    pub action: String,
    /// 统计所用的激进度因子
    pub radical_factor: f64,
    /// 样本数
    pub count: i64,
    /// 算术均值
    pub mean: f64,
    /// 排名加权均值
    pub weighted_mean: f64,
    /// 样本标准差
    pub stdev: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 排序版加权均值（重构前的实现，供 bit-equal 对拍）
    fn legacy_weighted_mean(samples: &[u32], radical_factor: f64) -> f64 {
        if samples.is_empty() {
            return 0.0;
        }
        let n_inv = 1.0 / samples.len() as f64;
        let mut sorted = samples.to_vec();
        sorted.sort_unstable();
        let mut index = 0usize;
        let mut weighted_sum = 0.0;
        let mut weight_total = 0.0;
        while index < sorted.len() {
            let score = sorted[index];
            let mut end = index;
            while end < sorted.len() && sorted[end] == score {
                end += 1;
            }
            let count = (end - index) as f64;
            let rank_ratio = (index as f64 + 0.5 * count) * n_inv;
            let weight = rank_ratio.powf(radical_factor);
            weighted_sum += weight * count * f64::from(score);
            weight_total += weight * count;
            index = end;
        }
        if weight_total > 0.0 {
            weighted_sum / weight_total
        } else {
            sorted.iter().map(|&score| f64::from(score)).sum::<f64>() / sorted.len() as f64
        }
    }

    /// 层1：桶遍历与排序版逐位一致（10⁵ 个随机样本点，含同分重复与激进度 0）
    #[test]
    fn test_weighted_mean_buckets_bit_equal() {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut points = 0usize;
        for case in 0..1000 {
            let n = (next() % 128) as usize;
            let mut samples = Vec::with_capacity(n);
            for _ in 0..n {
                samples.push((next() % 50_000) as u32);
            }
            let rf = (next() % 4999 + 1) as f64 / 100.0;
            let want = legacy_weighted_mean(&samples, rf);
            let mut result = ActionResult::new();
            for &score in &samples {
                result.add(f64::from(score));
            }
            let got = result.weighted_mean(rf);
            assert_eq!(got.to_bits(), want.to_bits(), "case={case} n={n} rf={rf}");
            points += n;
        }
        assert!(points >= 50_000, "样本点不足：{points}");
    }

    /// 层1：等频双峰按排名加权，桶边界沿用钳位口径
    #[test]
    fn test_weighted_mean_two_score_groups() {
        let mut result = ActionResult::new();
        result.add(20_000.0);
        result.add(80_000.0);
        assert_eq!(result.weighted_mean(0.0), 50_000.0, "激进度 0 使用普通均值");
        assert_eq!(result.weighted_mean(1.0), 65_000.0, "等频双峰按排名加权");

        // 负分落 0、超过旧上界的分数不再截断：110k 必须按真实分值参与加权
        let mut high = ActionResult::new();
        high.add(0.0);
        high.add(110_000.0);
        assert_eq!(high.weighted_mean(1.0), 82_500.0);
    }

    /// 层1：退化样本取中性值，不 panic
    #[test]
    fn test_degenerate() {
        let empty = ActionResult::new();
        assert_eq!(empty.count(), 0);
        assert_eq!(empty.mean(), 0.0);
        assert_eq!(empty.stdev(), 0.0);
        assert_eq!(empty.weighted_mean(1.0), 0.0);
        assert_eq!(empty.min(), 0.0);
        assert_eq!(empty.max(), 0.0);

        let mut one = ActionResult::new();
        one.add(7.0);
        assert_eq!(one.count(), 1);
        assert_eq!(one.mean(), 7.0);
        assert_eq!(one.stdev(), 0.0);
        assert_eq!(one.min(), 7.0);
        assert_eq!(one.max(), 7.0);
    }

    /// 层1：最优动作按下标选出，终局统计与动作同长
    #[test]
    fn test_best_action_idx() {
        let mut low = ActionResult::new();
        low.add(10.0);
        let mut high = ActionResult::new();
        high.add(90.0);
        let out = SearchOutput::with_terminals(
            vec!["low", "high"],
            vec![low, high],
            vec![NoTerminalStats, NoTerminalStats],
            1.0,
        );
        assert_eq!(out.best_action_idx, 1);
        assert_eq!(*out.best_action(), "high");
        assert_eq!(out.best_result().mean(), 90.0);
        assert_eq!(out.terminal_results.len(), out.actions.len());
    }

    /// 层1：`with_terminals_and_best` 尊重显式下标，越界时报错
    #[test]
    fn test_with_terminals_and_best() -> Result<()> {
        let mut low = ActionResult::new();
        low.add(10.0);
        let mut high = ActionResult::new();
        high.add(90.0);

        let out = SearchOutput::with_terminals_and_best(
            vec!["low", "high"],
            vec![low.clone(), high.clone()],
            vec![NoTerminalStats, NoTerminalStats],
            0.0,
            0,
        )?;
        assert_eq!(out.best_action_idx, 0);
        assert_eq!(*out.best_action(), "low");

        let oob = SearchOutput::with_terminals_and_best(
            vec!["low", "high"],
            vec![low, high],
            vec![NoTerminalStats, NoTerminalStats],
            0.0,
            2,
        );
        assert!(oob.is_err(), "越界的 best_action_idx 必须报错");
        Ok(())
    }

    /// 层1：多轮增量 `add` 与 `weighted_mean` 交错调用时，惰性排序与缓存正确失效并逐位一致
    #[test]
    fn test_incremental_add_interleaved_with_weighted_mean() {
        let mut result = ActionResult::with_capacity(64);
        let mut all_samples = Vec::new();
        let rounds: &[&[u32]] = &[
            &[40_000, 10_000, 25_000, 25_000],
            &[5_000, 50_000, 25_000, 120_000],
            &[0, 10_000, 10_000, 35_000, 15_000],
        ];
        for batch in rounds {
            for &s in *batch {
                result.add(f64::from(s));
                all_samples.push(s);
            }
            for &rf in &[1.0, 5.0, 2.5] {
                let got = result.weighted_mean(rf);
                let want = legacy_weighted_mean(&all_samples, rf);
                assert_eq!(got.to_bits(), want.to_bits(), "rf={rf} n={}", all_samples.len());
            }
            // 同因子二次读取命中缓存
            assert_eq!(
                result.weighted_mean(2.5).to_bits(),
                legacy_weighted_mean(&all_samples, 2.5).to_bits()
            );
        }
    }

    /// 层1：`radical_factor = 0.0` 走均值快路径，不触发排序
    #[test]
    fn test_weighted_mean_zero_radical_factor_skips_sort() {
        let mut result = ActionResult::new();
        result.add(30_000.5);
        result.add(10_000.5);
        result.add(20_000.5);
        assert!(!result.sorted.get(), "add 后应标记为未排序");
        assert_eq!(result.weighted_mean(0.0), result.mean());
        assert!(!result.sorted.get(), "radical_factor = 0.0 不应触发排序");
    }

    /// 层1：负分在加权口径中钳位为 0，而均值 / 最值保留原始值
    #[test]
    fn test_negative_score_clamping_and_single_sample() {
        let mut single_neg = ActionResult::new();
        single_neg.add(-123.5);
        assert_eq!(single_neg.mean(), -123.5);
        assert_eq!(single_neg.min(), -123.5);
        assert_eq!(single_neg.max(), -123.5);
        assert_eq!(single_neg.weighted_mean(0.0), -123.5);
        assert_eq!(single_neg.weighted_mean(1.0), 0.0);

        let mut mixed = ActionResult::new();
        mixed.add(-500.0);
        mixed.add(20_000.0);
        assert_eq!(mixed.mean(), 9_750.0);
        assert_eq!(mixed.weighted_mean(0.0), 9_750.0);
        // 负分落 0 后为 [0, 20_000]，与 legacy([0, 20_000], 1.0) 逐位一致
        let want = legacy_weighted_mean(&[0, 20_000], 1.0);
        assert_eq!(mixed.weighted_mean(1.0).to_bits(), want.to_bits());
    }

    /// 层1：克隆前后独立，修改一份不影响另一份，且保持 `Send`
    #[test]
    fn test_clone_independence_and_send() {
        fn assert_send<T: Send>() {}
        assert_send::<ActionResult>();

        let mut orig = ActionResult::with_capacity(8);
        orig.add(30_000.0);
        orig.add(10_000.0);
        let cloned_before_sort = orig.clone();

        let orig_wm = orig.weighted_mean(2.0);
        let mut cloned_after_sort = orig.clone();
        cloned_after_sort.add(90_000.0);

        assert_eq!(cloned_before_sort.weighted_mean(2.0).to_bits(), orig_wm.to_bits());
        assert_eq!(orig.weighted_mean(2.0).to_bits(), orig_wm.to_bits());
        assert_eq!(
            cloned_after_sort.weighted_mean(2.0).to_bits(),
            legacy_weighted_mean(&[30_000, 10_000, 90_000], 2.0).to_bits()
        );
    }
}
