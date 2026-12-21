//! 风险目标（D-ARC 阶段 1 的引擎版）
//!
//! 从剧本仓平移的纯计算模块：在 CRN 对齐的逐候选 rollout 分布上，结合右尾条件期望
//! UC VaR 与连续缩放的配对中位数护栏，计算风险预算 λ 与综合目标分。
//! 安全门控由调用方填，本模块不读任何局面状态。

use anyhow::{Result, bail};
use serde::Deserialize;
use umaai_core::stats;

use super::row_mean;

/// 风险控制配置
///
/// 与 [`P90Config`](crate::luck::P90Config) 同契约：可直接从 TOML / JSON 反序列化，
/// 缺字段走 [`Default`]（剧本配置只写要覆盖的项），未知键严格报错。
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RiskConfig {
    /// 右尾条件期望分位带宽 α ∈ (0, 1]
    pub alpha: f64,
    /// 风险预算上限 λ_max ∈ [0, 1]
    pub lambda_max: f64,
    /// Logistic 调度斜率 k > 0
    pub k: f64,
    /// Logistic 中心阈值 z0
    pub z0: f64,
    /// 硬死区运气 Z 下界（z ≤ z_cut 时 λ ≡ 0）
    pub z_cut: f64,
    /// 硬死区风险预算下界（λ_raw < λ_ε 时 λ ≡ 0）
    pub lambda_eps: f64,
    /// 相对中位数护栏容差系数 c_δ ≥ 0
    pub delta_ratio: f64,
    /// 无法取得 σ_rem 时的绝对保底容差 δ_floor ≥ 0
    pub delta_floor: f64,
    /// 中位数护栏软罚系数 μ ≥ 0（0 = 零罚快路径）
    pub mu: f64,
    /// 早盘保护回合数（调用方折算成 `gate.early_turn`）
    pub min_turn: i32,
}

impl Default for RiskConfig {
    fn default() -> Self {
        Self {
            alpha: 0.15,
            lambda_max: 0.35,
            k: 2.5,
            z0: 0.75,
            z_cut: 0.20,
            lambda_eps: 0.02,
            delta_ratio: 0.15,
            delta_floor: 150.0,
            mu: 0.0,
            min_turn: 12,
        }
    }
}

impl RiskConfig {
    /// 校验全部超参范围与有限性；`total_turns` 是回合总数上界
    pub fn validate(&self, total_turns: i32) -> Result<()> {
        if !self.alpha.is_finite() || self.alpha <= 0.0 || self.alpha > 1.0 {
            bail!("alpha 应在 (0, 1]（当前 {}）", self.alpha);
        }
        if !self.lambda_max.is_finite() || !(0.0..=1.0).contains(&self.lambda_max) {
            bail!("lambda_max 应在 [0, 1]（当前 {}）", self.lambda_max);
        }
        if !self.k.is_finite() || self.k <= 0.0 {
            bail!("k 应为正有限数（当前 {}）", self.k);
        }
        if !self.z0.is_finite() {
            bail!("z0 应为有限数（当前 {}）", self.z0);
        }
        if !self.z_cut.is_finite() {
            bail!("z_cut 应为有限数（当前 {}）", self.z_cut);
        }
        if !self.lambda_eps.is_finite() || self.lambda_eps < 0.0 || self.lambda_eps >= 1.0 {
            bail!("lambda_eps 应在 [0, 1)（当前 {}）", self.lambda_eps);
        }
        if !self.delta_ratio.is_finite() || self.delta_ratio < 0.0 {
            bail!("delta_ratio 应为非负有限数（当前 {}）", self.delta_ratio);
        }
        if !self.delta_floor.is_finite() || self.delta_floor < 0.0 {
            bail!("delta_floor 应为非负有限数（当前 {}）", self.delta_floor);
        }
        if !self.mu.is_finite() || self.mu < 0.0 {
            bail!("mu 应为非负有限数（当前 {}）", self.mu);
        }
        if !(0..=total_turns).contains(&self.min_turn) {
            bail!("min_turn 应在 0..={total_turns}（当前 {}）", self.min_turn);
        }
        Ok(())
    }
}

/// 安全门控（任一激活则强制压零 λ；由调用方计算后填入）
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RiskGate {
    /// 早盘保护回合未过（`turn < cfg.min_turn`）
    pub early_turn: bool,
    /// 自选比赛义务区间临近
    pub obligation_pending: bool,
    /// 剧本专属门控（如未来若干回合内有未达标的检查点；由调用方判定）
    pub scenario_blocked: bool,
    /// 马娘存在任意异常状态
    pub ill: bool,
}

impl RiskGate {
    /// 门控是否全部放行
    #[must_use]
    pub const fn is_safe(self) -> bool {
        !self.early_turn && !self.obligation_pending && !self.scenario_blocked && !self.ill
    }
}

/// 风险排序的输入上下文（运气 Z、剩余不确定度与门控）
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RiskContext {
    /// 实时运气 Z 值（缺失表示不可用）
    pub z_luck: Option<f64>,
    /// 剩余不确定度 σ_rem（缺失时用 `delta_floor` 兜底）
    pub sigma_rem: Option<f64>,
    /// 安全门控
    pub gate: RiskGate,
}

