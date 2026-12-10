//! 契约 impl（`Game` / `TrainingValueSource` / `FlatSearchGame`）
//!
//! 契约 trait 的 impl 必须整体落在同一文件；可拆的只有 inherent `impl`（见 AGENTS.md）。

use anyhow::{Result, anyhow};
use rand::Rng;
use rand::rngs::StdRng;
use umaai_core::gamedata::EventData;
use umasim::game::base::BasePerson;
use umasim::game::{Game, StageId, SupportCard, Trainer, TrainingBasicTable, TrainingValueSource, Uma};
use umasim::search::FlatSearchGame;
use umasim::trainer::RandomTrainer;

use super::{Action, ScenarioGame, Stage};
use crate::MAX_TURN;

impl TrainingValueSource for ScenarioGame {
    /// 剧本资产里的训练表（真实剧本换成自己的数值表）
    fn training_basic_table(&self) -> &TrainingBasicTable {
        &self.data.training_basic_value
    }
}

impl Game for ScenarioGame {
    type Person = BasePerson;
    type Action = Action;

    fn turn(&self) -> i32 {
        self.base.turn
    }

    fn max_turn(&self) -> i32 {
        MAX_TURN
    }

    fn rule_master(&self) -> Option<u64> {
        self.base.master()
    }

    fn set_rule_master(&mut self, master: u64) {
        // 引擎两轴 + 剧本自持的策略轴一起重置（底座入口叫 init_rule_streams，刻意不与契约同名）
        self.base.init_rule_streams(master);
        self.reset_strategy_stream();
    }

    fn stage(&self) -> StageId {
        self.stage.into()
    }

    fn next(&mut self) -> bool {
        if let Some(stage) = self.stage.next() {
            self.stage = stage;
        } else if self.turn < self.max_turn() {
            self.turn += 1;
            self.stage = Stage::Begin;
            // 新回合：两条引擎流与自持的策略流一起按 `(master, 新回合)` 重新派生（CRN 配对来源）
            self.base.reset_rule_streams();
            self.reset_strategy_stream();
        } else {
            return false;
        }
        true
    }

    fn run_stage<T: Trainer<Self>>(&mut self, trainer: &T, decision: &mut StdRng) -> Result<()> {
        // 三条轴各就各位：局面流 / 事件流从底座取出，策略流本局面自持，决策流只给 Trainer。
        // 取出-放回成对执行（中途出错也先放回再传播），避免推进过的流状态被丢掉。
        let mut streams = self.base.take_rule_streams()?;
        let Some(mut strategy) = self.strategy else {
            return Err(anyhow!(
                "策略流缺失：主种子已注入但策略流未派生，应先调用 set_rule_master"
            ));
        };
        let res = self.stage_body(trainer, decision, &mut streams, &mut strategy);
        self.base.put_rule_streams(streams);
        self.strategy = Some(strategy);
        res
    }

    fn list_actions(&self) -> Result<Vec<Self::Action>> {
        // 模板：五个训练 + 休息；真实剧本在这里列自己的动作（比赛 / 出行 / 剧本机制）
        let mut actions: Vec<Action> = (0..5u8).map(Action::Train).collect();
        actions.push(Action::Rest);
        Ok(actions)
    }

    fn generate_events(&self, _rng: &mut impl Rng) -> Vec<EventData> {
        // 模板留白：真实剧本在这里生成回合事件（固定回合 / 概率 / 剧本条件）
        Vec::new()
    }

    fn apply_event(&mut self, event: &EventData, choice: usize, rng: &mut impl Rng) -> Result<()> {
        // 引擎底座负责通用事件结算；剧本自己的特殊事件在这里补分支
        if let Some(result) = self.base.apply_base_event(event, choice, rng) {
            self.base.uma.update_flags(&result);
        }
        Ok(())
    }

    fn persons(&self) -> &[Self::Person] {
        &self.persons
    }

    fn persons_mut(&mut self) -> &mut [Self::Person] {
        &mut self.persons
    }

    fn init_persons(&mut self) -> Result<()> {
        // 模板：卡组人头 + 理事长；真实剧本按自己的卡池与友人规则构造
        let persons: Vec<BasePerson> = self
            .base
            .deck
            .iter()
            .map(BasePerson::try_from)
            .collect::<Result<Vec<_>>>()?;
        for person in persons {
            self.add_person(person);
        }
        self.add_person(BasePerson::yayoi());
        Ok(())
    }

