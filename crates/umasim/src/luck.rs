//! 零漂移运气追踪与 P90 早期重开决策（纯计算、零 I/O）。
//!
//! 提供三块能力，供在线决策与离线自博弈共用：
//! 1. 逐决策点的运气增量分解（`observe_decision` / `record_actual`）与三档重开状态；
//! 2. 动态风险控制所需的实时运气 Z 值与剩余不确定度（`z_luck` / `sigma_rem`）；
//! 3. 离线单步接口（`step_selfplay`）：一步完成 TD 残差分解与 P90 可达性评估。
//!
//! 剧本语义不进本模块：什么算关键节点、什么算育成失败由调用方判定，
//! 经 `DecisionInput.hard_quit_triggered` 与 `career_failed_rate` 传入，阈值在 `P90Config`。
use anyhow::{Result, bail};
use serde::Deserialize;

use umaai_core::stats;
/// 标准正态分布 90 分位点 $\Phi^{-1}(0.90)$
const Z_P90: f64 = 1.2815515655446004;
/// 经验贝叶斯单回合方差安全下界（防止无先验且零增量时退化为 0）
const MIN_V_TURN: f64 = 1e-6;

/// 当前决策所属的界面类型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionSurface {
    /// 主训练回合决策（推进 P90 滞回计数与重开状态）
    Train,
    /// 辅助决策（教诲、提示等子界面；更新运气/技术/方差，但不推进重开计数）
    Auxiliary,
    /// 事件选项决策（更新运气/技术/方差，但不推进重开计数）
    Event,
}

/// 早退阈值模式
///
/// 相对模式（`target_score == 0.0`）按净局势排位百分位 $\Phi((L_{\text{pure}} - R_{\text{regret}}) / \sqrt{V_{\text{elapsed}}})$
/// 从 `guard_turn` 线性衰减至终局；绝对目标分模式（`target_score > 0.0`）按固定达标率熔断。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum P90Mode {
    /// 激进模式：相对排位红线 50% → 50%（绝对目标分下 5%）
    Aggressive,
    /// 均衡模式：相对排位红线 50% → 25%（绝对目标分下 2%）
    Balanced,
    /// 稳健模式：相对排位红线 25% → 0%（绝对目标分下 1%，默认）
    #[default]
    Conservative,
}

/// 运气追踪与 P90 重开策略配置
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct P90Config {
    /// 是否启用低排位 / 低达标率滞回重开判定
    pub enabled: bool,
    /// 早退档位模式
    pub mode: P90Mode,
    /// 目标终局分（`0.0` 表示相对排位模式，`> 0.0` 表示绝对目标分模式）
    pub target_score: f64,
    /// 保护回合数（`turn < guard_turn` 时不触发低排位 / 低概率重开）
    pub guard_turn: i32,
    /// 连续低排位 / 低概率确认回合数（达到后由 `Warn` 转为 `Quit`）
    pub confirm_turns: u8,
    /// 先验标准差收缩系数（用于首回合由 `rollout_stdev` 构造单回合先验方差与 `sigma_rem`）
    pub prior_variance_shrink: f64,
    /// 硬重开事件触发时是否直接重开（事件语义由调用方判定）
    pub quit_on_hard_event: bool,
    /// 育成失败率硬阈值（达到即直接重开）
    pub hard_quit_career_failed_rate: f64,
}

impl Default for P90Config {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: P90Mode::Conservative,
            target_score: 0.0,
            guard_turn: 12,
            confirm_turns: 2,
            prior_variance_shrink: 0.70,
            quit_on_hard_event: true,
            hard_quit_career_failed_rate: 0.99,
        }
    }
}

impl P90Config {
    /// 校验配置参数是否有限且处于合法范围
    pub fn validate(&self, total_turns: i32) -> Result<()> {
        if !self.target_score.is_finite() || self.target_score < 0.0 {
            bail!("target_score 必须为非负有限数，当前值: {}", self.target_score);
        }
        if !(0..=total_turns).contains(&self.guard_turn) {
            bail!("guard_turn 必须位于 0..={total_turns}，当前值: {}", self.guard_turn);
        }
        if self.confirm_turns == 0 {
            bail!("confirm_turns 必须 >= 1");
        }
        if !self.prior_variance_shrink.is_finite()
            || self.prior_variance_shrink <= 0.1
            || self.prior_variance_shrink > 1.0
        {
            bail!(
                "prior_variance_shrink 必须位于 (0.1, 1]，当前值: {}",
                self.prior_variance_shrink
            );
        }
        if !self.hard_quit_career_failed_rate.is_finite() || !(0.0..=1.0).contains(&self.hard_quit_career_failed_rate) {
            bail!(
                "hard_quit_career_failed_rate 必须位于 [0, 1]，当前值: {}",
                self.hard_quit_career_failed_rate
            );
        }
        Ok(())
    }
}

/// 触发重开的具体原因
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuitReason {
    /// 错失关键硬事件节点（事件语义由调用方判定）
    HardEventMissed {
        /// 发生错失的回合编号
        turn: i32,
    },
    /// 育成失败率达到硬阈值
    HardCareerFailed,
    /// P90 可达概率连续低于阈值达到确认回合数
    LowP90Probability {
        /// 当前连续低概率回合数
        streak: u8,
    },
}

/// 三档重开状态
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum QuitStatus {
    /// 正常继续
    #[default]
    Ok,
    /// 低概率预警（尚未达到连续确认回合数）
    Warn {
        /// 当前连续低概率回合数
        streak: u8,
    },
    /// 建议重开
    Quit {
        /// 重开原因
        reason: QuitReason,
    },
}