/// 单个候选的风险评估结果
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RiskPick {
    /// 候选在输入切片中的位置下标
    pub index: usize,
    /// 算术均值
    pub mean: f64,
    /// 右尾条件期望 UC VaR
    pub ucvar: f64,
    /// 相对基准动作的配对差分中位数损失
    pub median_loss: f64,
    /// 连续缩放后的中位数护栏软罚项
    pub penalty: f64,
    /// 综合目标分 J
    pub objective: f64,
    /// 本次生效的风险预算 λ
    pub lambda: f64,
    /// 本次生效的容差 δ
    pub delta: f64,
}

/// 计算带硬死区与安全门控的生效风险预算 λ
///
/// 门控关闭、`lambda_max <= 0`、`z_luck` 缺失/非有限、`z <= z_cut` 或 Logistic
/// 原值小于 `lambda_eps` 时严格返回 `0.0`。
#[must_use]
pub fn effective_lambda(cfg: &RiskConfig, z_luck: Option<f64>, gate: RiskGate) -> f64 {
    if !gate.is_safe()
        || !cfg.lambda_max.is_finite()
        || cfg.lambda_max <= 0.0
        || !cfg.k.is_finite()
        || cfg.k <= 0.0
        || !cfg.z0.is_finite()
        || !cfg.z_cut.is_finite()
        || !cfg.lambda_eps.is_finite()
    {
        return 0.0;
    }
    let Some(z) = z_luck.filter(|v| v.is_finite()) else {
        return 0.0;
    };
    if z <= cfg.z_cut {
        return 0.0;
    }
    let raw = cfg.lambda_max / (1.0 + (-cfg.k * (z - cfg.z0)).exp());
    if !raw.is_finite() || raw < cfg.lambda_eps {
        0.0
    } else {
        raw
    }
}

/// 计算生效的中位数护栏相对容差 δ
fn effective_delta(cfg: &RiskConfig, sigma_rem: Option<f64>) -> f64 {
    match sigma_rem {
        Some(sigma) if sigma.is_finite() && sigma > 0.0 => cfg.delta_ratio * sigma,
        _ => cfg.delta_floor,
    }
}

/// 计算右尾条件期望 UC VaR 及对应的经验上 α 分位阈值 q̂
///
/// 这不是普通分位：按样本降序累计 α 比例的质量，边界样本只取剩余那一部分；
/// `q̂` 取降序第 `⌊α·n⌋` 项，使 Rockafellar-Uryasev 影响函数虚拟样本
/// `ψ_i = (1 - λ) z_i + λ (q̂ + max(z_i - q̂, 0) / α)` 的样本均值精确等于
/// `(1 - λ) mean + λ ucvar`。
fn var_and_ucvar(samples: &[f64], alpha: f64, mean: f64) -> (f64, f64) {
    if !alpha.is_finite() || alpha <= 0.0 || alpha >= 1.0 || samples.len() <= 1 {
        let q_hat = samples.first().copied().unwrap_or(mean);
        return (q_hat, mean);
    }
    let n = samples.len();
    // 只取降序前 ceil(α·n)+1 个：边界样本之后的样本权重为 0，全量排序是白做
    // （select_nth 先就位边界，再只对前缀排序；前缀顺序与全排序一致，累加逐位相同）
    let take = ((alpha * n as f64).ceil() as usize + 1).min(n);
    let mut sorted = samples.to_vec();
    sorted.select_nth_unstable_by(take - 1, |a, b| b.total_cmp(a));
    sorted[..take].sort_by(|a, b| b.total_cmp(a));
    let step = 1.0 / n as f64;
    let mut remaining = alpha;
    let mut weighted_sum = 0.0;
    for &value in &sorted[..take] {
        if remaining <= 0.0 {
            break;
        }
        let weight = remaining.min(step);
        weighted_sum += value * weight;
        remaining -= weight;
    }
    let q_idx = ((alpha * n as f64).floor() as usize).min(n - 1);
    (sorted[q_idx], weighted_sum / alpha)
}

/// 计算右尾条件期望 UC VaR（边界样本按剩余质量线性加权）
fn ucvar_alpha(samples: &[f64], alpha: f64, mean: f64) -> f64 {
    var_and_ucvar(samples, alpha, mean).1
}

/// 是否启用右尾影响函数（`λ = 0` 或 `α >= 1` 退化为纯均值 `ψ_i = z_i`）
#[inline]
fn uses_tail_influence(alpha: f64, lambda: f64) -> bool {
    lambda.is_finite() && lambda > 0.0 && alpha.is_finite() && alpha > 0.0 && alpha < 1.0
}

/// 单条样本的 Rockafellar-Uryasev 影响函数虚拟值
#[inline]
fn influence_value(z: f64, q_hat: f64, alpha: f64, lambda: f64) -> f64 {
    (1.0 - lambda) * z + lambda * (q_hat + (z - q_hat).max(0.0) / alpha)
}

