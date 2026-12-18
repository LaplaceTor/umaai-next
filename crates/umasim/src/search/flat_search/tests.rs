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

/// 层1：复现剧本场景——首轮尾样本不足跳过淘汰、劣势候选在 n=128 淘汰、高右尾候选存活并在终局翻选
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
        128,
        "α=0.15 时首轮 n=64 尾样本不足 16 跳过淘汰，劣势候选应在 n=128 淘汰"
    );
    assert_eq!(out.action_results[0].count(), 256, "均值头名应存活至满额");
    assert_eq!(out.action_results[1].count(), 256, "高右尾候选应存活至终局");
    assert_eq!(out.best_action_idx, 1, "终局风险裁决应翻选高右尾候选");
    Ok(())
}

/// 层1：均值显著落后但右尾极高的候选在 IF 配对 J-Race 下胜出并在 n=128 早停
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
        128,
        "J 头名在 n=128 满足尾样本门槛后应以显著正 J 差淘汰对手并早停"
    );
    assert_eq!(out.action_results[0].count(), 128, "均值头名应于 n=128 被 J 头名淘汰");
    assert_eq!(out.action_results[2].count(), 128, "劣势候选应于 n=128 被淘汰");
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
