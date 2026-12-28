//! 可在首轮归约后冻结风险上下文的 CRN 配对 Race。

use anyhow::{Context, Result};
use umaai_core::diag::DiagGuard;

use super::{ProbeCounts, RolloutRuntime, SearchRoot, race_paired_diff, race_z_threshold, warn_rollout_failures};
use crate::search::objective::{RiskConfig, RiskContext, RiskPick, risk};
use crate::search::par;
use crate::search::result::{ActionResult, OrderedRollouts, SearchOutput};
use crate::search::searchable::FlatSearchGame;
use crate::search::terminal::{RolloutOutcome, TerminalRecord};

pub(super) const RACE_INIT_N: usize = 64;
const RACE_MIN_PAIRED: usize = 32;
const RACE_MIN_TAIL_SAMPLES: f64 = 16.0;

/// Race 首批采样结果，借用全部原始候选的统计；尚未执行显著性淘汰。
#[derive(Debug)]
pub struct RaceFirstRound<'a, D> {
    /// 原始下标对齐的评分统计，零成功的候选保留空项。
    pub action_results: &'a [ActionResult],
    /// 原始下标对齐的终局统计，失败样本不参与累加。
    pub terminal_results: &'a [D],
    /// 首批加权均值头名的原始下标，仅从有成功样本的候选中选出。
    pub leader_idx: usize,
}

/// Race 完成结果。全部候选的统计都保留，包含提前淘汰与零成功候选。
#[derive(Debug)]
pub struct RaceFinish<D> {
    /// 最终结果；若有有效风险裁决，中选下标指向风险首选。
    pub output: SearchOutput<usize, D>,
    /// 最终同轮存活集的加权均值头名（风险裁决基准，使用原始下标）。
    pub mean_best_action_idx: usize,
    /// 有效的最终风险裁决（使用原始下标）；启用风险目标且 λ = 0 时仍返回裁决。
    pub risk_pick: Option<RiskPick>,
}

/// 已完成首轮采样的 Race；借用根局面，批次归约走共享运行时。
#[must_use = "调用 finish 完成 Race 搜索"]
pub struct RacePrimed<'a, G: FlatSearchGame, F, T: TerminalRecord>
where
    G::Action: Send + Sync + Clone,
{
    run: RaceRun<'a, G, F, T>,
    first_leader: usize,
}

impl<'a, G, F, T> RacePrimed<'a, G, F, T>
where
    G: FlatSearchGame,
    G::Action: Send + Sync + Clone,
    F: Fn(&G, usize, u64) -> Result<RolloutOutcome<T>> + Sync,
    T: TerminalRecord,
{
    pub(super) fn start(
        runtime: RolloutRuntime,
        game: &'a G,
        num_candidates: usize,
        root: SearchRoot,
        rollout: F,
        target_n: usize,
        record_ordered: bool,
    ) -> Result<Self> {
        let target_n = target_n.max(1);
        let mut run = RaceRun {
            runtime,
            game,
            root,
            rollout,
            target_n,
            record_ordered,
            action_results: (0..num_candidates)
                .map(|_| ActionResult::with_capacity(target_n))
                .collect(),
            terminal_results: (0..num_candidates).map(|_| T::Stats::default()).collect(),
            ordered_scores: (0..num_candidates).map(|_| Vec::with_capacity(target_n)).collect(),
            planned: vec![0; num_candidates],
            failed: vec![0; num_candidates],
            alive: (0..num_candidates).collect(),
            n_planned: 0,
            rounds: Vec::new(),
        };
        let first_leader = run.sample_round(RACE_INIT_N.min(run.target_n))?;
        Ok(Self { run, first_leader })
    }

    /// 借用完整首轮统计；首轮已经耗尽预算或只剩一名成功候选时仍可读取。
    pub fn first_round(&self) -> RaceFirstRound<'_, T::Stats> {
        RaceFirstRound {
            action_results: &self.run.action_results,
            terminal_results: &self.run.terminal_results,
            leader_idx: self.first_leader,
        }
    }

    /// 使用同一 CRN 种子表完成淘汰和终局裁决，不重跑首轮。
    ///
    /// 风险配置和上下文在各轮复用；传 None 按加权均值裁决。
    /// 搜索器上的预配风险目标不参与此入口；成功完成时向已挂载的探针写入一次完整记录。
    pub fn finish(self, risk: Option<(&RiskConfig, RiskContext)>) -> Result<RaceFinish<T::Stats>> {
        let _diag_guard = DiagGuard::suppress();
        self.run.finish(self.first_leader, risk)
    }
}