    fn distribution(&self) -> &Vec<Vec<i32>> {
        &self.base.distribution
    }

    fn distribution_mut(&mut self) -> &mut Vec<Vec<i32>> {
        &mut self.base.distribution
    }

    fn absent_rate_drop(&self) -> i32 {
        self.base.absent_rate_drop
    }

    fn deyilv(&mut self, _person_index: i32) -> f32 {
        // 模板留白：真实剧本按自己的卡组效果算「人头得意率」
        1.0
    }

    fn has_group_buff(&self) -> bool {
        self.base.friend.group_buff_turn > 0
    }

    fn train_level(&self, train: usize) -> usize {
        // 上限取该训练位的等级行数（模板表档位可能少于 5），不是固定 5
        let levels = self.training_basic_table().get(train).map_or(1, Vec::len).max(1);
        (self.base.train_level_count[train] as usize / 4 + 1).clamp(1, levels)
    }

    fn uma(&self) -> &Uma {
        &self.base.uma
    }

    fn uma_mut(&mut self) -> &mut Uma {
        &mut self.base.uma
    }

    fn deck(&self) -> &Vec<SupportCard> {
        &self.base.deck
    }
}

impl FlatSearchGame for ScenarioGame {
    /// rollout 基策（模板用契约参考实现；真实剧本换成自己的策略）
    type RolloutTrainer = RandomTrainer;

    /// 没有 leaf 估值器时声明 `false`：搜索入口会直接拒绝 `max_depth > 0`
    const SUPPORTS_TRUNCATED_LEAF: bool = false;

    fn default_rollout_trainer() -> Self::RolloutTrainer {
        RandomTrainer
    }

    fn apply_root_action(&mut self, action: &Self::Action, _decision: &mut StdRng) -> Result<()> {
        let mut strategy = self
            .strategy
            .ok_or_else(|| anyhow!("策略流缺失：应先调用 set_rule_master"))?;
        let result = self.apply_action(action, &mut strategy);
        self.strategy = Some(strategy);
        result
    }

    fn fork_for_rollout(&self, rollout_seed: u64) -> Self {
        // 分支 = 克隆 + 注入 rollout 主种子；任何不由传入 rng 驱动的流都必须在这里重置
        let mut game = self.clone();
        game.set_rule_master(rollout_seed);
        game
    }
}

#[cfg(test)]
mod root_rng_tests {
    use rand::{RngCore, SeedableRng};

    use super::*;
    use crate::{ScenarioConfig, ScenarioData, ScenarioTrainer, testing};

    #[test]
    fn deterministic_root_actions_require_strategy_but_do_not_draw() -> Result<()> {
        let mut root = ScenarioGame {
            base: Default::default(),
            persons: vec![],
            stage: Stage::Train,
            strategy: None,
            data: ScenarioData::load(testing::data_dir())?.into(),
        };
        root.uma.max_vital = 100;
        root.uma.vital = 50;
        let trainer = ScenarioTrainer::new(ScenarioConfig { sample_order: vec![0] });
        let mut decision = StdRng::seed_from_u64(7);
        let untouched = decision.clone();
        for action in [Action::Train(0), Action::Rest] {
            let mut missing = root.clone();
            let err = missing.apply_root_action(&action, &mut decision).unwrap_err();
            assert!(err.to_string().contains("set_rule_master"));
            assert_eq!(missing, root);

            let mut branch = root.fork_for_rollout(42);
            branch.strategy.as_mut().unwrap().next_u64();
            let before = branch.strategy;
            let mut live = branch.clone();
            branch.apply_root_action(&action, &mut decision)?;
            match action {
                Action::Train(_) => {
                    live.run_stage(&trainer, &mut decision)?;
                    assert_eq!(branch, live);
                    assert_eq!(branch.train_level_count[0], 1);
                }
                Action::Rest => assert_eq!(branch.uma.vital, 70),
            }
            assert_eq!(branch.strategy, before);
            assert_eq!(decision, untouched);
        }
        Ok(())
    }
}