/// 单步观测后的运气与 P90 评估快照
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LuckP90Snapshot {
    /// 本步运气增量（首步无前序动作时为 `None`）
    pub delta_luck: Option<f64>,
    /// 累计零漂移运气
    pub total_luck: f64,
    /// 最近一次已结算动作的技术增量
    pub delta_skill: Option<f64>,
    /// 累计技术增益
    pub total_skill: f64,
    /// 累计非负遗憾值
    pub total_regret: f64,
    /// 已实现运气标准化 Z 值（首回合 `elapsed_turns == 0` 时为 `0.0`）
    pub luck_z: f64,
    /// 含遗憾扣减的当前净局势排位百分位 $\Phi((L_{\text{pure}} - R_{\text{regret}}) / \sqrt{V_{\text{elapsed}}}) \in [0, 1]$（首回合为 `0.5`）
    pub luck_rank_pct: f64,
    /// 当前 P90 / 目标分可达概率（供对局回顾审计及绝对目标分模式使用）
    pub p90_prob: f64,
    /// 当前 P90 / 目标分标准化差距 Z 值（供对局回顾审计使用）
    pub p90_z: f64,
    /// 本回合生效的早退红线（相对模式为排位红线 `0.0..=0.5`，绝对模式为达标率红线；保护期 / 关闭 / 相对中途介入为 `None`）
    pub quit_threshold: Option<f64>,
    /// 经解析上界钳制后的剩余不确定度标准差
    pub sigma_rem: f64,
    /// 是否中途介入（首个观测回合 `> 0`）
    pub mid_entry: bool,
    /// 当前三档重开状态
    pub quit_status: QuitStatus,
}

/// 单次决策点的观测输入
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DecisionInput {
    /// 当前回合（`0..=77`）
    pub turn: i32,
    /// 决策界面类型
    pub surface: DecisionSurface,
    /// 手写/基线策略在当前局面的官方口径期望分
    pub hand_official_score: f64,
    /// 搜索最优候选在当前局面的官方口径期望分
    pub best_official_score: f64,
    /// 当前局面 rollout 终局分标准差（`0.0` 表示不可用）
    pub rollout_stdev: f64,
    /// 育成失败率（达到 `P90Config::hard_quit_career_failed_rate` 触发硬重开）
    pub career_failed_rate: f64,
    /// 是否触发硬重开事件（事件语义由调用方判定）
    pub hard_quit_triggered: bool,
}

/// 玩家或策略实际选择动作后的结算输入
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ActualChoiceInput {
    /// 该决策点基线策略的官方口径期望分
    pub hand_official_score: f64,
    /// 该决策点最优候选的官方口径期望分（与 `actual_official_score` 同估计器口径，用于计算遗憾）
    pub best_official_score: f64,
    /// 实际执行动作的官方口径期望分（与 `best_official_score` 同估计器口径，用于计算遗憾）
    pub actual_official_score: f64,
    /// 可选的独立无偏重估官方评分（`Some` 时用于推进 `pending_q_actual` 与 `delta_skill`，不参与遗憾差减）
    pub unbiased_actual_official_score: Option<f64>,
}

/// 标准正态生存函数 `1 - Φ(z)`（复用 [`stats::normal_cdf`]，与剧本 erfc 近似误差同级）
#[must_use]
pub fn normal_survival(z: f64) -> f64 {
    (1.0 - stats::normal_cdf(z)).clamp(0.0, 1.0)
}

/// 零漂移运气与 P90 早期重开状态追踪器
///
/// 内部状态完全封装，通过正交 TD 残差分解将终局分变化拆分为运气、技术与遗憾三部分，
/// 并以在线经验贝叶斯方差估计驱动 P90 可达性与 D-ARC 风险信号。
#[derive(Debug, Clone)]
pub struct LuckTracker {
    config: P90Config,
    /// 总回合数（与剧本 `MAX_TURN` 对应）
    total_turns: i32,
    first_turn: Option<i32>,
    mid_entry: bool,
    pending_q_actual: Option<f64>,
    initial_rollout_stdev: Option<f64>,
    total_luck: f64,
    sum_sq_luck: f64,
    total_skill: f64,
    total_regret: f64,
    last_delta_skill: Option<f64>,
    low_streak: u8,
    quit_status: QuitStatus,
    last_z_luck: Option<f64>,
    last_sigma_rem: Option<f64>,
    last_snapshot: Option<LuckP90Snapshot>,
}

impl LuckTracker {
    /// 以校验后的 [`P90Config`] 创建新的追踪器
    pub fn new(config: P90Config, total_turns: i32) -> Result<Self> {
        if total_turns <= 0 {
            bail!("total_turns 必须为正数，当前值: {total_turns}");
        }
        config.validate(total_turns)?;
        Ok(Self {
            config,
            total_turns,
            first_turn: None,
            mid_entry: false,
            pending_q_actual: None,
            initial_rollout_stdev: None,
            total_luck: 0.0,
            sum_sq_luck: 0.0,
            total_skill: 0.0,
            total_regret: 0.0,
            last_delta_skill: None,
            low_streak: 0,
            quit_status: QuitStatus::Ok,
            last_z_luck: None,
            last_sigma_rem: None,
            last_snapshot: None,
        })
    }

    /// 重置单局累计状态（保留配置）
    pub fn reset(&mut self) {
        self.first_turn = None;
        self.mid_entry = false;
        self.pending_q_actual = None;
        self.initial_rollout_stdev = None;
        self.total_luck = 0.0;
        self.sum_sq_luck = 0.0;
        self.total_skill = 0.0;
        self.total_regret = 0.0;
        self.last_delta_skill = None;
        self.low_streak = 0;
        self.quit_status = QuitStatus::Ok;
        self.last_z_luck = None;
        self.last_sigma_rem = None;
        self.last_snapshot = None;
    }

    /// 返回当前生效的 [`P90Config`] 只读引用
    pub fn config(&self) -> &P90Config {
        &self.config
    }

    /// 返回最近一次观测的 [`LuckP90Snapshot`]（尚未观测时为 `None`）
    pub fn snapshot(&self) -> Option<LuckP90Snapshot> {
        self.last_snapshot
    }

    /// 返回当前已实现运气 Z 值（首回合 `elapsed_turns <= 0` 或未观测时返回 `None`）
    pub fn z_luck(&self) -> Option<f64> {
        self.last_z_luck
    }