struct RaceRun<'a, G: FlatSearchGame, F, T: TerminalRecord>
where
    G::Action: Send + Sync + Clone,
{
    runtime: RolloutRuntime,
    game: &'a G,
    root: SearchRoot,
    rollout: F,
    target_n: usize,
    record_ordered: bool,
    action_results: Vec<ActionResult>,
    terminal_results: Vec<T::Stats>,
    ordered_scores: Vec<Vec<Option<f64>>>,
    planned: Vec<usize>,
    failed: Vec<usize>,
    alive: Vec<usize>,
    n_planned: usize,
    rounds: Vec<Vec<usize>>,
}

impl<G, F, T> RaceRun<'_, G, F, T>
where
    G: FlatSearchGame,
    G::Action: Send + Sync + Clone,
    F: Fn(&G, usize, u64) -> Result<RolloutOutcome<T>> + Sync,
    T: TerminalRecord,
{
    fn sample_round(&mut self, next_target: usize) -> Result<usize> {
        let offset = self.n_planned;
        let batch = next_target - offset;
        // 候选优先平铺，保序收集；每候选按 CRN 槽位顺序归约，串并行浮点求和顺序相同。
        let total_jobs = self
            .alive
            .len()
            .checked_mul(batch)
            .context("Race 本轮 rollout 数超出上限")?;
        let alive = &self.alive;
        let seeds = &self.root.seeds;
        let game = self.game;
        let rollout = &self.rollout;
        let run = |job: usize| rollout(game, alive[job / batch], seeds.seed_at(offset + job % batch));
        let outcomes: Vec<_> = if self.runtime.is_parallel() {
            par::map_range(total_jobs, run)
        } else {
            (0..total_jobs).map(run).collect()
        };
        let mut outcomes = outcomes.into_iter();
        for &idx in &self.alive {
            self.planned[idx] += batch;
            self.runtime.apply_batch(
                "RACE",
                idx,
                offset,
                outcomes.by_ref().take(batch),
                &mut self.action_results[idx],
                &mut self.terminal_results[idx],
                &mut self.ordered_scores[idx],
                &mut self.failed[idx],
            )?;
        }
        self.n_planned = next_target;
        self.alive.retain(|&idx| self.action_results[idx].count() > 0);
        self.best_mean_alive()
            .context("所有存活候选动作的 rollout 均失败，搜索结果不可用")
    }

    /// 按同轮存活集取加权均值头名的原始下标。
    fn best_mean_alive(&self) -> Option<usize> {
        self.alive.iter().copied().max_by(|&a, &b| {
            self.action_results[a]
                .cmp_weighted_mean(&self.action_results[b], self.root.radical_factor)
                .then_with(|| b.cmp(&a))
        })
    }

    /// 按同轮存活集求风险排序，并把结果映射回原候选下标。
    fn rank_risk(&self, leader: usize, config: &RiskConfig, context: &RiskContext) -> Option<Vec<RiskPick>> {
        let leader_local = self.alive.iter().position(|&idx| idx == leader)?;
        // 只借样本行：风险排序不会改有序分，克隆整份存活集是多余拷贝
        let rows: Vec<&[Option<f64>]> = self
            .alive
            .iter()
            .map(|&idx| self.ordered_scores[idx].as_slice())
            .collect();
        let mut picks = risk::rank(&rows, leader_local, config, context)?;
        for pick in &mut picks {
            pick.index = self.alive[pick.index];
        }
        Some(picks)
    }

    /// 基于影响函数配对差分，以综合目标头名 `j_leader` 为基准执行淘汰（`μ == 0` 路径）。
    fn eliminate_by_if_objective(&mut self, j_leader: usize, alpha: f64, lambda: f64) {
        let z = race_z_threshold(self.n_planned);
        self.alive.retain(|&idx| {
            if idx == j_leader {
                return true;
            }
            let (pair_count, mean_d, se_if) =
                risk::paired_objective_diff(&self.ordered_scores[j_leader], &self.ordered_scores[idx], alpha, lambda);
            !(pair_count >= RACE_MIN_PAIRED
                && alpha * (pair_count as f64) >= RACE_MIN_TAIL_SAMPLES
                && mean_d > 0.0
                && mean_d >= z * se_if)
        });
    }

    fn eliminate(&mut self, leader: usize, picks: Option<&[RiskPick]>) {
        let protected = picks.map(|picks| {
            let mut protected = vec![false; self.action_results.len()];
            if let Some(top) = picks.first() {
                protected[top.index] = true;
            }
            let leader_obj = picks
                .iter()
                .find(|p| p.index == leader)
                .map_or(f64::NEG_INFINITY, |p| p.objective);
            for pick in picks {
                if pick.objective >= leader_obj {
                    protected[pick.index] = true;
                }
            }
            protected
        });
        let z = race_z_threshold(self.n_planned);
        self.alive.retain(|&idx| {
            if idx == leader || protected.as_ref().is_some_and(|p| p[idx]) {
                return true;
            }
            // 与 `cmp_weighted_mean` 同一全序口径：平局（含同值）保留
            if self.action_results[idx].cmp_weighted_mean(&self.action_results[leader], self.root.radical_factor)
                != std::cmp::Ordering::Less
            {
                return true;
            }
            let (pair_count, mean_d, paired_se) =
                race_paired_diff(&self.ordered_scores[leader], &self.ordered_scores[idx]);
            !(pair_count >= RACE_MIN_PAIRED && mean_d > 0.0 && mean_d >= z * paired_se)
        });
    }

    fn finish(mut self, mut leader: usize, risk: Option<(&RiskConfig, RiskContext)>) -> Result<RaceFinish<T::Stats>> {
        let active_risk = risk.and_then(|(cfg, ctx)| {
            let lambda = risk::effective_lambda(cfg, ctx.z_luck, ctx.gate);
            (lambda > 0.0).then_some((cfg, ctx, lambda))
        });
        loop {
            if self.alive.len() == 1 || self.n_planned >= self.target_n {
                self.rounds.push(self.alive.clone());
                break;
            }
            match active_risk {
                Some((cfg, ctx, lambda)) if cfg.mu == 0.0 => {
                    // 配对数不超过 n_planned：尾样本必然不足时本轮注定不淘汰，跳过排序与影响函数计算
                    if cfg.alpha * (self.n_planned as f64) >= RACE_MIN_TAIL_SAMPLES
                        && let Some(picks) = self.rank_risk(leader, cfg, &ctx)
                        && let Some(top) = picks.first()
                    {
                        self.eliminate_by_if_objective(top.index, cfg.alpha, lambda);
                        if !self.alive.contains(&leader)
                            && let Some(new_leader) = self.best_mean_alive()
                        {
                            leader = new_leader;
                        }
                    }
                }
                Some((cfg, ctx, _)) => {
                    let picks = self.rank_risk(leader, cfg, &ctx);
                    self.eliminate(leader, picks.as_deref());
                }
                None => {
                    self.eliminate(leader, None);
                }
            }
            self.rounds.push(self.alive.clone());
            if self.alive.len() == 1 {
                break;
            }
            leader = self.sample_round(self.n_planned.saturating_mul(2).min(self.target_n))?;
        }

        let risk_pick = risk.and_then(|(cfg, ctx)| self.rank_risk(leader, cfg, &ctx)?.into_iter().next());
        let best_action_idx = risk_pick.map_or(leader, |p| p.index);
        warn_rollout_failures(self.failed.iter().sum(), "RACE");
        let num_candidates = self.action_results.len();
        let counts = self.root.probe_started.map(|_| ProbeCounts {
            planned: self.planned,
            succeeded: self.action_results.iter().map(|r| r.count() as usize).collect(),
            failed: self.failed,
        });
        let mut output = SearchOutput::with_terminals_and_best(
            (0..num_candidates).collect(),
            self.action_results,
            self.terminal_results,
            self.root.radical_factor,
            best_action_idx,
        )?;
        if self.record_ordered {
            output.ordered_rollouts = Some(OrderedRollouts {
                root_seed: self.root.seeds.root(),
                per_candidate: self.ordered_scores,
            });
        }
        self.runtime.emit_probe(
            self.game.turn() as usize,
            &self.root,
            counts,
            best_action_idx,
            self.rounds,
        );
        Ok(RaceFinish {
            output,
            mean_best_action_idx: leader,
            risk_pick,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use anyhow::Result;
    use rand::SeedableRng;
    use rand::rngs::StdRng;

    use super::RACE_INIT_N;
    use crate::game::base::basic::BasicGame;
    use crate::search::config::{SearchConfig, SearchScheme};
    use crate::search::flat_search::FlatSearch;
    use crate::search::objective::{Objective, RiskConfig, RiskContext, RiskGate};
    use crate::testutil;

    fn serial() -> std::sync::MutexGuard<'static, ()> {
        testutil::SEARCH_SERIAL.lock().unwrap_or_else(|err| err.into_inner())
    }

    /// 8 臂 CRN 右尾搏高臂：`λ > 0, μ = 0` 下首轮 n=64 因尾样本门槛跳过淘汰，
    /// n=128 后淘汰劣势臂并选中低均值高右尾的 1 号臂。
    #[test]
    fn if_paired_j_race_preserves_right_tail_arm_at_64_and_selects_it() -> Result<()> {
        let _serial = serial();
        let game = testutil::basic_game()?;
        let cfg = SearchConfig::default()
            .with_search_n(256)
            .with_scheme(SearchScheme::Race);
        let risk = RiskConfig {
            alpha: 0.15,
            lambda_max: 0.5,
            mu: 0.0,
            ..RiskConfig::default()
        };
        let ctx = RiskContext {
            z_luck: Some(2.5),
            sigma_rem: Some(2000.0),
            gate: RiskGate::default(),
        };
        let sink = Arc::new(Mutex::new(Vec::new()));
        let mut rng = StdRng::seed_from_u64(9001);
        let fs = FlatSearch::<BasicGame>::new(cfg)
            .with_parallel(false)
            .with_probe(sink.clone())
            .with_objective(Objective::Risk(risk))
            .with_risk_context(ctx);
        let out = fs.search_indices(&game, 8, &mut rng, |_g, idx, seed| {
            let common = ((seed % 1000) as f64 - 500.0) * 4.0;
            // Arm 0 稳健均值最高；Arm 1 均值略低但右尾 15% 极高（综合目标 J 胜出）；
            // Arm 2..7 均值与右尾均显著落后。
            let score = match idx {
                0 => 85_000.0 + common,
                1 => {
                    let tail = if seed % 20 < 3 { 2000.0 } else { -400.0 };
                    85_000.0 + common + tail
                }
                _ => 82_000.0 + common - (idx as f64) * 100.0,
            };
            Ok(score)
        })?;

        let probes = sink.lock().expect("探针锁");
        assert_eq!(
            probes[0].sh_rounds[0],
            vec![0, 1, 2, 3, 4, 5, 6, 7],
            "α=0.15 时 n=64 仅有 9.6 < 16 个尾样本，首轮不应淘汰任何候选"
        );
        assert_eq!(out.best_action_idx, 1, "终局应选中低均值高右尾的 1 号臂");
        assert!(
            out.action_results[1].mean() < out.action_results[0].mean(),
            "前提校验：1 号臂均值应低于 0 号臂"
        );
        for (arm, result) in out.action_results.iter().enumerate().skip(2) {
            assert_eq!(
                result.count(),
                128,
                "劣势臂 {arm} 应在满足尾样本门槛后的 n=128 轮被淘汰"
            );
        }
        assert!(
            out.action_results[1].count() >= 128,
            "1 号臂应在首轮保留并在后续轮次中胜出"
        );
        Ok(())
    }

    /// `μ > 0` 保留原有 `protected` 掩码淘汰路径（首轮即可淘汰劣势臂，同时保护高右尾臂）
    #[test]
    fn mu_positive_keeps_protected_mask_elimination() -> Result<()> {
        let _serial = serial();
        let game = testutil::basic_game()?;
        let cfg = SearchConfig::default()
            .with_search_n(256)
            .with_scheme(SearchScheme::Race);
        let risk = RiskConfig {
            alpha: 0.15,
            lambda_max: 0.5,
            delta_ratio: 0.5,
            mu: 1.0,
            ..RiskConfig::default()
        };
        let ctx = RiskContext {
            z_luck: Some(2.5),
            sigma_rem: Some(2000.0),
            gate: RiskGate::default(),
        };
        let mut rng = StdRng::seed_from_u64(9002);
        let fs = FlatSearch::<BasicGame>::new(cfg)
            .with_parallel(false)
            .with_objective(Objective::Risk(risk))
            .with_risk_context(ctx);
        let out = fs.search_indices(&game, 3, &mut rng, |_g, idx, seed| {
            let common = ((seed % 400) as f64) - 200.0;
            let bucket = seed % 10;
            let score = match idx {
                0 => 85_000.0 + common,
                1 => {
                    let tail = if bucket < 2 { 1500.0 } else { -300.0 };
                    85_000.0 - 200.0 + common + tail
                }
                _ => 82_000.0 + common,
            };
            Ok(score)
        })?;

        assert_eq!(
            out.action_results[2].count(),
            RACE_INIT_N as u32,
            "μ > 0 沿用 protected 掩码路径，劣势臂应在首轮 n=64 淘汰"
        );
        assert_eq!(out.action_results[0].count(), 256);
        assert_eq!(out.action_results[1].count(), 256);
        assert_eq!(out.best_action_idx, 1, "高右尾臂受保护存活并在终局翻选");
        Ok(())
    }
}