/// 计算样本切片的均值与标准误（两遍法，无偏 `n - 1` 样本方差）
fn mean_and_se(values: &[f64]) -> (f64, f64) {
    let n = values.len();
    if n == 0 {
        return (0.0, 0.0);
    }
    let mean = values.iter().sum::<f64>() / n as f64;
    if n == 1 {
        return (mean, 0.0);
    }
    let ss: f64 = values.iter().map(|&v| (v - mean) * (v - mean)).sum();
    let se = (ss / ((n - 1) as f64 * n as f64)).max(0.0).sqrt();
    (mean, se)
}

/// 在共同有效且有限的 CRN 槽位上，用影响函数估计综合目标差分 `J(a) - J(b)` 及标准误
///
/// 仅统计 `row_a` 与 `row_b` 同槽位均为 `Some` 且有限的样本对；配对数 `< 2` 时返回
/// `(pair_count, 0.0, 0.0)`。当 `λ > 0` 且 `α < 1` 时，对两条配对序列分别构造
/// Rockafellar-Uryasev 影响函数虚拟样本并求配对差分 `d_i = ψ_a[i] - ψ_b[i]` 的均值与
/// 标准误；当 `λ == 0` 或 `α >= 1` 时退化为 `ψ_i = z_i`（与纯均值配对差分等价）。
#[must_use]
pub fn paired_objective_diff(
    row_a: &[Option<f64>],
    row_b: &[Option<f64>],
    alpha: f64,
    lambda: f64,
) -> (usize, f64, f64) {
    let mut a_vals = Vec::new();
    let mut b_vals = Vec::new();
    for (va, vb) in row_a.iter().zip(row_b.iter()) {
        if let (Some(a), Some(b)) = (*va, *vb)
            && a.is_finite()
            && b.is_finite()
        {
            a_vals.push(a);
            b_vals.push(b);
        }
    }
    let pair_count = a_vals.len();
    if pair_count < 2 {
        return (pair_count, 0.0, 0.0);
    }
    let diffs: Vec<f64> = if uses_tail_influence(alpha, lambda) {
        let mean_a = a_vals.iter().sum::<f64>() / pair_count as f64;
        let mean_b = b_vals.iter().sum::<f64>() / pair_count as f64;
        let (q_a, _) = var_and_ucvar(&a_vals, alpha, mean_a);
        let (q_b, _) = var_and_ucvar(&b_vals, alpha, mean_b);
        a_vals
            .iter()
            .zip(b_vals.iter())
            .map(|(&a, &b)| influence_value(a, q_a, alpha, lambda) - influence_value(b, q_b, alpha, lambda))
            .collect()
    } else {
        a_vals.iter().zip(b_vals.iter()).map(|(&a, &b)| a - b).collect()
    };
    let (mean_d, se_if) = mean_and_se(&diffs);
    (pair_count, mean_d, se_if)
}

/// 估计单条样本序列的综合目标值 `J = (1 - λ) Mean + λ UCVaR_α` 及影响函数标准误
///
/// 过滤非有限样本后，空输入返回 `None`，单样本返回 `Some((1, z0, 0.0))`；其余返回
/// `Some((n, mean_psi, se_if))`，其中 `mean_psi` 等于 `(1 - λ) Mean + λ UCVaR_α`，
/// `se_if` 基于影响函数虚拟样本的无偏 `n - 1` 样本方差计算。
#[must_use]
pub fn objective_estimate_with_se(samples: &[f64], alpha: f64, lambda: f64) -> Option<(usize, f64, f64)> {
    let finite: Vec<f64> = samples.iter().copied().filter(|v| v.is_finite()).collect();
    let n = finite.len();
    if n == 0 {
        return None;
    }
    if n == 1 {
        return Some((1, finite[0], 0.0));
    }
    let (mean_psi, se_if) = if uses_tail_influence(alpha, lambda) {
        let mean = finite.iter().sum::<f64>() / n as f64;
        let (q_hat, _) = var_and_ucvar(&finite, alpha, mean);
        let psi: Vec<f64> = finite
            .iter()
            .map(|&z| influence_value(z, q_hat, alpha, lambda))
            .collect();
        mean_and_se(&psi)
    } else {
        mean_and_se(&finite)
    };
    Some((n, mean_psi, se_if))
}

/// 计算候选相对基准动作在 CRN 配对交集上的差分中位数损失
fn paired_median_loss(base_row: &[Option<f64>], cand_row: &[Option<f64>]) -> f64 {
    let mut diffs: Vec<f64> = base_row
        .iter()
        .zip(cand_row.iter())
        .filter_map(|(b, c)| match (b, c) {
            (Some(bv), Some(cv)) if bv.is_finite() && cv.is_finite() => Some(*bv - *cv),
            _ => None,
        })
        .collect();
    if diffs.is_empty() {
        return 0.0;
    }
    // 与 stats::median 同口径（偶数取中间两数均值），但用 select_nth 只定位中位，
    // 不对全长排序：中位数与 stats::percentile 的线性插值逐位相同
    let n = diffs.len();
    let (lo, hi) = ((n - 1) / 2, n / 2);
    diffs.select_nth_unstable_by(hi, f64::total_cmp);
    let hi_value = diffs[hi];
    let lo_value = if lo == hi {
        hi_value
    } else {
        diffs.select_nth_unstable_by(lo, f64::total_cmp);
        diffs[lo]
    };
    let (a, b) = (lo_value.min(hi_value), lo_value.max(hi_value));
    stats::percentile(&[a, b], 0.5).max(0.0)
}