    /// 返回当前经解析上界钳制后的剩余不确定度 $\sigma_{\text{rem}}$（未观测时返回 `None`）
    pub fn sigma_rem(&self) -> Option<f64> {
        self.last_sigma_rem
    }

    /// 结算上一次决策点的实际动作，累加技术增益与遗憾值并暂存 `actual_official_score`
    pub fn record_actual(&mut self, input: ActualChoiceInput) -> Result<()> {
        validate_actual_input(input)?;
        self.apply_actual(input);
        if let Some(snap) = &mut self.last_snapshot {
            snap.delta_skill = self.last_delta_skill;
            snap.total_skill = self.total_skill;
            snap.total_regret = self.total_regret;
        }
        Ok(())
    }

    /// 观测新的决策点：结算来自前序动作的运气增量，更新经验贝叶斯方差、P90 概率与重开状态
    pub fn observe_decision(&mut self, input: DecisionInput) -> Result<LuckP90Snapshot> {
        validate_decision_input(input, self.total_turns)?;
        let delta_luck = self.consume_pending_luck(input.hand_official_score);
        Ok(self.finalize_observation(input, delta_luck))
    }

    /// 离线自博弈单步接口：先结算前序运气增量，再记录本步实际动作的技术增益，最后评估 P90 快照
    ///
    /// 自博弈始终执行 AI 选中的最优动作，因此本步遗憾恒为 `0.0`（避免用有偏 `best` 减无偏 `actual` 产生幽灵遗憾）。
    pub fn step_selfplay(&mut self, input: DecisionInput, actual_official_score: f64) -> Result<LuckP90Snapshot> {
        validate_decision_input(input, self.total_turns)?;
        let actual = ActualChoiceInput {
            hand_official_score: input.hand_official_score,
            best_official_score: input.best_official_score,
            actual_official_score: input.best_official_score,
            unbiased_actual_official_score: Some(actual_official_score),
        };
        validate_actual_input(actual)?;
        let delta_luck = self.consume_pending_luck(input.hand_official_score);
        self.apply_actual(actual);
        Ok(self.finalize_observation(input, delta_luck))
    }

    fn consume_pending_luck(&mut self, hand_official_score: f64) -> Option<f64> {
        let q_act = self.pending_q_actual.take()?;
        let dl = hand_official_score - q_act;
        self.total_luck += dl;
        self.sum_sq_luck += dl * dl;
        Some(dl)
    }

    fn apply_actual(&mut self, input: ActualChoiceInput) {
        let q_actual = input
            .unbiased_actual_official_score
            .unwrap_or(input.actual_official_score);
        let delta_skill = q_actual - input.hand_official_score;
        let delta_regret = (input.best_official_score - input.actual_official_score).max(0.0);
        self.total_skill += delta_skill;
        self.total_regret += delta_regret;
        self.last_delta_skill = Some(delta_skill);
        self.pending_q_actual = Some(q_actual);
    }

    fn finalize_observation(&mut self, input: DecisionInput, delta_luck: Option<f64>) -> LuckP90Snapshot {
        let first_turn = *self.first_turn.get_or_insert_with(|| {
            if input.turn > 0 {
                self.mid_entry = true;
            }
            input.turn
        });

        if self.initial_rollout_stdev.is_none() && input.surface == DecisionSurface::Train && input.rollout_stdev > 0.0
        {
            self.initial_rollout_stdev = Some(input.rollout_stdev);
        }

        let elapsed_turns = (input.turn - first_turn).max(0) as f64;
        let gamma0 = self.config.prior_variance_shrink;
        let rem_frac = (self.total_turns - input.turn).max(0) as f64 / self.total_turns as f64;
        let gamma_t = 1.0 - (1.0 - gamma0) * rem_frac;
        let initial_sd = self.initial_rollout_stdev.unwrap_or(0.0);
        let sigma_final = gamma0 * initial_sd;
        let rem_turns = (self.total_turns - input.turn).max(1) as f64;
        let sigma_rem = if input.rollout_stdev > 0.0 {
            gamma_t * input.rollout_stdev
        } else if sigma_final > 0.0 {
            sigma_final * (rem_turns / self.total_turns as f64).sqrt()
        } else {
            (MIN_V_TURN * rem_turns).sqrt()
        };

        let (luck_z, z_luck_opt, luck_rank_pct) = if elapsed_turns <= 0.0 {
            (0.0, None, 0.5)
        } else {
            let v_elapsed_theory = (initial_sd * initial_sd - input.rollout_stdev * input.rollout_stdev).max(0.0);
            let v0_turn = (gamma0 * initial_sd).powi(2) / self.total_turns as f64;
            let v_prior_elapsed = v_elapsed_theory.max(v0_turn * elapsed_turns);
            let v_elapsed = 0.5 * (v_prior_elapsed + self.sum_sq_luck);
            let denom = v_elapsed.max(1.0).sqrt();
            let z = self.total_luck / denom;
            let net_z = (self.total_luck - self.total_regret) / denom;
            let rank_pct = stats::normal_cdf(net_z).clamp(0.0, 1.0);
            (z, Some(z), rank_pct)
        };

        let is_relative_mode = self.config.target_score <= 0.0;
        let (p90_z, p90_prob) = if is_relative_mode {
            if self.mid_entry {
                (0.0, 1.0)
            } else {
                // 相对 P90 的 MMSE 条件正态投影（保留供对局回顾审计）：
                // 1) L_pure 为手写基线尺度，向 MCTS 终局分尺度投影的回归斜率 beta = rho * gamma0 = gamma0^2；
                // 2) 因 MCTS 补救使 L_pure 与 G_skill 显著负相关，已过回合存在未观测技术方差
                //    (1 - gamma0^2) * sigma_final^2 * (elapsed / T)，与剩余 rollout 方差正交叠加。
                // 边界性质：t = 0 时 sigma_eff = sigma_rem = sigma_final，p90_prob(0) == 10.0% 精确成立。
                let beta = gamma0 * gamma0;
                let delta = Z_P90 * sigma_final - (beta * self.total_luck - self.total_regret);
                let unexp_skill_sd = (1.0 - gamma0 * gamma0).max(0.0).sqrt()
                    * sigma_final
                    * (elapsed_turns / self.total_turns as f64).clamp(0.0, 1.0).sqrt();
                let sigma_eff = sigma_rem.hypot(unexp_skill_sd).max(1.0);
                let z = delta / sigma_eff;
                (z, normal_survival(z))
            }
        } else {
            let avg_skill_per_turn = if elapsed_turns > 0.0 {
                (self.total_skill / elapsed_turns).max(0.0)
            } else {
                0.0
            };
            let g_rem = avg_skill_per_turn * (self.total_turns - input.turn).max(0) as f64;
            let s_proj = input.best_official_score + g_rem;
            let delta = self.config.target_score - s_proj;
            let z = delta / sigma_rem.max(1.0);
            (z, normal_survival(z))
        };

        let quit_threshold =
            if self.config.enabled && input.turn >= self.config.guard_turn && !(self.mid_entry && is_relative_mode) {
                Some(if is_relative_mode {
                    self.rank_threshold(input.turn)
                } else {
                    self.target_prob_threshold()
                })
            } else {
                None
            };

        if input.surface == DecisionSurface::Train {
            let metric = if is_relative_mode { luck_rank_pct } else { p90_prob };
            self.quit_status = self.evaluate_train_quit(input, metric, quit_threshold);
        }

        let snapshot = LuckP90Snapshot {
            delta_luck,
            total_luck: self.total_luck,
            delta_skill: self.last_delta_skill,
            total_skill: self.total_skill,
            total_regret: self.total_regret,
            luck_z,
            luck_rank_pct,
            p90_prob,
            p90_z,
            quit_threshold,
            sigma_rem,
            mid_entry: self.mid_entry,
            quit_status: self.quit_status,
        };
        self.last_z_luck = z_luck_opt;
        self.last_sigma_rem = Some(sigma_rem);
        self.last_snapshot = Some(snapshot);
        snapshot
    }

