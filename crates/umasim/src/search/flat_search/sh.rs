use super::*;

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
pub(super) struct ShParams {
    pub(super) target_n: usize,
    pub(super) eliminate_z: f64,
    pub(super) final_z: f64,
}

/// SH 搜索的内部完整结果
#[cfg(feature = "audit-arms")]
pub(super) struct ShOutcome<D> {
    pub(super) action_results: Vec<ActionResult>,
    pub(super) terminal_results: Vec<D>,
    pub(super) ordered_scores: Vec<Vec<Option<f64>>>,
    pub(super) planned: Vec<usize>,
    pub(super) failed: Vec<usize>,
    pub(super) best_action_idx: usize,
    pub(super) sh_rounds: Vec<Vec<usize>>,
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
    ordered_alive.sort_by(|&a, &b| action_results[b].cmp_weighted_mean(&action_results[a], radical_factor));
    ShRanking {
        ordered_alive,
        apply_mean_racing_guards: true,
    }
}

impl<G: FlatSearchGame> FlatSearch<G>
where
    G::Action: Send + Sync + Clone,
{
    /// 固定组 CRN 配对 Successive Halving / Racing 搜索
    ///
    /// 每轮所有存活候选共享同一段 `seeds[offset..offset+g]`，终局只在同 `n` 的存活候选间裁决，
    /// 彻底避免不等样本数终局比较带来的倒挂。
    #[allow(clippy::too_many_arguments)]
    #[cfg(feature = "audit-arms")]
    pub(super) fn search_sh<F, T, R>(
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
        let mut action_results: Vec<ActionResult> = (0..num_actions)
            .map(|_| ActionResult::with_capacity(params.target_n))
            .collect();
        let mut terminal_results: Vec<T::Stats> = (0..num_actions).map(|_| T::Stats::default()).collect();
        let mut ordered_scores: Vec<Vec<Option<f64>>> =
            (0..num_actions).map(|_| Vec::with_capacity(params.target_n)).collect();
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
}
