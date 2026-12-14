//! 搜索接入示例：引擎 `FlatSearch` + 默认 `Race` 分配
//!
//! 剧本只提供两件事：`list_actions` 给出候选、`FlatSearchGame` 实现告诉内核怎么
//! 建分支 / 执行根动作；采样次数、CRN 配对与显著性淘汰都在引擎。
//!
//! 真实训练员把本函数接进自己的 `select_action` 即可；需要两段式（首轮归约后先冻结
//! 风险上下文、再续跑）时改用 `FlatSearch::sample_race_first` + `RacePrimed::finish`。
//!
//! 纪律：不要把搜索塞进 `Game` 契约；`apply_root_action` 必须与 `run_stage` 内的
//! 动作结算逐字一致（见仓根 `ARCHITECTURE.md` §5）。

use anyhow::{Result, anyhow};
use rand::SeedableRng;
use rand::rngs::StdRng;
use umasim::game::Game;
use umasim::search::{FlatSearch, NoTerminal, SearchConfig};

use crate::game::{Action, ScenarioGame};

/// 一次最小搜索的结果（示例只暴露决策所需的最小面）
#[derive(Debug, Clone, PartialEq)]
pub struct SearchExample {
    /// 中选动作
    pub best_action: Action,
    /// 中选动作在 `list_actions` 里的下标
    pub best_idx: usize,
    /// 各候选的 rollout 样本数（与候选逐项对齐）
    pub candidate_n: Vec<usize>,
    /// 各候选的算术平均分（与候选逐项对齐）
    pub candidate_means: Vec<f64>,
}

/// 在给定局面上跑一次搜索（[`SearchConfig::scheme`] 缺省即 `Race`）
///
/// `seed` 同时作为规则主种子（决定根局面之后的随机路径）与搜索根种子；真实剧本
/// 应把两者分开配置，模板只演示最小接线。返回的候选统计可直接填进
/// `protocol::output::DecisionEnvelope` 的 `candidate_scores` / `candidate_n`。
pub fn search_example(game: &ScenarioGame, config: SearchConfig, seed: u64) -> Result<SearchExample> {
    let mut root = game.clone();
    root.set_rule_master(seed);
    let actions = root.list_actions()?;
    let mut rng = StdRng::seed_from_u64(seed);
    let out = FlatSearch::<ScenarioGame>::new(config).search(&root, &actions, &mut rng, |_| NoTerminal)?;
    let best_action = out
        .actions
        .get(out.best_action_idx)
        .cloned()
        .ok_or_else(|| anyhow!("搜索输出下标越界: {}", out.best_action_idx))?;
    Ok(SearchExample {
        best_action,
        best_idx: out.best_action_idx,
        candidate_n: out.action_results.iter().map(|r| r.count() as usize).collect(),
        candidate_means: out.action_results.iter().map(|r| r.mean()).collect(),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use umaai::Config;

    use super::*;
    use crate::testing;
    use crate::{ScenarioData, build_game};

    /// Race 搜索返回与候选对齐的统计（模板仓内数据未补齐时跳过）
    #[test]
    fn race_search_returns_aligned_stats() -> Result<()> {
        let Some(dir) = testing::static_data_dir() else {
            return Ok(());
        };
        umaai_core::Data::init(&dir)?;
        let cfg = Config::load_from_data_root(&dir, None)?;
        let data = Arc::new(ScenarioData::load(testing::data_dir())?);
        let mut game = build_game(&cfg, data)?;
        // 搜索根必须是合法决策点：模板建局停在 Begin，下推一格到 Train
        game.next();
        let search_cfg = SearchConfig {
            search_n: 8,
            ..SearchConfig::default()
        };
        let example = search_example(&game, search_cfg, 7)?;
        assert_eq!(
            example.candidate_n.len(),
            example.candidate_means.len(),
            "候选统计逐项对齐"
        );
        assert!(example.candidate_n.iter().all(|n| *n <= 8), "每候选不超过 search_n");
        assert!(example.best_idx < example.candidate_means.len(), "中选下标落在候选内");
        Ok(())
    }
}