    fn evaluate_train_quit(&mut self, input: DecisionInput, metric: f64, quit_threshold: Option<f64>) -> QuitStatus {
        if input.career_failed_rate >= self.config.hard_quit_career_failed_rate {
            return QuitStatus::Quit {
                reason: QuitReason::HardCareerFailed,
            };
        }
        if input.hard_quit_triggered && self.config.quit_on_hard_event {
            return QuitStatus::Quit {
                reason: QuitReason::HardEventMissed { turn: input.turn },
            };
        }

        let Some(thresh) = quit_threshold else {
            self.low_streak = 0;
            return QuitStatus::Ok;
        };

        if metric < thresh {
            self.low_streak = self.low_streak.saturating_add(1);
            if self.low_streak >= self.config.confirm_turns {
                QuitStatus::Quit {
                    reason: QuitReason::LowP90Probability { streak: self.low_streak },
                }
            } else {
                QuitStatus::Warn { streak: self.low_streak }
            }
        } else {
            self.low_streak = 0;
            QuitStatus::Ok
        }
    }

    /// 相对模式线性动态排位红线：从 `guard_turn` 线性衰减至 `total_turns + 1`
    fn rank_threshold(&self, turn: i32) -> f64 {
        let span = ((self.total_turns + 1) - self.config.guard_turn).max(1) as f64;
        let rem = ((self.total_turns + 1) - turn).max(1) as f64;
        let frac = (rem / span).clamp(0.0, 1.0);
        let (start, end) = match self.config.mode {
            P90Mode::Aggressive => (0.50, 0.50),
            P90Mode::Balanced => (0.50, 0.25),
            P90Mode::Conservative => (0.25, 0.00),
        };
        end + (start - end) * frac
    }

    /// 绝对目标分模式下的达标概率熔断红线
    fn target_prob_threshold(&self) -> f64 {
        match self.config.mode {
            P90Mode::Aggressive => 0.05,
            P90Mode::Balanced => 0.02,
            P90Mode::Conservative => 0.01,
        }
    }
}

fn validate_decision_input(input: DecisionInput, total_turns: i32) -> Result<()> {
    if !(0..=total_turns).contains(&input.turn) {
        bail!("turn 必须位于 0..={total_turns}，当前值: {}", input.turn);
    }
    if !input.hand_official_score.is_finite()
        || !input.best_official_score.is_finite()
        || !input.rollout_stdev.is_finite()
        || !input.career_failed_rate.is_finite()
    {
        bail!("DecisionInput 中的浮点字段必须全部为有限数");
    }
    if input.rollout_stdev < 0.0 {
        bail!("rollout_stdev 必须 >= 0.0，当前值: {}", input.rollout_stdev);
    }
    if input.career_failed_rate < 0.0 {
        bail!("career_failed_rate 必须 >= 0.0，当前值: {}", input.career_failed_rate);
    }
    Ok(())
}

