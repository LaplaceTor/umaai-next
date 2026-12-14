//! 搜索目标（排序口径）
//!
//! 三轴配置里的 `objective` 轴：`mean` 是既有纯均值口径，`risk` 是 D-ARC 风险口径。
//! 本模块只做「候选行 → 排序」，不跑局、不读局面状态。

pub mod risk;

use anyhow::{Result, bail};

pub use risk::{RiskConfig, RiskContext, RiskGate, RiskPick};

/// 排序目标
#[derive(Debug, Clone, PartialEq)]
pub enum Objective {
    /// 纯均值（既有口径）
    Mean,
    /// 风险调整（D-ARC 阶段 1）
    Risk(RiskConfig),
}

impl Objective {
    /// 对 CRN 对齐的候选行排序；`Mean` 与 `Risk(λ = 0)` 逐位等价
    ///
    /// `rows` 每行一个候选的有序 rollout 得分（失败槽位 `None`）；`engine_pick` 是
    /// 纯均值首选下标，用作平局优先项与配对护栏基准。输入为空、`engine_pick` 越界
    /// 或任一候选无有效样本时返回 `None`。
    ///
    /// `objective = Risk` 且未给 `ctx` 时报错，不静默退回均值。
    pub fn rank(
        &self,
        rows: &[Vec<Option<f64>>],
        engine_pick: usize,
        ctx: Option<&RiskContext>,
    ) -> Result<Option<Vec<RiskPick>>> {
        match self {
            Self::Mean => Ok(mean_rank(rows, engine_pick)),
            Self::Risk(cfg) => {
                let Some(ctx) = ctx else {
                    bail!("objective = risk 需要 RiskContext（不静默退回 mean）");
                };
                Ok(risk::rank(rows, engine_pick, cfg, ctx))
            }
        }
    }
}

/// 一行 CRN 样本的算术均值；无有效样本或均值非有限时返回 `None`
///
/// `Mean` 与 `Risk` 两条排序共用：过滤 `None` 与非有限值，`count == 0` 视为不可用。
pub(super) fn row_mean(row: &[Option<f64>]) -> Option<f64> {
    let mut count = 0usize;
    let mut sum = 0.0;
    for value in row.iter().flatten() {
        if value.is_finite() {
            sum += *value;
            count += 1;
        }
    }
    if count == 0 {
        return None;
    }
    let mean = sum / count as f64;
    mean.is_finite().then_some(mean)
}

/// 纯均值排序（与 `risk` 的 λ = 0 分支同一排序键）
fn mean_rank(rows: &[Vec<Option<f64>>], engine_pick: usize) -> Option<Vec<RiskPick>> {
    if rows.is_empty() || engine_pick >= rows.len() {
        return None;
    }
    let mut picks = Vec::with_capacity(rows.len());
    for (index, row) in rows.iter().enumerate() {
        let mean = row_mean(row)?;
        picks.push(RiskPick {
            index,
            mean,
            ucvar: mean,
            median_loss: 0.0,
            penalty: 0.0,
            objective: mean,
            lambda: 0.0,
            delta: 0.0,
        });
    }
    picks.sort_by(|a, b| {
        (a.index != engine_pick)
            .cmp(&(b.index != engine_pick))
            .then_with(|| b.mean.total_cmp(&a.mean))
            .then_with(|| a.index.cmp(&b.index))
    });
    Some(picks)
}