/// 对 CRN 对齐的逐候选 rollout 样本执行风险排序
///
/// - `rows`：每行一个候选的有序原始 rollout 得分（失败槽位为 `None`）；
/// - `engine_pick`：纯均值首选在 `rows` 中的下标（配对护栏基准与平局优先项）；
/// - 输入为空、`engine_pick` 越界或任一候选无有效样本时返回 `None`；
/// - `λ = 0` 时走零罚项快路径，严格把 `engine_pick` 置首；
/// - `λ > 0` 时按综合目标分降序，平局优先 `engine_pick`，其次较小下标，不硬过滤候选。
#[must_use]
pub fn rank<R>(rows: &[R], engine_pick: usize, cfg: &RiskConfig, ctx: &RiskContext) -> Option<Vec<RiskPick>>
where
    R: AsRef<[Option<f64>]>,
{
    if rows.is_empty() || engine_pick >= rows.len() {
        return None;
    }

    let lambda = effective_lambda(cfg, ctx.z_luck, ctx.gate);
    let delta = effective_delta(cfg, ctx.sigma_rem);

    // 先只求均值：零 λ 分支不需要每行的有限样本副本
    let mut means: Vec<f64> = Vec::with_capacity(rows.len());
    for row in rows {
        let mean = row_mean(row.as_ref())?;
        means.push(mean);
    }

    if lambda == 0.0 {
        let mut picks: Vec<RiskPick> = means
            .into_iter()
            .enumerate()
            .map(|(index, mean)| RiskPick {
                index,
                mean,
                ucvar: mean,
                median_loss: 0.0,
                penalty: 0.0,
                objective: mean,
                lambda: 0.0,
                delta,
            })
            .collect();
        picks.sort_by(|a, b| {
            (a.index != engine_pick)
                .cmp(&(b.index != engine_pick))
                .then_with(|| b.mean.total_cmp(&a.mean))
                .then_with(|| a.index.cmp(&b.index))
        });
        return Some(picks);
    }

    // 正 λ 才需要每行的有限样本副本（保持行内原序，浮点累加顺序不变）
    let mut finite_rows: Vec<Vec<f64>> = Vec::with_capacity(rows.len());
    for row in rows {
        finite_rows.push(
            row.as_ref()
                .iter()
                .filter_map(|value| (*value).filter(|v| v.is_finite()))
                .collect(),
        );
    }

    let base_row = rows[engine_pick].as_ref();
    let penalty_scale = if cfg.lambda_max > 0.0 {
        lambda / cfg.lambda_max
    } else {
        0.0
    };

    let mut picks: Vec<RiskPick> = finite_rows
        .iter()
        .enumerate()
        .map(|(index, samples)| {
            let mean = means[index];
            let ucvar = ucvar_alpha(samples, cfg.alpha, mean);
            let (median_loss, penalty) = if index == engine_pick || cfg.mu == 0.0 {
                (0.0, 0.0)
            } else {
                let loss = paired_median_loss(base_row, rows[index].as_ref());
                (loss, cfg.mu * penalty_scale * (loss - delta).max(0.0))
            };
            let objective = (1.0 - lambda) * mean + lambda * ucvar - penalty;
            RiskPick {
                index,
                mean,
                ucvar,
                median_loss,
                penalty,
                objective,
                lambda,
                delta,
            }
        })
        .collect();

    picks.sort_by(|a, b| {
        b.objective
            .total_cmp(&a.objective)
            .then_with(|| (a.index != engine_pick).cmp(&(b.index != engine_pick)))
            .then_with(|| a.index.cmp(&b.index))
    });
    Some(picks)
}