fn validate_actual_input(input: ActualChoiceInput) -> Result<()> {
    if !input.hand_official_score.is_finite()
        || !input.best_official_score.is_finite()
        || !input.actual_official_score.is_finite()
        || input.unbiased_actual_official_score.is_some_and(|v| !v.is_finite())
    {
        bail!("ActualChoiceInput 中的浮点字段必须全部为有限数");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 层1：与剧本 `LuckTracker` 同输入序列逐位一致（p90 因正态近似差异允许 1e-6）
    #[test]
    fn matches_scenario_tracker_vector() {
        let mut tracker = LuckTracker::new(P90Config::default(), 77).expect("cfg");
        let steps = [
            (0, 30_000.0, 30_120.0, 30_100.0, 1200.0),
            (1, 30_350.0, 30_450.0, 30_420.0, 1180.0),
            (2, 30_200.0, 30_380.0, 30_380.0, 1150.0),
            (5, 30_900.0, 31_050.0, 30_980.0, 1100.0),
            (10, 30_700.0, 30_900.0, 30_850.0, 1050.0),
            (20, 31_200.0, 31_400.0, 31_380.0, 980.0),
            (30, 31_500.0, 31_700.0, 31_650.0, 900.0),
            (45, 32_000.0, 32_200.0, 32_180.0, 820.0),
            (60, 32_400.0, 32_600.0, 32_550.0, 760.0),
            (70, 32_700.0, 32_900.0, 32_880.0, 700.0),
        ];
        // 剧本侧 `step_selfplay` 同输入导出的向量：
        // (total_luck, total_skill, total_regret, luck_z, p90_prob, sigma_rem)
        let expected = [
            (0.0, 100.0, 0.0, 0.0, 0.100_000_005_997, 840.0),
            (
                250.0,
                170.0,
                0.0,
                1.065_519_364_818,
                0.126_165_862_029,
                830.597_402_597_402,
            ),
            (
                30.0,
                350.0,
                0.0,
                0.088_774_493_426,
                0.097_593_975_515,
                813.961_038_961_039,
            ),
            (
                550.0,
                430.0,
                0.0,
                0.994_833_701_959,
                0.158_371_086_873,
                791.428_571_428_571,
            ),
            (
                270.0,
                580.0,
                0.0,
                0.427_656_539_064,
                0.120_548_314_866,
                775.909_090_909_091,
            ),
            (
                620.0,
                760.0,
                0.0,
                0.850_913_329_351,
                0.173_420_006_093,
                762.363_636_363_636,
            ),
            (
                740.0,
                910.0,
                0.0,
                0.944_920_426_677,
                0.193_442_529_683,
                735.194_805_194_805,
            ),
            (
                1090.0,
                1090.0,
                0.0,
                1.264_240_867_375,
                0.262_126_385_492,
                717.766_233_766_234,
            ),
            (
                1310.0,
                1240.0,
                0.0,
                1.451_128_305_95,
                0.311_774_852_767,
                709.662_337_662_338,
            ),
            (
                1460.0,
                1420.0,
                0.0,
                1.565_284_300_863,
                0.342_344_543_095,
                680.909_090_909_091,
            ),
        ];
        for (i, (&(turn, hand, best, actual, stdev), &(tl, ts, tr, lz, p90, sr))) in
            steps.iter().zip(expected.iter()).enumerate()
        {
            let snap = tracker
                .step_selfplay(
                    DecisionInput {
                        turn,
                        surface: DecisionSurface::Train,
                        hand_official_score: hand,
                        best_official_score: best,
                        rollout_stdev: stdev,
                        career_failed_rate: 0.0,
                        hard_quit_triggered: false,
                    },
                    actual,
                )
                .expect("step");
            assert!((snap.total_luck - tl).abs() < 1e-9, "case {i} turn {turn} total_luck");
            assert!((snap.total_skill - ts).abs() < 1e-9, "case {i} turn {turn} total_skill");
            assert!(
                (snap.total_regret - tr).abs() < 1e-9,
                "case {i} turn {turn} total_regret"
            );
            assert!(
                (snap.luck_z - lz).abs() < 1e-9,
                "case {i} turn {turn} luck_z: {} vs {lz}",
                snap.luck_z
            );
            assert!(
                (snap.p90_prob - p90).abs() < 1e-6,
                "case {i} turn {turn} p90_prob: {} vs {p90}",
                snap.p90_prob
            );
            assert!((snap.sigma_rem - sr).abs() < 1e-9, "case {i} turn {turn} sigma_rem");
            assert_eq!(snap.quit_status, QuitStatus::Ok);
        }
    }

    fn train_input(turn: i32, hand: f64, best: f64, stdev: f64) -> DecisionInput {
        DecisionInput {
            turn,
            surface: DecisionSurface::Train,
            hand_official_score: hand,
            best_official_score: best,
            rollout_stdev: stdev,
            career_failed_rate: 0.0,
            hard_quit_triggered: false,
        }
    }

    #[test]
    fn td_luck_telescoping_identity() {
        let mut tracker = LuckTracker::new(P90Config::default(), 77).expect("默认配置合法");
        let steps = [
            (0, 30_000.0, 30_120.0, 30_100.0),
            (1, 30_350.0, 30_450.0, 30_420.0),
            (2, 30_200.0, 30_380.0, 30_380.0),
            (5, 30_900.0, 31_050.0, 30_980.0),
            (10, 30_700.0, 30_900.0, 30_850.0),
        ];

        let mut last_snap = None;
        for &(turn, hand, best, actual) in &steps {
            let snap = tracker
                .step_selfplay(train_input(turn, hand, best, 1200.0), actual)
                .expect("单步有效");
            let expected_total = actual - steps[0].1;
            let err = ((snap.total_luck + snap.total_skill) - expected_total).abs();
            assert!(
                err < 1e-6,
                "turn={turn}: total_luck({}) + total_skill({}) != {}",
                snap.total_luck,
                snap.total_skill,
                expected_total
            );
            last_snap = Some(snap);
        }

        let snap = last_snap.expect("至少一步");
        assert_eq!(snap.total_regret, 0.0);
        assert!(tracker.z_luck().is_some());
        assert!(tracker.sigma_rem().is_some());
    }

    #[test]
    fn selfplay_with_unbiased_actual_has_zero_regret() {
        let mut tracker = LuckTracker::new(P90Config::default(), 77).expect("默认配置合法");
        // 有偏 best (30_250) > 无偏 actual (30_080) 时，自博弈遗憾必须保持 0.0
        let s0 = tracker
            .step_selfplay(train_input(0, 30_000.0, 30_250.0, 1500.0), 30_080.0)
            .expect("t0");
        assert_eq!(s0.total_regret, 0.0);
        assert!((s0.total_skill - 80.0).abs() < 1e-9);

        let s1 = tracker
            .step_selfplay(train_input(1, 30_080.0, 30_300.0, 1480.0), 30_120.0)
            .expect("t1");
        assert_eq!(s1.total_regret, 0.0);
        assert!((s1.delta_luck.expect("dl") - 0.0).abs() < 1e-9);
        assert!((s1.total_skill - 120.0).abs() < 1e-9);
    }

    #[test]
    fn player_mistake_isolated_to_skill() {
        let mut tracker = LuckTracker::new(P90Config::default(), 77).expect("默认配置合法");
        let s0 = tracker
            .observe_decision(train_input(0, 30_000.0, 30_300.0, 1000.0))
            .expect("turn 0");
        assert_eq!(s0.delta_luck, None);
        assert_eq!(tracker.z_luck(), None);

        // 玩家失误选了一个低于基线 500 分、低于最优 800 分的动作
        tracker
            .record_actual(ActualChoiceInput {
                hand_official_score: 30_000.0,
                best_official_score: 30_300.0,
                actual_official_score: 29_500.0,
                unbiased_actual_official_score: None,
            })
            .expect("结算成功");

        // 下一回合按实际动作期望分 29_500 无波动落地
        let s1 = tracker
            .observe_decision(train_input(1, 29_500.0, 29_700.0, 990.0))
            .expect("turn 1");
        assert_eq!(s1.delta_luck, Some(0.0));
        assert!((s1.total_luck - 0.0).abs() < 1e-9);
        assert!((s1.total_skill - (-500.0)).abs() < 1e-9);
        assert!((s1.total_regret - 800.0).abs() < 1e-9);
    }

    #[test]
    fn forced_race_bridge_preserves_zero_mean() {
        let mut tracker = LuckTracker::new(P90Config::default(), 77).expect("默认配置合法");
        // 跨越强制赛（例如 turn 10 -> turn 13，间隔 3 回合），正负对称的桥接残差应保持零均值
        let deltas = [180.0, -180.0, 240.0, -240.0];
        let turns = [0, 3, 6, 9, 12];
        let mut q = 30_000.0;

        tracker
            .step_selfplay(train_input(turns[0], q, q + 100.0, 1200.0), q + 100.0)
            .expect("t0");
        q += 100.0;

        for (idx, &d) in deltas.iter().enumerate() {
            let next_hand = q + d;
            let snap = tracker
                .step_selfplay(
                    train_input(turns[idx + 1], next_hand, next_hand + 50.0, 1100.0),
                    next_hand + 50.0,
                )
                .expect("bridge step");
            assert!((snap.delta_luck.expect("有增量") - d).abs() < 1e-9);
            q = next_hand + 50.0;
        }

        let snap = tracker.snapshot().expect("有快照");
        assert!(snap.total_luck.abs() < 1e-9);
        assert!(snap.luck_z.abs() < 1e-9);
    }

    #[test]
    fn heteroscedastic_sigma_rem_and_luck_z_curve() {
        let mut tracker = LuckTracker::new(P90Config::default(), 77).expect("默认配置合法");
        let s0 = tracker
            .step_selfplay(train_input(0, 30_000.0, 30_000.0, 2000.0), 30_000.0)
            .expect("t0");
        // T0: gamma_0 = 0.70 -> sigma_rem = 0.70 * 2000 = 1400
        assert!((s0.sigma_rem - 1400.0).abs() < 1e-6);
        assert_eq!(tracker.z_luck(), None);

        // T24: gamma(24) = 1.0 - 0.30 * (53/77), rollout_stdev = 1800
        let s24 = tracker
            .step_selfplay(train_input(24, 30_400.0, 30_400.0, 1800.0), 30_400.0)
            .expect("t24");
        let expected_gamma24 = 1.0 - 0.30 * (53.0 / 77.0);
        assert!((s24.sigma_rem - expected_gamma24 * 1800.0).abs() < 1e-6);
        assert!(tracker.z_luck().expect("t24 z_luck") > 0.0);

        // T77: gamma(77) = 1.0 -> sigma_rem = rollout_stdev
        let s77 = tracker
            .step_selfplay(train_input(77, 30_400.0, 30_400.0, 250.0), 30_400.0)
            .expect("t77");
        assert!((s77.sigma_rem - 250.0).abs() < 1e-6);

        // rollout_stdev == 0.0 时按 sigma_final * sqrt(rem/77) 回落
        let s_zero = tracker
            .step_selfplay(train_input(48, 30_400.0, 30_400.0, 0.0), 30_400.0)
            .expect("t48 zero stdev");
        let expected_fallback = (0.70 * 2000.0) * (29.0f64 / 77.0).sqrt();
        assert!((s_zero.sigma_rem - expected_fallback).abs() < 1e-6);
    }

    #[test]
    fn event_surface_updates_luck_without_advancing_streak() {
        let cfg = P90Config {
            guard_turn: 10,
            confirm_turns: 2,
            ..P90Config::default()
        };
        let mut tracker = LuckTracker::new(cfg, 77).expect("配置合法");
        tracker
            .step_selfplay(train_input(0, 30_000.0, 30_000.0, 1000.0), 30_000.0)
            .expect("t0");
        let s_train = tracker
            .step_selfplay(train_input(12, 24_000.0, 24_000.0, 800.0), 24_000.0)
            .expect("t12 train");
        assert_eq!(s_train.quit_status, QuitStatus::Warn { streak: 1 });

        let event_in = DecisionInput {
            turn: 13,
            surface: DecisionSurface::Event,
            hand_official_score: 23_700.0,
            best_official_score: 23_850.0,
            rollout_stdev: 800.0,
            career_failed_rate: 0.0,
            hard_quit_triggered: false,
        };
        let s_ev = tracker.step_selfplay(event_in, 23_850.0).expect("t13 event");
        assert_eq!(s_ev.delta_luck, Some(-300.0));
        assert!((s_ev.total_luck - (-6300.0)).abs() < 1e-9);
        assert!((s_ev.total_skill - 150.0).abs() < 1e-9);
        assert_eq!(s_ev.quit_status, QuitStatus::Warn { streak: 1 });
    }

    #[test]
    fn p90_guard_hysteresis_and_hard_fail() {
        let cfg = P90Config {
            guard_turn: 12,
            confirm_turns: 2,
            ..P90Config::default()
        };
        let mut tracker = LuckTracker::new(cfg, 77).expect("配置合法");

        // 严重黑脸但仍在保护期（turn < 12）-> 保持 Ok
        tracker
            .step_selfplay(train_input(0, 30_000.0, 30_000.0, 1000.0), 30_000.0)
            .expect("t0");
        let s10 = tracker
            .step_selfplay(train_input(10, 24_000.0, 24_000.0, 800.0), 24_000.0)
            .expect("t10");
        assert_eq!(s10.quit_status, QuitStatus::Ok);

        // 过保护期后第 1 次低概率 -> Warn(streak=1)
        let s12 = tracker
            .step_selfplay(train_input(12, 24_000.0, 24_000.0, 800.0), 24_000.0)
            .expect("t12");
        assert_eq!(s12.quit_status, QuitStatus::Warn { streak: 1 });

        // 连续第 2 次低概率 -> Quit(LowP90Probability { streak: 2 })
        let s13 = tracker
            .step_selfplay(train_input(13, 24_000.0, 24_000.0, 800.0), 24_000.0)
            .expect("t13");
        assert_eq!(
            s13.quit_status,
            QuitStatus::Quit {
                reason: QuitReason::LowP90Probability { streak: 2 }
            }
        );

        // 重置后验证硬重开：自由赛失败优先于保护期
        tracker.reset();
        let mut fail_in = train_input(3, 30_000.0, 30_000.0, 1000.0);
        fail_in.career_failed_rate = 0.99;
        let s_fail = tracker.observe_decision(fail_in).expect("hard fail");
        assert_eq!(
            s_fail.quit_status,
            QuitStatus::Quit {
                reason: QuitReason::HardCareerFailed
            }
        );

        // 错失关键大成功节点触发 HardEventMissed
        tracker.reset();
        let mut cp_in = train_input(6, 30_000.0, 30_000.0, 1000.0);
        cp_in.hard_quit_triggered = true;
        let s_cp = tracker.observe_decision(cp_in).expect("checkpoint missed");
        assert_eq!(
            s_cp.quit_status,
            QuitStatus::Quit {
                reason: QuitReason::HardEventMissed { turn: 6 }
            }
        );
    }

    #[test]
    fn advice_surface_updates_luck_without_advancing_streak() {
        let cfg = P90Config {
            guard_turn: 10,
            confirm_turns: 2,
            ..P90Config::default()
        };
        let mut tracker = LuckTracker::new(cfg, 77).expect("配置合法");
        tracker
            .step_selfplay(train_input(0, 30_000.0, 30_000.0, 1000.0), 30_000.0)
            .expect("t0");

        // Turn 12 Train 触发第 1 次 Warn
        let s_train = tracker
            .step_selfplay(train_input(12, 24_000.0, 24_000.0, 800.0), 24_000.0)
            .expect("t12 train");
        assert_eq!(s_train.quit_status, QuitStatus::Warn { streak: 1 });

        // 同回合/次回合 Advice 决策：虽然极低概率，但只更新运气，不推进 streak 也不升级为 Quit
        let advice_in = DecisionInput {
            turn: 13,
            surface: DecisionSurface::Auxiliary,
            hand_official_score: 23_500.0,
            best_official_score: 23_600.0,
            rollout_stdev: 800.0,
            career_failed_rate: 0.0,
            hard_quit_triggered: false,
        };
        let s_adv = tracker.step_selfplay(advice_in, 23_600.0).expect("t13 advice");
        assert_eq!(s_adv.delta_luck, Some(-500.0));
        assert!((s_adv.total_luck - (-6500.0)).abs() < 1e-9);
        assert_eq!(s_adv.quit_status, QuitStatus::Warn { streak: 1 });

        // 下一次 Train 才将 streak 推进到 2 并触发 Quit
        let s_train2 = tracker
            .step_selfplay(train_input(13, 23_600.0, 23_600.0, 800.0), 23_600.0)
            .expect("t13 train");
        assert_eq!(
            s_train2.quit_status,
            QuitStatus::Quit {
                reason: QuitReason::LowP90Probability { streak: 2 }
            }
        );
    }

    #[test]
    fn mid_entry_degrades_relative_p90() {
        let mut tracker = LuckTracker::new(P90Config::default(), 77).expect("默认配置合法");
        // 从 turn 20 中途介入
        let s20 = tracker
            .step_selfplay(train_input(20, 30_000.0, 30_000.0, 900.0), 30_000.0)
            .expect("t20");
        assert!(s20.mid_entry);
        assert_eq!(s20.p90_prob, 1.0);
        assert_eq!(s20.p90_z, 0.0);
        assert_eq!(s20.quit_status, QuitStatus::Ok);

        // 即使后续大跌，相对 P90 仍降级为 Ok（除非硬重开）
        let s25 = tracker
            .step_selfplay(train_input(25, 22_000.0, 22_000.0, 800.0), 22_000.0)
            .expect("t25");
        assert!(s25.mid_entry);
        assert_eq!(s25.p90_prob, 1.0);
        assert_eq!(s25.p90_z, 0.0);
        assert_eq!(s25.quit_status, QuitStatus::Ok);

        // 硬重开仍正常生效
        let mut hard = train_input(26, 22_000.0, 22_000.0, 800.0);
        hard.career_failed_rate = 1.0;
        let s26 = tracker.observe_decision(hard).expect("t26 hard");
        assert_eq!(
            s26.quit_status,
            QuitStatus::Quit {
                reason: QuitReason::HardCareerFailed
            }
        );
    }

    #[test]
    fn normal_survival_accuracy() {
        let cases = [
            (-2.0, 0.977249868),
            (-1.0, 0.841344746),
            (0.0, 0.500000000),
            (1.28155, 0.100000275),
            (2.05375, 0.019999950),
            (2.32635, 0.009999944),
        ];
        for (z, expected) in cases {
            let got = normal_survival(z);
            let err = (got - expected).abs();
            assert!(err < 1e-6, "z={z}: expected={expected}, got={got}, err={err}");
        }
    }

    #[test]
    fn config_validation_rejects_invalid_values() {
        assert!(P90Config::default().validate(77).is_ok());

        let invalid_cases = [
            P90Config {
                target_score: -1.0,
                ..P90Config::default()
            },
            P90Config {
                target_score: f64::NAN,
                ..P90Config::default()
            },
            P90Config {
                guard_turn: -1,
                ..P90Config::default()
            },
            P90Config {
                guard_turn: 78,
                ..P90Config::default()
            },
            P90Config {
                confirm_turns: 0,
                ..P90Config::default()
            },
            P90Config {
                prior_variance_shrink: 0.0,
                ..P90Config::default()
            },
            P90Config {
                prior_variance_shrink: 1.5,
                ..P90Config::default()
            },
            P90Config {
                hard_quit_career_failed_rate: 1.5,
                ..P90Config::default()
            },
        ];

        for cfg in invalid_cases {
            assert!(cfg.validate(77).is_err(), "应拒绝非法配置: {cfg:?}");
            assert!(LuckTracker::new(cfg, 77).is_err());
        }
    }

    #[test]
    fn dynamic_rank_thresholds_and_regret_penalty() {
        let cases = [
            (P90Mode::Aggressive, 0.50, 0.50, 0.50),
            (P90Mode::Balanced, 0.50, 0.375, 0.25 + 0.25 / 66.0),
            (P90Mode::Conservative, 0.25, 0.125, 0.25 / 66.0),
        ];
        for (mode, at_12, at_45, at_77) in cases {
            let tracker = LuckTracker::new(
                P90Config {
                    mode,
                    guard_turn: 12,
                    ..P90Config::default()
                },
                77,
            )
            .expect("valid");
            assert!((tracker.rank_threshold(12) - at_12).abs() < 1e-9);
            assert!((tracker.rank_threshold(45) - at_45).abs() < 1e-9);
            assert!((tracker.rank_threshold(77) - at_77).abs() < 1e-9);
        }

        // 激进档（50% → 50%）：手气持平（0），但玩家偏离 AI 产生遗憾 -> 净排位 < 50% 触发 Warn
        let mut tracker = LuckTracker::new(
            P90Config {
                mode: P90Mode::Aggressive,
                guard_turn: 12,
                confirm_turns: 2,
                ..P90Config::default()
            },
            77,
        )
        .expect("valid");
        let s0 = tracker
            .observe_decision(train_input(0, 80_000.0, 80_500.0, 1_500.0))
            .expect("t0");
        assert!((s0.luck_rank_pct - 0.5).abs() < 1e-9);
        assert_eq!(s0.quit_threshold, None);

        tracker
            .record_actual(ActualChoiceInput {
                hand_official_score: 80_000.0,
                best_official_score: 80_500.0,
                actual_official_score: 79_500.0,
                unbiased_actual_official_score: None,
            })
            .expect("actual");
        let s12 = tracker
            .observe_decision(train_input(12, 79_500.0, 79_600.0, 1_300.0))
            .expect("t12");
        assert!(s12.luck_z.abs() < 1e-9, "纯运气应为 0");
        assert!(s12.luck_rank_pct < 0.50, "扣除遗憾后净排位应低于 50%");
        assert_eq!(s12.quit_threshold, Some(0.50));
        assert_eq!(s12.quit_status, QuitStatus::Warn { streak: 1 });
    }

    #[test]
    fn absolute_target_score_uses_target_prob_thresholds() {
        let mut tracker = LuckTracker::new(
            P90Config {
                mode: P90Mode::Conservative,
                target_score: 90_000.0,
                guard_turn: 12,
                confirm_turns: 2,
                ..P90Config::default()
            },
            77,
        )
        .expect("valid");
        tracker
            .step_selfplay(train_input(0, 80_000.0, 80_000.0, 1_000.0), 80_000.0)
            .expect("t0");
        let s20 = tracker
            .step_selfplay(train_input(20, 80_000.0, 80_000.0, 800.0), 80_000.0)
            .expect("t20");
        assert_eq!(s20.quit_threshold, Some(0.01));
        assert!(s20.p90_prob < 0.01);
        assert_eq!(s20.quit_status, QuitStatus::Warn { streak: 1 });
    }

    #[test]
    fn relative_p90_starts_at_ten_percent_and_guards_late_false_quit() {
        let mut tracker = LuckTracker::new(P90Config::default(), 77).expect("默认配置合法");
        // T0: total_luck == 0, sigma_eff == sigma_final -> p90_prob == 10.0%
        let s0 = tracker
            .step_selfplay(train_input(0, 80_000.0, 80_050.0, 2_000.0), 80_050.0)
            .expect("t0");
        assert!(
            (s0.p90_prob - 0.10).abs() < 1e-5,
            "T0 相对 P90 概率应精确为 10%，实得 {}",
            s0.p90_prob
        );

        // T65 轻微负运气（-200），剩余 rollout_stdev=500：由于条件技术方差护栏，不应误判到 < 1%
        let s65 = tracker
            .step_selfplay(train_input(65, 79_850.0, 80_100.0, 500.0), 80_100.0)
            .expect("t65");
        assert!(
            s65.p90_prob > 0.02,
            "T65 轻微负运气应避免误退，实得 p90_prob={}",
            s65.p90_prob
        );

        // 严重负运气（累计 -6000）应清晰落入 < 1% 重开区间
        let s66 = tracker
            .step_selfplay(train_input(66, 74_300.0, 74_300.0, 500.0), 74_300.0)
            .expect("t66");
        assert!(
            s66.p90_prob < 0.01,
            "严重负运气应触发低 P90 概率，实得 p90_prob={}",
            s66.p90_prob
        );
    }
}