/// 风险排序后的首选候选（等价于 `rank(...).and_then(|v| v.into_iter().next())`）
#[must_use]
pub fn pick<R>(rows: &[R], engine_pick: usize, cfg: &RiskConfig, ctx: &RiskContext) -> Option<RiskPick>
where
    R: AsRef<[Option<f64>]>,
{
    rank(rows, engine_pick, cfg, ctx).and_then(|v| v.into_iter().next())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::objective::Objective;

    /// 与 `P90Config` 同契约：缺字段走默认，未知键严格报错
    #[test]
    fn deserializes_with_defaults_and_rejects_unknown() {
        let parsed: RiskConfig = serde_json::from_str(r#"{"alpha": 0.3}"#).expect("缺省字段应走默认");
        assert_eq!(parsed.alpha, 0.3);
        assert_eq!(parsed.lambda_max, RiskConfig::default().lambda_max);
        assert!(
            serde_json::from_str::<RiskConfig>(r#"{"alpha": 0.3, "foo": 1}"#).is_err(),
            "未知键应报错"
        );
    }

    /// 死区严格返回 0.0（缺失 / 非有限 / z ≤ z_cut / raw < λ_ε）
    #[test]
    fn deadzone_returns_exact_zero_lambda() {
        let cfg = RiskConfig::default();
        let safe = RiskGate::default();
        assert_eq!(effective_lambda(&cfg, None, safe), 0.0);
        assert_eq!(effective_lambda(&cfg, Some(f64::NAN), safe), 0.0);
        assert_eq!(effective_lambda(&cfg, Some(f64::INFINITY), safe), 0.0);
        assert_eq!(effective_lambda(&cfg, Some(-1.0), safe), 0.0);
        assert_eq!(effective_lambda(&cfg, Some(0.0), safe), 0.0);
        assert_eq!(effective_lambda(&cfg, Some(cfg.z_cut), safe), 0.0);

        let high_eps = RiskConfig {
            z_cut: -5.0,
            lambda_eps: 0.10,
            ..RiskConfig::default()
        };
        assert_eq!(effective_lambda(&high_eps, Some(0.0), safe), 0.0);

        let lam = effective_lambda(&cfg, Some(1.5), safe);
        assert!(lam > cfg.lambda_eps && lam < cfg.lambda_max);
    }

    /// 罚项随 λ 连续线性缩放，无悬崖
    #[test]
    fn penalty_scales_continuously_with_lambda() {
        let cfg = RiskConfig {
            z_cut: -10.0,
            lambda_eps: 0.0,
            delta_ratio: 0.0,
            delta_floor: 10.0,
            mu: 6.0,
            ..RiskConfig::default()
        };
        let safe = RiskGate::default();
        let rows = vec![vec![Some(100.0); 10], vec![Some(40.0); 10]];
        let mut prev_penalty = 0.0;
        for z in [-3.0, -2.0, -1.0, 0.0, 1.0, 2.0] {
            let ctx = RiskContext {
                z_luck: Some(z),
                sigma_rem: None,
                gate: safe,
            };
            let picks = rank(&rows, 0, &cfg, &ctx).expect("应正常排序");
            let cand = picks.iter().find(|p| p.index == 1).expect("候选 1 存在");
            let expected = cfg.mu * (cand.lambda / cfg.lambda_max) * (60.0 - 10.0);
            assert!((cand.penalty - expected).abs() < 1e-12, "罚项应严格按 λ / λ_max 缩放");
            assert!(cand.penalty >= prev_penalty, "z 增大时罚项应单调上升");
            prev_penalty = cand.penalty;
        }
        let tiny_ctx = RiskContext {
            z_luck: Some(-5.0),
            sigma_rem: None,
            gate: safe,
        };
        let tiny = rank(&rows, 0, &cfg, &tiny_ctx).expect("极小 λ");
        let tiny_cand = tiny.iter().find(|p| p.index == 1).expect("候选 1");
        assert!(tiny_cand.penalty > 0.0 && tiny_cand.penalty < 1e-3);
    }

    /// 配对中位数护栏：损失口径对共因平移严格不变，且高右尾候选付罚后仍可胜出
    #[test]
    fn paired_median_diff_guardrail_reduces_variance() {
        let cfg = RiskConfig {
            alpha: 0.25,
            lambda_max: 0.5,
            k: 2.5,
            z0: 0.5,
            z_cut: 0.0,
            lambda_eps: 0.01,
            delta_ratio: 0.15,
            delta_floor: 100.0,
            mu: 2.0,
            min_turn: 12,
        };
        let safe = RiskGate::default();
        let base_a = vec![
            Some(1000.0),
            Some(1000.0),
            Some(1000.0),
            Some(1000.0),
            Some(1000.0),
            None,
            Some(1000.0),
            Some(1000.0),
        ];
        let cand_b = vec![
            Some(880.0),
            Some(880.0),
            Some(880.0),
            Some(880.0),
            Some(880.0),
            Some(500.0),
            None,
            Some(1800.0),
        ];
        let shift = |row: &[Option<f64>]| -> Vec<Option<f64>> { row.iter().map(|v| v.map(|x| x + 5000.0)).collect() };
        let ctx = RiskContext {
            z_luck: Some(2.0),
            sigma_rem: Some(600.0),
            gate: safe,
        };
        let p_raw = rank(&[base_a.clone(), cand_b.clone()], 0, &cfg, &ctx).expect("原始排序");
        let p_shifted = rank(&[shift(&base_a), shift(&cand_b)], 0, &cfg, &ctx).expect("共因平移排序");
        let b_raw = p_raw.iter().find(|p| p.index == 1).expect("raw cand 1");
        let b_shift = p_shifted.iter().find(|p| p.index == 1).expect("shift cand 1");
        assert!(
            (b_raw.median_loss - 120.0).abs() < 1e-12,
            "中位数应为 120，实得 {}",
            b_raw.median_loss
        );
        assert!(
            (b_raw.median_loss - b_shift.median_loss).abs() < 1e-12,
            "中位数损失对共因平移不变"
        );
        assert!(b_raw.penalty > 0.0, "损失 120 > δ=90 应承受软罚");
        assert_eq!(p_raw[0].index, 1, "高右尾候选付罚后应可反超基准");
    }

    /// 门控任一激活即压零 λ 并保留 engine_pick
    #[test]
    fn gate_closes_on_ill_checkpoint_and_obligation() {
        let cfg = RiskConfig::default();
        let high_z = Some(2.5);
        assert!(effective_lambda(&cfg, high_z, RiskGate::default()) > 0.0);
        let closed_cases = [
            RiskGate {
                early_turn: true,
                ..RiskGate::default()
            },
            RiskGate {
                obligation_pending: true,
                ..RiskGate::default()
            },
            RiskGate {
                scenario_blocked: true,
                ..RiskGate::default()
            },
            RiskGate {
                ill: true,
                ..RiskGate::default()
            },
        ];
        let rows = vec![
            vec![Some(1000.0), Some(1000.0), Some(1000.0), Some(1000.0)],
            vec![Some(800.0), Some(800.0), Some(800.0), Some(1500.0)],
        ];
        for gate in closed_cases {
            assert!(!gate.is_safe());
            assert_eq!(effective_lambda(&cfg, high_z, gate), 0.0);
            let ctx = RiskContext {
                z_luck: high_z,
                sigma_rem: Some(500.0),
                gate,
            };
            let picked = pick(&rows, 0, &cfg, &ctx).expect("门控关闭仍可排序");
            assert_eq!(picked.index, 0, "门控关闭时必须保留 engine_pick");
            assert_eq!(picked.lambda, 0.0);
            assert_eq!(picked.penalty, 0.0);
        }
    }

    /// 平局优先 engine_pick，其次较小下标（λ > 0 与 λ = 0 同规则）
    #[test]
    fn tie_prefers_engine_pick_then_lower_index() {
        let cfg = RiskConfig::default();
        let safe = RiskGate::default();
        let rows = vec![
            vec![Some(100.0), Some(200.0), Some(300.0), Some(400.0)],
            vec![Some(100.0), Some(200.0), Some(300.0), Some(400.0)],
            vec![Some(100.0), Some(200.0), Some(300.0), Some(400.0)],
        ];
        let pos_ctx = RiskContext {
            z_luck: Some(2.0),
            sigma_rem: Some(500.0),
            gate: safe,
        };
        let order_pos: Vec<usize> = rank(&rows, 2, &cfg, &pos_ctx)
            .expect("正 λ 平局")
            .iter()
            .map(|p| p.index)
            .collect();
        assert_eq!(order_pos, vec![2, 0, 1]);

        let zero_ctx = RiskContext {
            z_luck: Some(0.0),
            sigma_rem: Some(500.0),
            gate: safe,
        };
        let order_zero: Vec<usize> = rank(&rows, 1, &cfg, &zero_ctx)
            .expect("零 λ 平局")
            .iter()
            .map(|p| p.index)
            .collect();
        assert_eq!(order_zero, vec![1, 0, 2]);
    }

    /// min_turn 校验按调用方给的总回合数约束
    #[test]
    fn min_turn_validation_enforces_turn_bounds() {
        assert!(
            RiskConfig {
                min_turn: 0,
                ..RiskConfig::default()
            }
            .validate(78)
            .is_ok()
        );
        assert!(
            RiskConfig {
                min_turn: 78,
                ..RiskConfig::default()
            }
            .validate(78)
            .is_ok()
        );
        assert!(
            RiskConfig {
                min_turn: -1,
                ..RiskConfig::default()
            }
            .validate(78)
            .is_err()
        );
        assert!(
            RiskConfig {
                min_turn: 79,
                ..RiskConfig::default()
            }
            .validate(78)
            .is_err()
        );
    }

    /// μ = 0 走零罚快路径
    #[test]
    fn mu_zero_fast_path_skips_penalty() {
        let cfg = RiskConfig {
            z_cut: -10.0,
            lambda_eps: 0.0,
            delta_ratio: 0.0,
            delta_floor: 10.0,
            mu: 0.0,
            ..RiskConfig::default()
        };
        let rows = vec![
            vec![Some(100.0); 8],
            vec![
                Some(40.0),
                Some(40.0),
                Some(40.0),
                Some(40.0),
                Some(40.0),
                Some(40.0),
                Some(40.0),
                Some(400.0),
            ],
        ];
        let ctx = RiskContext {
            z_luck: Some(2.0),
            sigma_rem: None,
            gate: RiskGate::default(),
        };
        let picks = rank(&rows, 0, &cfg, &ctx).expect("mu=0 应正常排序");
        let cand = picks.iter().find(|p| p.index == 1).expect("候选 1 存在");
        assert!(cand.lambda > 0.0);
        assert_eq!(cand.median_loss, 0.0);
        assert_eq!(cand.penalty, 0.0);
        let expected = (1.0 - cand.lambda) * cand.mean + cand.lambda * cand.ucvar;
        assert!((cand.objective - expected).abs() < 1e-12);
    }

    /// 空行 / 越界 / 无有效样本返回 None，不 panic
    #[test]
    fn degenerate_inputs_return_none() {
        let cfg = RiskConfig::default();
        let ctx = RiskContext::default();
        let empty: [Vec<Option<f64>>; 0] = [];
        assert!(rank(&empty, 0, &cfg, &ctx).is_none());
        assert!(rank(&[vec![Some(1.0)]], 1, &cfg, &ctx).is_none(), "engine_pick 越界");
        assert!(rank(&[vec![None, None]], 0, &cfg, &ctx).is_none(), "无有效样本");
        assert!(
            rank(&[vec![Some(f64::NAN)]], 0, &cfg, &ctx).is_none(),
            "NaN 不算有效样本"
        );
    }

    /// fuzz：λ = 0 时 Mean 与 Risk 的排序逐位相同
    #[test]
    fn mean_and_zero_lambda_agree() {
        let cfg = RiskConfig {
            mu: 2.0,
            ..RiskConfig::default()
        };
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut checked = 0usize;
        for case in 0..1000 {
            let n = (next() % 8 + 1) as usize;
            let len = (next() % 16) as usize;
            let mut rows = Vec::with_capacity(n);
            for _ in 0..n {
                let mut row = Vec::with_capacity(len.max(1));
                for _ in 0..len {
                    if next() % 7 == 0 {
                        row.push(None);
                    } else {
                        row.push(Some((next() % 1000) as f64));
                    }
                }
                if row.iter().all(Option::is_none) {
                    row.push(Some((next() % 1000) as f64));
                }
                rows.push(row);
            }
            let engine_pick = (next() % n as u64) as usize;
            let z = (next() % 500) as f64 / 100.0 - 1.0;
            let sigma = Some((next() % 1000) as f64);
            let gate = if next() % 2 == 0 {
                RiskGate::default()
            } else {
                RiskGate {
                    early_turn: true,
                    ..RiskGate::default()
                }
            };
            let ctx = RiskContext {
                z_luck: Some(z),
                sigma_rem: sigma,
                gate,
            };
            let lambda = effective_lambda(&cfg, Some(z), gate);
            let mean_order: Vec<usize> = Objective::Mean
                .rank(&rows, engine_pick, None)
                .expect("Mean 不报错")
                .expect("Mean 有结果")
                .iter()
                .map(|p| p.index)
                .collect();
            let risk_order: Vec<usize> = Objective::Risk(cfg.clone())
                .rank(&rows, engine_pick, Some(&ctx))
                .expect("Risk 不报错")
                .expect("Risk 有结果")
                .iter()
                .map(|p| p.index)
                .collect();
            if lambda == 0.0 {
                assert_eq!(mean_order, risk_order, "case={case} λ=0 时排序必须逐位相同");
                checked += 1;
            }
        }
        assert!(checked >= 300, "λ=0 样本太少：{checked}");
    }

    /// 影响函数虚拟样本均值与 `(1 - λ) Mean + λ UCVaR` 精确恒等（含整数/非整数 α·n 与并列值）
    #[test]
    fn influence_function_mean_equals_objective_identity() {
        let datasets: &[Vec<f64>] = &[
            (0..64).map(|i| 80_000.0 + ((i * 37) % 100) as f64 * 25.0).collect(),
            (0..20).map(|i| 1000.0 + (i as f64) * 10.0).collect(),
            vec![100.0, 200.0, 200.0, 300.0, 500.0, 500.0, 500.0, 900.0],
            (0..100).map(|i| ((i * 53) % 97) as f64 * 11.5).collect(),
        ];
        for samples in datasets {
            let mean = samples.iter().sum::<f64>() / samples.len() as f64;
            for &alpha in &[0.07, 0.15, 0.25, 0.29, 0.5, 1.0] {
                let ucvar = ucvar_alpha(samples, alpha, mean);
                for &lambda in &[0.0, 0.2, 0.35, 1.0] {
                    let expected = (1.0 - lambda) * mean + lambda * ucvar;
                    let (n, est, se) =
                        objective_estimate_with_se(samples, alpha, lambda).expect("非空有限样本应返回估计");
                    assert_eq!(n, samples.len());
                    assert!(
                        (est - expected).abs() < 1e-9 * expected.abs().max(1.0),
                        "alpha={alpha} lambda={lambda} n={n}: est={est}, expected={expected}"
                    );
                    assert!(se.is_finite() && se >= 0.0);
                }
            }
        }

        // 配对差分均值也严格等于配对子集上的 J(a) - J(b)
        let row_a: Vec<Option<f64>> = (0..64)
            .map(|i| {
                if i == 5 {
                    None
                } else {
                    Some(84_000.0 + (i as f64) * 30.0)
                }
            })
            .collect();
        let row_b: Vec<Option<f64>> = (0..64)
            .map(|i| {
                if i == 11 {
                    None
                } else {
                    let bonus = if i % 7 == 0 { 1500.0 } else { -100.0 };
                    Some(84_000.0 + (i as f64) * 30.0 + bonus)
                }
            })
            .collect();
        let (pairs, mean_d, se_if) = paired_objective_diff(&row_a, &row_b, 0.15, 0.35);
        assert_eq!(pairs, 62);
        let a_paired: Vec<f64> = row_a
            .iter()
            .zip(row_b.iter())
            .filter_map(|(a, b)| a.zip(*b).map(|(x, _)| x))
            .collect();
        let b_paired: Vec<f64> = row_a
            .iter()
            .zip(row_b.iter())
            .filter_map(|(a, b)| a.zip(*b).map(|(_, y)| y))
            .collect();
        let (_, ja, _) = objective_estimate_with_se(&a_paired, 0.15, 0.35).expect("a 估计");
        let (_, jb, _) = objective_estimate_with_se(&b_paired, 0.15, 0.35).expect("b 估计");
        assert!((mean_d - (ja - jb)).abs() < 1e-9);
        assert!(se_if.is_finite() && se_if > 0.0);
    }

    /// CRN 共因扰动下，配对影响函数标准误远小于非配对标准误且对共因平移不变
    #[test]
    fn paired_objective_diff_reduces_variance_under_crn_shock() {
        let mut a = Vec::with_capacity(128);
        let mut b = Vec::with_capacity(128);
        for i in 0..128 {
            // 大幅共因噪声（幅度 ±5000）与小幅动作差（~200）
            let shock = (((i * 73 + 19) % 100) as f64 - 50.0) * 100.0;
            let extra = if i % 10 == 0 { 400.0 } else { 150.0 };
            a.push(Some(85_000.0 + shock + extra));
            b.push(Some(85_000.0 + shock));
        }
        let (n, mean_d, se_paired) = paired_objective_diff(&a, &b, 0.15, 0.35);
        assert_eq!(n, 128);
        let a_raw: Vec<f64> = a.iter().flatten().copied().collect();
        let b_raw: Vec<f64> = b.iter().flatten().copied().collect();
        let (_, _, se_a) = objective_estimate_with_se(&a_raw, 0.15, 0.35).expect("a 估计");
        let (_, _, se_b) = objective_estimate_with_se(&b_raw, 0.15, 0.35).expect("b 估计");
        let se_unpaired = (se_a * se_a + se_b * se_b).sqrt();
        assert!(
            se_paired * 10.0 < se_unpaired,
            "CRN 配对标准误 ({se_paired}) 应远小于非配对标准误 ({se_unpaired})"
        );
        assert!(mean_d > 0.0);

        let shift = |row: &[Option<f64>]| -> Vec<Option<f64>> { row.iter().map(|v| v.map(|x| x + 12_345.0)).collect() };
        let (_, mean_shifted, se_shifted) = paired_objective_diff(&shift(&a), &shift(&b), 0.15, 0.35);
        assert!((mean_d - mean_shifted).abs() < 1e-9);
        assert!((se_paired - se_shifted).abs() < 1e-9);
    }

    /// λ = 0 或 α = 1 时配对目标差分与纯均值配对差分等价，且配对数 < 2 返回零
    #[test]
    fn paired_objective_diff_zero_lambda_matches_mean_paired_diff() {
        let a = vec![Some(100.0), Some(110.0), None, Some(120.0), Some(f64::NAN), Some(130.0)];
        let b = vec![
            Some(90.0),
            Some(102.0),
            Some(99.0),
            Some(108.0),
            Some(50.0),
            Some(120.0),
        ];
        let (n_ref, mean_ref, se_ref) = crate::search::flat_search::race_paired_diff(&a, &b);
        for (alpha, lambda) in [(0.15, 0.0), (1.0, 0.35)] {
            let (n, mean, se) = paired_objective_diff(&a, &b, alpha, lambda);
            assert_eq!(n, n_ref);
            assert!((mean - mean_ref).abs() < 1e-12);
            assert!((se - se_ref).abs() < 1e-12);
        }
        assert_eq!(
            paired_objective_diff(&[Some(1.0)], &[Some(2.0)], 0.15, 0.35),
            (1, 0.0, 0.0)
        );
        assert_eq!(paired_objective_diff(&[None], &[Some(2.0)], 0.15, 0.35), (0, 0.0, 0.0));
    }

    /// `objective_estimate_with_se` 覆盖空输入、非有限过滤、单样本与常量序列边界
    #[test]
    fn objective_estimate_with_se_edge_cases() {
        assert_eq!(objective_estimate_with_se(&[], 0.15, 0.35), None);
        assert_eq!(
            objective_estimate_with_se(&[f64::NAN, f64::INFINITY, f64::NEG_INFINITY], 0.15, 0.35),
            None
        );
        assert_eq!(
            objective_estimate_with_se(&[f64::NAN, 42.5, f64::INFINITY], 0.15, 0.35),
            Some((1, 42.5, 0.0))
        );
        let (n, mean, se) = objective_estimate_with_se(&[500.0; 16], 0.15, 0.35).expect("常量序列");
        assert_eq!(n, 16);
        assert!((mean - 500.0).abs() < 1e-12);
        assert_eq!(se, 0.0);
    }
}
