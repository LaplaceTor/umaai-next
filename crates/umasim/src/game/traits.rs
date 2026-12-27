//! 游戏契约 trait：引擎与剧本之间的接缝
//!
//! `Game` 为核心契约（含训练值公式与人头分配的默认实现）；
//! `TrainingValueSource` 是训练基础值表来源钩子，作为 `Game` 的 supertrait
//! （每个游戏必然提供表来源，默认公式才能取表）。`Trainer` 为决策侧契约。
//! 呈现 / 协议输出（`view` / 决策上下文等）不在本层，待上层阶段加回。

use std::fmt::{Debug, Display};
use std::iter::Sum;
use std::ops::AddAssign;

use anyhow::{Result, anyhow, ensure};
use rand::Rng;
use rand::distr::uniform::SampleUniform;
use rand::rngs::StdRng;
use rand_distr::{Distribution, Uniform};
use umaai_core::Data;
use umaai_core::diag;
use umaai_core::gamedata::{ActionValue, EventChoice, EventData, TriggerType};
use umaai_core::rng::EventRng;

use super::PersonType;
use crate::game::{CardTrainingEffect, StageId, SupportCard, Uma};

/// 训练基础值表：`[训练][等级 0 基] -> [速耐力根智 PT 体力消耗]`
///
/// 训练数与等级行数都按剧本表实际长度（默认公式不做 5 训练 / 5 级假设，见
/// [`Game::default_calc_training_value`]）。
pub type TrainingBasicTable = Vec<Vec<[i32; 7]>>;

/// 把一个随机字映射到权重表的分桶（无拒绝重抽、纯函数）
///
/// 与 [`sample_bucket`] 的区别：不构造 `Uniform`、不做拒绝采样，因此「同一个字」
/// 在任何调用点都映射到同一个桶——这是跨分支落位对齐的基础。
/// 全部权重为 0（没有可行桶）时返回 `None`。
pub fn bucket_of(word: u64, weights: &[i32]) -> Option<usize> {
    let total: i64 = weights.iter().map(|w| i64::from(*w)).sum();
    if total <= 0 {
        return None;
    }
    // Lemire 乘取高位：一次乘法定档，偏差 < total / 2^64，对权重表可忽略
    let pick = ((u128::from(word) * total as u128) >> 64) as i64;
    let mut acc = 0i64;
    for (index, weight) in weights.iter().enumerate() {
        acc += i64::from(*weight);
        if pick < acc {
            return Some(index);
        }
    }
    weights.len().checked_sub(1)
}

/// 恰好消费 1 个随机字的加权采样（无拒绝重抽）
///
/// 恒定消费 1 个字；全部桶权重为 0 时返回 `None`（仍消费 1 个字）。
pub fn sample_bucket_once(weights: &[i32], rng: &mut impl Rng) -> Option<usize> {
    let word = rng.next_u64();
    bucket_of(word, weights)
}

/// 优先选意向槽；若不可行，用同一个随机字在可行槽中重新分桶。
///
/// `intended` 是用原权重算出的槽，`blocked` 判断该槽的占位约束。
/// 仅回退时调用 `weights`；无可行权重时返回 `None`。此函数不消费随机流。
#[inline]
pub fn resolve_training_slot(
    word: u64,
    intended: usize,
    weights: impl FnOnce() -> [i32; 5],
    blocked: impl Fn(usize) -> bool,
) -> Option<usize> {
    if !blocked(intended) {
        return Some(intended);
    }
    let mut weights = weights();
    for (train, weight) in weights.iter_mut().enumerate() {
        if blocked(train) {
            *weight = 0;
        }
    }
    bucket_of(word, &weights)
}

/// 按已选基础行计算训练收益（含 PT 和体力），不做剧本增益或裁剪。
///
/// `status_bonus_mult` 按速耐力根智 PT 排列，传入已计算的成长率乘子。
#[inline]
pub fn training_value_from_row(
    basic_value: &[i32; 7],
    buffs: &CardTrainingEffect,
    train: usize,
    motivation: i32,
    person_count: usize,
    status_bonus_mult: &[f32; 6],
) -> ActionValue {
    let basic_motivation = ((motivation - 3) * 10) as f32;
    let m_youqing = 1.0 + 0.01 * buffs.youqing;
    let m_ganjing = 1.0 + 0.01 * basic_motivation * (1.0 + 0.01 * buffs.ganjing as f32);
    let m_xunlian = 1.0 + 0.01 * buffs.xunlian as f32;
    let m_person = 1.0 + 0.05 * person_count as f32;
    let mut ret = ActionValue::default();
    for i in 0..6 {
        let basic = basic_value[i];
        if basic > 0 {
            let base_val = (basic + buffs.bonus[i]) as f32;
            let real_value = base_val * m_youqing * m_ganjing * m_xunlian * m_person * status_bonus_mult[i];
            ret.status_pt[i] = real_value.floor() as i32;
        }
    }
    ret.vital = basic_value[6];
    if train == 4 && buffs.youqing > 0.0 {
        ret.vital += buffs.wiz_vital_bonus;
    }
    if ret.vital < 0 {
        ret.vital = (ret.vital as f32 * (1.0 - 0.01 * buffs.vital_cost_drop)) as i32;
    }
    ret
}

/// 返回应用卡面、状态及剧本修正前的训练失败率（百分比，封顶 99）。
#[inline]
pub fn base_training_failure_rate(vital: f32, threshold: f32) -> f32 {
    let base = if vital < threshold {
        (100.0 - vital) * (threshold - vital) / 40.0
    } else {
        0.0
    };
    base.clamp(0.0, 99.0)
}

/// 训练基础值表来源（剧本钩子）
///
/// 「无剧本」基础局由 [`crate::game::base`] 的 `BasicGame` 提供内置默认表；
/// 具体剧本在自己的 `Game` 实现上返回专属表。数值表归剧本数据，
/// 引擎侧不读任何具体剧本的全局数据。
pub trait TrainingValueSource {
    /// 取本游戏的训练基础值表
    fn training_basic_table(&self) -> &TrainingBasicTable;
}

/// 训练人头特性，用于随机分配
pub trait Person: Debug + Clone + PartialEq + Default {
    /// person type getter
    fn person_type(&self) -> PersonType;

    /// person index getter
    fn person_index(&self) -> i32;

    /// train type getter
    fn train_type(&self) -> i32;

    /// friendship getter
    fn friendship(&self) -> i32;

    /// hint getter
    fn hint(&self) -> bool;

    /// hint setter
    fn set_hint(&mut self, hint: bool);

    /// friendship setter
    ///
    /// 与 [`Person::set_hint`] 对称：羁绊的写入必须经统一出口
    /// （`BaseGame::add_friendship`），由出口负责爱娇加成、上限与卡面同步，调用方不要直接改。
    fn set_friendship(&mut self, friendship: i32);

    /// 支援卡 ID getter。非支援卡人头（理事长 / 记者 / NPC）返回 `None`。
    ///
    /// 用于把人头反查回卡组槽位，见 [`Game::deck_index_of`]。
    fn card_id(&self) -> Option<u32>;

    /// provided: 是否为友人，团队，记者或者理事长
    fn is_friend(&self) -> bool {
        self.train_type() > 4 || matches!(self.person_type(), PersonType::Reporter | PersonType::Yayoi)
    }

    /// 是否为剧本友人
    fn is_scenario_card(&self) -> bool {
        self.person_type() == PersonType::ScenarioCard
    }
}

/// 会改变 Game 状态的主动选项
pub trait ActionEnum: Debug + Display + Clone + PartialEq {
    /// 操作的对象类型，不一定要实现 Game trait
    type Game;

    /// visitor，调用具体动作
    fn apply(&self, game: &mut Self::Game, rng: &mut impl Rng) -> Result<()>;

    /// 尝试转变为 BaseAction 以获取基础行动类型
    fn as_base_action(&self) -> Option<crate::game::BaseAction> {
        None
    }
}

/// 游戏状态类型需要实现的 trait，不包括初始化
///
/// 对事件的处理由 Game 自身完成；训练值公式与人头分配提供默认实现，
/// 剧本按需 override（钩子方法均有默认值，见方案 v2 的契约纪律）。
pub trait Game: Clone + TrainingValueSource {
    /// 人头类型
    type Person: Person;
    /// 动作类型
    type Action: ActionEnum<Game = Self>;

    /// 当前回合
    fn turn(&self) -> i32;
    /// 最大回合数 getter
    fn max_turn(&self) -> i32;
    /// 规则主种子；未注入时返回 `None`
    ///
    /// 引擎的**局面流**与**事件流**都按 `(master, turn)` 每回合派生（见
    /// 基座入口 `init_rule_streams`）；剧本自己的机制随机也从这里取基点派生，或直接
    /// 复用规则层：**决策流只喂 `Trainer`**，局面/事件随机绝不与决策抽签共用一条流。
    fn rule_master(&self) -> Option<u64>;
    /// 注入规则主种子，并按当前回合派生出规则流
    ///
    /// 注入点：整局入口（`Runner`）与搜索分支（`FlatSearchGame::fork_for_rollout`）。
    /// 未注入就推进会**报错**，不静默回退单流。
    fn set_rule_master(&mut self, master: u64);
    /// 当前阶段位置（剧本自定的数字标识）
    ///
    /// 阶段**只表示位置**，不承载中间状态（吃哪碗面、选了哪个地区在局面字段里）；
    /// 剧本内部用强类型枚举，对外投影成本类型。引擎只把它透传给前端，不做分支。
    fn stage(&self) -> StageId;
    /// 下一阶段。如果已经结束，返回false
    fn next(&mut self) -> bool;
    /// 模拟当前Stage
    fn run_stage<T: Trainer<Self>>(&mut self, trainer: &T, rng: &mut StdRng) -> Result<()>;
    /// provided: 模拟到游戏结束（含育成结束钩子）
    fn run_full_game<T: Trainer<Self>>(&mut self, trainer: &T, rng: &mut StdRng) -> Result<()> {
        self.run_stage(trainer, rng)?;
        while self.next() {
            self.run_stage(trainer, rng)?;
        }
        // 触发育成结束奖励
        self.on_simulation_end(trainer, rng)?;
        Ok(())
    }
    /// 育成结束时的处理（如最终奖励）；默认空，由具体剧本覆盖
    fn on_simulation_end<T: Trainer<Self>>(&mut self, _trainer: &T, _rng: &mut StdRng) -> Result<()> {
        Ok(())
    }
    /// 获取当前可能的可控行动
    fn list_actions(&self) -> Result<Vec<Self::Action>>;
    /// 生成当前回合的事件
    fn generate_events(&self, rng: &mut impl Rng) -> Vec<EventData>;
    /// 应用事件效果，一些特殊事件需要用到rng和Result
    fn apply_event(&mut self, event: &EventData, choice: usize, rng: &mut impl Rng) -> Result<()>;
    /// 执行事件，如果有选项，交给 Trainer 去决定
    ///
    /// 两条流分工：`player_select = true` 且多选项时用**决策流** `decision` 调 Trainer 决策；
    /// 事件结果一律用**事件流** `event_rng` 结算。合并成一条会让"选得多/少"位移事件结果，
    /// 也会让同一回合各分支的随机性互相污染。
    fn run_event<T: Trainer<Self>>(
        &mut self,
        event: &EventData,
        trainer: &T,
        decision: &mut StdRng,
        event_rng: &mut EventRng,
    ) -> Result<()> {
        if event.player_select && event.choices.len() > 1 {
            let selection = trainer.select_event_choice(self, event, &event.choices, decision)?;
            if selection >= event.choices.len() {
                return Err(anyhow!(
                    "事件选项索引超出范围: selection={}, choices_len={}, event#{} {}",
                    selection,
                    event.choices.len(),
                    event.id,
                    event.name
                ));
            }
            diag!("【事件】#{} {} → 选项 {}", event.id, event.name, selection + 1);
            self.apply_event(event, selection, event_rng)
        } else {
            diag!("【事件】#{} {}", event.id, event.name);
            self.apply_event(event, 0, event_rng)
        }
    }
    /// provided: 列出本回合触发的事件（随机 / 固定回合触发）
    fn list_turn_events(&self, events: &[EventData]) -> Vec<EventData> {
        events
            .iter()
            .filter_map(|e| match &e.trigger {
                TriggerType::Random { .. } => Some(e.clone()),
                TriggerType::Code => None,
                TriggerType::Fixed { turns } => {
                    if turns.contains(&self.turn()) {
                        Some(e.clone())
                    } else {
                        None
                    }
                }
            })
            .collect()
    }
    /// provided: 执行指定动作
    ///
    /// 传进来的 `rng` 应当是**策略流**（动作结算随机），不是决策流：本方法只负责把动作
    /// 落到局面上，取哪条流由调用方（各剧本的 `run_stage`）决定。
    fn apply_action(&mut self, action: &Self::Action, rng: &mut impl Rng) -> Result<()> {
        action.apply(self, rng)
    }
    /// persons getter
    fn persons(&self) -> &[Self::Person];
    /// persons mut
    fn persons_mut(&mut self) -> &mut [Self::Person];
    /// 初始化人头
    fn init_persons(&mut self) -> Result<()>;
    /// 已经初始化的人头是否能出现在训练（如记者）
    fn person_is_available(&self, person_index: usize) -> bool {
        match self.persons()[person_index].person_type() {
            PersonType::ScenarioCard => self.turn() >= 2,
            PersonType::Reporter => self.turn() >= 13,
            _ => true,
        }
    }
    /// distribution getter
    fn distribution(&self) -> &Vec<Vec<i32>>;
    /// distribution mut
    fn distribution_mut(&mut self) -> &mut Vec<Vec<i32>>;
    /// absent_rate_drop getter
    fn absent_rate_drop(&self) -> i32;
    /// 计算得意率，同时修改卡片计算状态所以要 mut
    ///
    /// 不传 `Result`：函数体内无 fail 路径（人头下标落在**卡组范围**内时走计算返回 f32，
    /// 其余（理事长 / 追加人头 / 越界）返回 0.0）；与带防御性 Err 的 calc 系列形成分工。
    fn deyilv(&mut self, person_index: i32) -> f32;
    /// 团队卡是否可以闪彩，不考虑多个团卡的情况
    fn has_group_buff(&self) -> bool;
    /// 重置分布和叹号（保留各训练位容量）
    fn reset_distribution(&mut self) {
        let distribution = self.distribution_mut();
        distribution.resize_with(5, Vec::new);
        for train in distribution {
            train.clear();
        }
        for p in self.persons_mut() {
            p.set_hint(false);
        }
    }
    /// 人头「不在」权重（先判定不出现用，不含得意率）
    ///
    /// 支援卡基础 50、友人 / 团队卡基础 100（均可被 `absent_rate_drop` 降低）；
    /// 记者 / 理事长固定 200；NPC 必定出现（返回 0）。
    fn absent_weight(&self, person_index: usize) -> i32 {
        match self.persons()[person_index].person_type() {
            PersonType::Card => 50 - self.absent_rate_drop(),
            PersonType::Yayoi | PersonType::Reporter => 200,
            PersonType::ScenarioCard | PersonType::OtherFriend | PersonType::TeamCard => 100 - self.absent_rate_drop(),
            PersonType::Npc => 0,
        }
    }
    /// 记录本回合判定为「不在」的人头（供剧本后续机制计算）；默认空实现
    fn record_absent_person(&mut self, _person_index: i32) {}
    /// 追加分配一个在 persons 里已经存在的人头，-1 为不在
    ///
    /// 第一步先判「不在」（分母为 5 个训练位基础权重之和，不含得意率）；
    /// 第二步按训练位权重（含得意率）随机分配位置，约束：不多于 5 人、
    /// 同训练位无重复人头、每个训练位至多一个友人。
    fn distribute_person(&mut self, person_index: i32, allow_absent: bool, rng: &mut impl Rng) -> Result<i32> {
        // 防御：下标由调用方给，负数 / 越界一律报错（不当作「不在」静默吞掉）
        let index = usize::try_from(person_index).map_err(|_| anyhow!("人头下标非法: {person_index}"))?;
        ensure!(
            index < self.persons().len(),
            "人头下标越界: {person_index}（人手 {} 个）",
            self.persons().len()
        );
        ensure!(
            self.distribution().len() >= 5,
            "训练位分布只有 {} 个槽（应为 5）",
            self.distribution().len()
        );
        let train_type = self.persons()[index].train_type() as usize;
        let is_friend = self.persons()[index].is_friend();
        let absent_rate = if allow_absent { self.absent_weight(index) } else { 0 };
        if absent_rate > 0 && rng.random_bool(absent_rate as f64 / (500 + absent_rate) as f64) {
            self.record_absent_person(person_index);
            return Ok(-1);
        }
        // 已判定出现，按训练位权重（含得意率）随机分配
        let mut weights = [100i32; 5];
        if train_type <= 4 {
            weights[train_type] += self.deyilv(person_index) as i32;
        }
        // 只从**可行槽**采样：已满 5 人 / 已有本人 / 同槽已有友人 的槽权重置 0。
        // 每人恒定消费 1 个字（不再“接受即停”也不重抽），消费量与占位无关——
        // 这正是公共随机数配对的前提；也不会因为“手气差”让有空位的人头凭空消失。
        // 先按固定权重映射一次（不受板影响，跨分支同一个字给出同一个「意向槽」），
        // 意向槽恰好不可行时才用**同一个字**回退到可行集映射。这样既保持
        // 「锁位不挤走其他人头的落位」，也不会因为手气差让有空位的人头消失。
        // 可行表只在回退分支构造：常规路径只检查一个槽，省掉逐槽扫描。
        let d = self.distribution();
        let blocked = |train: usize| {
            let row = &d[train];
            row.len() >= 5
                || row.contains(&person_index)
                || (is_friend
                    && row.iter().any(|index| {
                        usize::try_from(*index)
                            .ok()
                            .and_then(|i| self.persons().get(i))
                            .is_some_and(|person| person.is_friend())
                    }))
        };
        let word = rng.next_u64();
        let intended = bucket_of(word, &weights).unwrap_or(0);
        let chosen = resolve_training_slot(word, intended, || weights, blocked);
        match chosen {
            Some(train) => {
                self.distribution_mut()[train].push(person_index);
                Ok(train as i32)
            }
            None => Ok(-1),
        }
    }
    /// 重新分配所有人头（按人头类型顺序）
    fn distribute_all(&mut self, rng: &mut impl Rng) -> Result<()> {
        const SEQUENCE: [PersonType; 6] = [
            PersonType::Yayoi,
            PersonType::Reporter,
            PersonType::ScenarioCard,
            PersonType::TeamCard,
            PersonType::Card,
            PersonType::Npc,
        ];
        self.reset_distribution();
        for ty in SEQUENCE {
            for i in 0..self.persons().len() {
                if self.persons()[i].person_type() == ty && self.person_is_available(i) {
                    // NPC 必定出现：跳过不在判定（absent_weight 对 Npc 返回 0 双保险）
                    let allow_absent = self.persons()[i].person_type() != PersonType::Npc;
                    self.distribute_person(i as i32, allow_absent, rng)?;
                }
            }
        }
        Ok(())
    }
    /// 分配 Hint（基础公式：基础发生率 × 卡面 `hint_prob_increase` 加算）
    ///
    /// 基础公式**不包含剧本修正**：剧本要改发生率算法（如温泉的源泉加成）时，整体覆写本方法、
    /// 在自身实现里维护实际公式，不要让默认实现去猜系数。
    ///
    /// 注意同一个卡的不同分身会同时触发 Hint；红点**发生次数**（`hint_count_bonus`）与
    /// **红点等级**（`hint_level`）是另外两套机制，不在这里处理。
    fn distribute_hint(&mut self, rng: &mut impl Rng) -> Result<()> {
        let base_hint_rate = Data::get()?.consts.base_hint_rate / 100.0;
        // 人头下标 ≠ 卡组下标：按索引遍历，循环内按 card_id 直查卡组，避免临时 Vec 分配与借用冲突
        for i in 0..self.persons().len() {
            if self.persons()[i].person_type() == PersonType::Card {
                let bonus = self.persons()[i]
                    .card_id()
                    .and_then(|cid| self.deck().iter().find(|card| card.card_id == cid))
                    .map_or(0, |card| card.card_value().hint_prob_increase);
                // 防御：发生率必须落在 [0, 1]（剧本改基础率 / 词条越界时不让抽签 panic）
                let hint_prob = (base_hint_rate * ((100 + bonus) as f64 / 100.0)).clamp(0.0, 1.0);
                let hint = rng.random_bool(hint_prob);
                self.persons_mut()[i].set_hint(hint);
            }
        }
        Ok(())
    }
    /// provided: 指定人头出现在训练中的位置
    fn at_trains(&self, person_index: i32) -> Vec<bool> {
        self.distribution()
            .iter()
            .map(|train| train.contains(&person_index))
            .collect()
    }
    /// provided: 指定人头如果在指定位置是否会闪彩（train 0-4 速耐力根智）
    ///
    /// 非默认实现需要依赖于一部分剧本 Buff，所以要在 Game 里判断。
    fn is_shining_at(&self, person_index: usize, train: usize) -> bool {
        // 防御：帧内分布可能带越界下标（记者 / NPC 未建人头），不存在即不闪彩
        let Some(person) = self.persons().get(person_index) else {
            return false;
        };
        match person.person_type() {
            PersonType::Card => person.train_type() == train as i32 && person.friendship() >= 80,
            PersonType::TeamCard => self.has_group_buff(),
            // 默认实现中其他卡不能闪彩
            _ => false,
        }
    }
    /// provided: 指定训练的彩圈个数
    fn shining_count(&self, train: usize) -> usize {
        // 防御：distribution 未初始化时返回 0
        self.distribution()
            .get(train)
            .map(|d| {
                d.iter()
                    .filter(|index| **index >= 0) // 过滤掉分身（负数）和空位（-1）
                    .filter(|index| self.is_shining_at(**index as usize, train))
                    .count()
            })
            .unwrap_or(0)
    }
    /// 设施等级 getter（1 基；上限由各剧本基础值表的等级行数决定，可多于 5 级）
    fn train_level(&self, train: usize) -> usize;
    /// uma getter
    fn uma(&self) -> &Uma;
    /// uma mut getter
    fn uma_mut(&mut self) -> &mut Uma;
    /// deck getter
    fn deck(&self) -> &Vec<SupportCard>;
    /// provided: 按人头类型找第一个匹配的人头下标（理事长 / 记者这类非卡人头）
    ///
    /// 人头位置由各自的 `init_persons` 决定（基础局是「卡片人头在前、理事长随后」，
    /// 剧本还可能追加自己的友人），**不要按固定下标取**：卡数一变下标就漂。
    /// 找不到返回 `None`，调用方自行决定降级（不归属 / 跳过该事件）。
    fn person_index_of_type(&self, ty: PersonType) -> Option<usize> {
        self.persons().iter().position(|p| p.person_type() == ty)
    }

    /// provided: 按支援卡 `card_id` 找该卡人头在 `persons` 里的下标
    ///
    /// 非卡人头只在尾部追加、下标随卡数与追加顺序浮动，故非卡定位与跨容器引用
    /// 一律按 `card_id` 反查（卡片前缀的按序直取见布局契约，属热路径用法）。
    fn person_index_of_card(&self, card_id: u32) -> Option<usize> {
        self.persons().iter().position(|p| p.card_id() == Some(card_id))
    }

    /// provided: 人头下标 → 卡组下标（冷路径通用反查）
    ///
    /// 布局契约下卡片人头占据 `persons` 前缀、可按下标 O(1) 直取（热路径用法）；
    /// 本方法供冷路径与防御性访问：无卡人头（理事长 / 记者 / NPC）返回 `None`。
    /// 前置条件「`deck` 内 `card_id` 唯一」由构造期保证：`BaseGame::new` 按 `card_id`
    /// 判重并拒绝重复卡组，故这里不会出现「重复卡静默命中第一张」。
    fn deck_index_of(&self, person_index: usize) -> Option<usize> {
        let cid = self.persons().get(person_index)?.card_id()?;
        self.deck().iter().position(|card| card.card_id == cid)
    }
    /// provided: 统计一个训练位上吃人数加成的人头数（按类型排除理事长与记者）
    ///
    /// 分身不新建人头而是再放占位，因此**按占位逐个计数，不去重**。
    /// 负数（「不出现」哨兵）与越界下标一律不计。
    fn count_training_persons(&self, train: usize) -> usize {
        let Some(dist) = self.distribution().get(train) else {
            return 0;
        };
        let persons = self.persons();
        dist.iter()
            .filter(|&&p| p >= 0)
            .filter_map(|&p| persons.get(p as usize))
            .filter(|p| !matches!(p.person_type(), PersonType::Yayoi | PersonType::Reporter))
            .count()
    }
    /// 计算来自支援卡的训练 buff（可 override）
    fn calc_training_buff(&self, train: usize) -> Result<CardTrainingEffect> {
        self.default_calc_training_buff(train)
    }

    /// calc_training_buff 的默认实现（供 override 后回 call）
    fn default_calc_training_buff(&self, train: usize) -> Result<CardTrainingEffect> {
        let mut ret = CardTrainingEffect::default();
        if train >= 5 {
            return Err(anyhow!("训练类型错误: {train}"));
        }
        // 防御：distribution 未初始化时返回空 buff
        let train_dist = self.distribution().get(train);
        if let Some(indices) = train_dist {
            for index in indices {
                // 负数为分身占位或空位
                if *index < 0 {
                    continue;
                }
                let person_index = *index as usize;
                // 布局契约：卡片人头占 persons 前缀，热路径按下标 O(1) 直取卡组
                // （反查是冷路径用法）；前缀之外（理事长 / 记者 / 剧本追加 / NPC）
                // 不贡献任何卡加成
                if person_index >= self.deck().len() {
                    continue;
                }
                let card = &self.deck()[person_index];
                let mut effect = card.calc_training_effect(self, train as i32);
                // 闪彩判定用人头下标，不能用卡组下标；未闪彩时彩圈与「智力回体」（词条 31）
                // 都不该生效——否则同训位有别的智卡闪彩时，未满羁绊那张的回体会被错算进来
                if !self.is_shining_at(person_index, train) {
                    effect.youqing = 0.0;
                    effect.wiz_vital_bonus = 0;
                }
                ret = ret.add(&effect);
            }
        }
        Ok(ret)
    }

    /// 计算训练属性（可 override）
    fn calc_training_value(&self, buffs: &CardTrainingEffect, train: usize) -> Result<ActionValue> {
        self.default_calc_training_value(buffs, train)
    }
    /// provided: 计算训练属性（训练值公式）
    ///
    /// 训练与等级都按基础值表实际长度取值：表外训练点名拒绝、等级超出表行数沿用末行
    /// （新剧本可有多于 5 级的训练，如演出等级）。
    fn default_calc_training_value(&self, buffs: &CardTrainingEffect, train: usize) -> Result<ActionValue> {
        let table = self.training_basic_table();
        let rows = table
            .get(train)
            .ok_or_else(|| anyhow!("训练类型错误: {train}（表内训练数 {}）", table.len()))?;
        ensure!(!rows.is_empty(), "训练 {train} 的基础值表没有等级行");
        // 1 基等级转 0 基行号，按表实际行数夹取
        let train_level = self.train_level(train).clamp(1, rows.len()) - 1;
        // 人数（含 NPC 与分身占位，排除理事长和记者）
        let person_count = self.count_training_persons(train);
        let uma = self.uma();
        let [speed, stamina, power, guts, wisdom] = uma.five_status_bonus;
        let status_bonus_mult = [speed, stamina, power, guts, wisdom, 0].map(|bonus| 1.0 + 0.01 * bonus as f32);
        Ok(training_value_from_row(
            &rows[train_level],
            buffs,
            train,
            uma.motivation,
            person_count,
            &status_bonus_mult,
        ))
    }

    /// 粗略拟合的训练失败率，二次函数 A*(x0-x)^2+B*(x0-x)
    ///
    /// 阈值按常量表实际长度取值：表外训练点名拒绝、等级超出表行数沿用末级阈值
    /// （新剧本可有多于 5 级的训练，常量表仍为 5 级）。
    fn calc_training_failure_rate(&self, buffs: &CardTrainingEffect, train: usize) -> Result<f32> {
        let thresholds = &Data::get()?.consts.training_vital_threshold;
        let row = thresholds
            .get(train)
            .ok_or_else(|| anyhow!("训练类型错误: {train}（阈值表内训练数 {}）", thresholds.len()))?;
        ensure!(!row.is_empty(), "训练 {train} 的失败率阈值表为空");
        // 1 基等级转 0 基，按阈值表实际长度夹取
        let level = self.train_level(train).clamp(1, row.len()) - 1;
        let x0 = row[level];
        let vital = self.uma().vital as f32;
        // 失败率修正
        let bias = if self.uma().flags.good_trainer {
            -2.0
        } else if self.uma().flags.bad_trainer {
            2.0
        } else {
            0.0
        };
        let mut f = base_training_failure_rate(vital, x0);
        // 如果有不擅长练习，失败率可能达到100%
        f = (f * (100.0 - buffs.fail_rate_drop) / 100.0 + bias).clamp(0.0, 100.0);
        Ok(f)
    }

    /// 计算终局可归因评分分量（默认委托 `self.uma().score_parts()`）
    fn score_parts(&self) -> Result<crate::game::ScoreParts> {
        self.uma().score_parts()
    }

    /// 计算终局官方总分（默认等于 [`Self::score_parts`] 七分量之和）
    fn calc_score(&self) -> Result<i32> {
        Ok(self.score_parts()?.total())
    }
}

/// 支援卡效果计算的契约侧实现（与 `Game` 同模块，避免 `support_card` 反向依赖契约；见 ADR-0008）。
impl SupportCard {
    /// 计算支援卡当前 buff（基础面板 + 已触发的 unique_effect 词条）
    ///
    /// 每次从面板与当前羁绊/训练位重新计算，不读写 `effect` 缓存：
    /// 训练预览、结算与灵感判定各自按调用时的羁绊取值。
    pub fn calc_training_effect<G: Game>(&self, game: &G, train: i32) -> CardTrainingEffect {
        let mut ret = self.calc_threshold_effect(game.deck());
        if self.data.unique_effect_type == 13 && game.shining_count(train as usize) > 0 {
            let param = &self.data.unique_effect_param;
            ret.add_effect_line(param[1], param[2]);
        }
        ret
    }
}

/// 决策侧契约：训练员在动作与事件选项间选择
pub trait Trainer<G: Game> {
    /// 选择动作
    fn select_action(&self, game: &G, actions: &[<G as Game>::Action], rng: &mut StdRng) -> Result<usize>;
    /// 选择事件选项（旧接口，保留向后兼容）
    fn select_choice(&self, game: &G, choices: &[Vec<EventChoice>], rng: &mut StdRng) -> Result<usize>;
    /// 选择事件选项（携带完整 EventData 的新接口；默认回退 select_choice）
    fn select_event_choice(
        &self,
        game: &G,
        _event: &EventData,
        choices: &[Vec<EventChoice>],
        rng: &mut StdRng,
    ) -> Result<usize> {
        self.select_choice(game, choices, rng)
    }
}

/// 数值权重加权采样（返回桶下标），零堆分配
///
/// 与 `rand` [`WeightedIndex`](rand_distr::weighted::WeightedIndex) 抽样序列**逐位一致**
/// （整数与浮点权重同构共用）：走同一条 `Uniform::new(0, total).sample(rng)`（rng 消费
/// 相同），桶归属用线性前缀和替代 `partition_point`（取首个累积权重 > 采样值的下标，
/// 与 rand 的 `cumulative_weights.partition_point(|w| w <= chosen)` 同语义，末桶兜底）。
///
/// 公共原语：剧本仓的分布 / 分层抽签可直接复用（权重和非法时经 `Uniform` 报错）。
/// 与 `WeightedIndex` 的差异仅在性能面：不构造累积数组、零堆分配，适合分布 /
/// 事件抽取等 rollout 热路径；等价性由单测同种子逐次比对守门。
pub fn sample_bucket<X>(weights: &[X], rng: &mut impl Rng) -> Result<usize>
where
    X: SampleUniform + Sum + PartialOrd + AddAssign + Default + Copy,
{
    let total = weights.iter().copied().sum::<X>();
    let chosen = Uniform::new(X::default(), total)?.sample(rng);
    let mut acc = X::default();
    for (i, &w) in weights.iter().enumerate() {
        acc += w;
        if chosen < acc {
            return Ok(i);
        }
    }
    Ok(weights.len().saturating_sub(1)) // 兜底：整数下 chosen < total 恒成立；浮点舍入可能贴到 total
}

#[cfg(test)]
mod tests {
    use rand::{RngCore, SeedableRng};
    use rand_distr::weighted::WeightedIndex;

    use super::*;

    #[test]
    fn training_slot_preserves_intent_and_reuses_word_on_fallback() {
        let weights = || [100, 200, 100, 100, 100];
        let word = 1u64 << 63;
        let intended = 2;
        assert_eq!(bucket_of(word, &weights()), Some(intended));
        assert_eq!(
            resolve_training_slot(word, intended, || panic!("意向槽可用，不应构造回退权重"), |_| false),
            Some(intended)
        );
        assert_eq!(
            resolve_training_slot(word, intended, weights, |train| train == 2),
            Some(1)
        );
        assert_eq!(resolve_training_slot(word, intended, weights, |_| true), None);
    }

    #[test]
    fn training_value_from_row_applies_all_multipliers_and_vital_rules() {
        let row = [7, 0, -1, 0, 0, 3, -11];
        let buffs = CardTrainingEffect {
            youqing: 25.0,
            ganjing: 20,
            xunlian: 20,
            bonus: [2; 6],
            wiz_vital_bonus: 4,
            vital_cost_drop: 25.0,
            ..Default::default()
        };
        let growth = [1.1, 1.0, 1.0, 1.0, 1.0, 1.0];
        let speed = training_value_from_row(&row, &buffs, 0, 4, 2, &growth);
        assert_eq!(speed.status_pt, [18, 0, 0, 0, 0, 9]);
        assert_eq!(speed.vital, -8);
        let wisdom = training_value_from_row(&row, &buffs, 4, 4, 2, &growth);
        assert_eq!(wisdom.status_pt, speed.status_pt);
        assert_eq!(wisdom.vital, -5);
    }

    /// 零分配分桶采样与 rand 整数 `WeightedIndex` 逐位等价
    ///
    /// 覆盖 5 个权重位的典型组合与 3 位（休息分档）切片形态，同种子喂给新旧两条
    /// 采样路径各 5 万次，输出必须逐次一致——守住「替换后模拟数值逐位不变」这个前提。
    #[test]
    fn test_sample_bucket_matches_weighted_index() -> Result<()> {
        let cases: [&[i32]; 8] = [
            &[100, 100, 100, 100, 100], // 无得意率加权（train_type > 4 或 deyilv=0）
            &[100, 150, 100, 100, 100], // 得意率 +50，加权位 1
            &[250, 100, 100, 100, 100], // 得意率 +150，加权位 0（首位）
            &[100, 100, 100, 100, 350], // 加权位 4（末桶）
            &[100, 100, 30, 100, 100],  // 低权重位 2（<100）
            &[140, 100, 100, 60, 100],  // 双位异常权重（防御性覆盖）
            &[18, 57, 25],              // 休息分档（rest_probs 形状，3 位切片）
            &[90, 10],                  // 极不均衡两桶
        ];
        for (ci, weights) in cases.iter().enumerate() {
            let mut rng_new = StdRng::seed_from_u64(42);
            let mut rng_old = rng_new.clone();
            let dist = WeightedIndex::new(weights.iter().copied()).unwrap();
            let mut matched = 0usize;
            for _ in 0..50_000 {
                let new_bucket = sample_bucket(weights, &mut rng_new)?;
                let old_bucket = dist.sample(&mut rng_old);
                matched += usize::from(new_bucket == old_bucket);
            }
            assert!(
                matched == 50_000,
                "case {ci}: {weights:?} 5 万次采样逐位一致 ({matched}/50000)"
            );
            println!("case {ci}: {weights:?} 采样逐位一致 (50000/50000)");
        }
        Ok(())
    }

    /// 零分配浮点分桶采样与 rand 浮点 `WeightedIndex` 逐位等价
    ///
    /// 覆盖事件分布（4 位 f64）等典型权重，同种子新旧两条路径各 5 万次逐次一致。
    #[test]
    fn test_sample_bucket_f64_matches_weighted_index() -> Result<()> {
        let cases: [&[f64]; 5] = [
            &[0.4, 0.3, 0.2, 0.1], // 事件分布典型形态（和为 1）
            &[0.25, 0.25, 0.25, 0.25],
            &[0.7, 0.1, 0.1, 0.1], // 首桶占优
            &[0.1, 0.1, 0.1, 0.7], // 末桶占优（浮点舍入敏感位）
            &[0.5, 0.5, 0.0],      // 零权重桶
        ];
        for (ci, weights) in cases.iter().enumerate() {
            let mut rng_new = StdRng::seed_from_u64(42);
            let mut rng_old = rng_new.clone();
            let dist = WeightedIndex::new(weights.iter().copied()).unwrap();
            let mut matched = 0usize;
            for _ in 0..50_000 {
                let new_bucket = sample_bucket(weights, &mut rng_new)?;
                let old_bucket = dist.sample(&mut rng_old);
                matched += usize::from(new_bucket == old_bucket);
            }
            assert!(
                matched == 50_000,
                "case {ci}: {weights:?} 5 万次浮点采样逐位一致 ({matched}/50000)"
            );
            println!("case {ci}: {weights:?} 浮点采样逐位一致 (50000/50000)");
        }
        Ok(())
    }

    /// 最小 Game 桩：只喂训练值公式要的字段（表 / 等级 / 马娘），其余全空
    ///
    /// 用于验证默认公式「按表实际长度取行」的等级泛化行为（>5 级表）。
    #[derive(Clone)]
    struct LevelGame {
        table: TrainingBasicTable,
        level: usize,
        uma: Uma,
        persons: Vec<LevelPerson>,
        distribution: Vec<Vec<i32>>,
        deck: Vec<SupportCard>,
    }

    /// 桩用人头（默认 NPC，可按需配置类型 / 训练位 / card_id）
    #[derive(Debug, Clone, PartialEq)]
    struct LevelPerson {
        person_type: PersonType,
        person_index: i32,
        train_type: i32,
        friendship: i32,
        hint: bool,
        card_id: Option<u32>,
    }

    impl Default for LevelPerson {
        fn default() -> Self {
            Self {
                person_type: PersonType::Npc,
                person_index: 0,
                train_type: -1,
                friendship: 0,
                hint: false,
                card_id: None,
            }
        }
    }

    impl LevelPerson {
        fn new(person_type: PersonType, person_index: i32, train_type: i32, card_id: Option<u32>) -> Self {
            Self {
                person_type,
                person_index,
                train_type,
                friendship: 0,
                hint: false,
                card_id,
            }
        }
    }

    impl Person for LevelPerson {
        fn person_type(&self) -> PersonType {
            self.person_type
        }
        fn person_index(&self) -> i32 {
            self.person_index
        }
        fn train_type(&self) -> i32 {
            self.train_type
        }
        fn friendship(&self) -> i32 {
            self.friendship
        }
        fn hint(&self) -> bool {
            self.hint
        }
        fn set_hint(&mut self, hint: bool) {
            self.hint = hint;
        }
        fn set_friendship(&mut self, friendship: i32) {
            self.friendship = friendship;
        }
        fn card_id(&self) -> Option<u32> {
            self.card_id
        }
    }

    /// 桩用空动作
    #[derive(Debug, Clone, PartialEq)]
    struct LevelAction;

    impl Display for LevelAction {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "stub")
        }
    }

    impl ActionEnum for LevelAction {
        type Game = LevelGame;
        fn apply(&self, _game: &mut LevelGame, _rng: &mut impl Rng) -> Result<()> {
            Ok(())
        }
    }

    impl TrainingValueSource for LevelGame {
        fn training_basic_table(&self) -> &TrainingBasicTable {
            &self.table
        }
    }

    impl Game for LevelGame {
        type Person = LevelPerson;
        type Action = LevelAction;

        fn turn(&self) -> i32 {
            0
        }
        fn max_turn(&self) -> i32 {
            78
        }
        fn rule_master(&self) -> Option<u64> {
            None
        }
        fn set_rule_master(&mut self, _master: u64) {}
        fn stage(&self) -> StageId {
            StageId::new(0)
        }
        fn next(&mut self) -> bool {
            false
        }
        fn run_stage<T: Trainer<Self>>(&mut self, _trainer: &T, _rng: &mut StdRng) -> Result<()> {
            Ok(())
        }
        fn list_actions(&self) -> Result<Vec<LevelAction>> {
            Ok(vec![])
        }
        fn generate_events(&self, _rng: &mut impl Rng) -> Vec<EventData> {
            vec![]
        }
        fn apply_event(&mut self, _event: &EventData, _choice: usize, _rng: &mut impl Rng) -> Result<()> {
            Ok(())
        }
        fn persons(&self) -> &[LevelPerson] {
            &self.persons
        }
        fn persons_mut(&mut self) -> &mut [LevelPerson] {
            &mut self.persons
        }
        fn init_persons(&mut self) -> Result<()> {
            Ok(())
        }
        fn distribution(&self) -> &Vec<Vec<i32>> {
            &self.distribution
        }
        fn distribution_mut(&mut self) -> &mut Vec<Vec<i32>> {
            &mut self.distribution
        }
        fn absent_rate_drop(&self) -> i32 {
            0
        }
        fn deyilv(&mut self, _person_index: i32) -> f32 {
            0.0
        }
        fn has_group_buff(&self) -> bool {
            false
        }
        fn train_level(&self, _train: usize) -> usize {
            self.level
        }
        fn uma(&self) -> &Uma {
            &self.uma
        }
        fn uma_mut(&mut self) -> &mut Uma {
            &mut self.uma
        }
        fn deck(&self) -> &Vec<SupportCard> {
            &self.deck
        }
    }

    /// 构造等级桩（表为单训练 6 级，逐级体力消耗 -10..-60 便于区分选行）
    fn level_game(level: usize) -> LevelGame {
        let rows: Vec<[i32; 7]> = (0..6).map(|i| [10 + i, 0, 0, 0, 0, 0, -10 * (i + 1)]).collect();
        LevelGame {
            table: vec![rows],
            level,
            uma: Uma::default(),
            persons: Vec::new(),
            distribution: Vec::new(),
            deck: Vec::new(),
        }
    }

    /// 层1：训练值默认公式按表实际行数取行——6 级表可取第 6 级，越表沿用末行，表外训练报错
    #[test]
    fn test_default_calc_training_value_by_table_len() -> Result<()> {
        let buffs = CardTrainingEffect::default();
        // 等级 3 → 第 3 行（vital -30）
        let game = level_game(3);
        assert_eq!(
            game.default_calc_training_value(&buffs, 0)?.vital,
            -30,
            "等级 3 取第 3 行"
        );
        // 等级 6（超出旧口径 1..5）→ 末行（vital -60）
        let game = level_game(6);
        assert_eq!(
            game.default_calc_training_value(&buffs, 0)?.vital,
            -60,
            "6 级表取第 6 行"
        );
        // 等级 9（超出表行数）→ 沿用末行，不越界
        let game = level_game(9);
        assert_eq!(
            game.default_calc_training_value(&buffs, 0)?.vital,
            -60,
            "越表等级沿用末行"
        );
        // 表外训练点名拒绝（旧实现先取等级会 panic，此处必须走 Err）
        let game = level_game(1);
        let err = game
            .default_calc_training_value(&buffs, 1)
            .err()
            .map(|e| format!("{e:#}"))
            .unwrap_or_default();
        assert!(err.contains("训练类型错误"), "表外训练应报错: {err}");
        Ok(())
    }

    /// 层1：失败率默认公式的阈值按常量表实际长度取——等级越表沿用末级阈值，表外训练报错
    #[test]
    fn test_calc_training_failure_rate_by_table_len() -> Result<()> {
        use umaai_core::testing::data_root;
        Data::init(data_root()?)?;
        let buffs = CardTrainingEffect::default();
        // 智（train 4）阈值表 5 级；体力 20 落在全部阈值之下，失败率随阈值单调
        let rate = |level: usize| -> Result<f32> {
            let mut game = level_game(level);
            game.uma.vital = 20;
            game.calc_training_failure_rate(&buffs, 4)
        };
        assert_eq!(rate(5)?, rate(6)?, "等级 6 越表沿用末级阈值");
        assert_eq!(rate(5)?, rate(9)?, "等级 9 越表沿用末级阈值");
        assert_ne!(rate(4)?, rate(5)?, "末级与上一级阈值应有区分（夹取不是瞎猜）");
        // 表外训练点名拒绝（旧实现会 panic，此处必须走 Err）
        let mut game = level_game(1);
        game.uma.vital = 20;
        let err = game
            .calc_training_failure_rate(&buffs, 5)
            .err()
            .map(|e| format!("{e:#}"))
            .unwrap_or_default();
        assert!(err.contains("训练类型错误"), "表外训练应报错: {err}");
        Ok(())
    }

    /// 覆写 `Game::score_parts` 的最小桩：用于验证 `Game::calc_score` 走 trait 钩子而非写死 `uma.calc_score`
    #[derive(Clone)]
    struct CustomScoreGame {
        inner: LevelGame,
        pt_bonus: i32,
    }

    #[derive(Debug, Clone, PartialEq)]
    struct CustomScoreAction;

    impl Display for CustomScoreAction {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "custom_stub")
        }
    }

    impl ActionEnum for CustomScoreAction {
        type Game = CustomScoreGame;
        fn apply(&self, _game: &mut CustomScoreGame, _rng: &mut impl Rng) -> Result<()> {
            Ok(())
        }
    }

    impl TrainingValueSource for CustomScoreGame {
        fn training_basic_table(&self) -> &TrainingBasicTable {
            self.inner.training_basic_table()
        }
    }

    impl Game for CustomScoreGame {
        type Person = LevelPerson;
        type Action = CustomScoreAction;

        fn turn(&self) -> i32 {
            self.inner.turn()
        }
        fn max_turn(&self) -> i32 {
            self.inner.max_turn()
        }
        fn rule_master(&self) -> Option<u64> {
            self.inner.rule_master()
        }
        fn set_rule_master(&mut self, master: u64) {
            self.inner.set_rule_master(master);
        }
        fn stage(&self) -> StageId {
            self.inner.stage()
        }
        fn next(&mut self) -> bool {
            self.inner.next()
        }
        fn run_stage<T: Trainer<Self>>(&mut self, _trainer: &T, _rng: &mut StdRng) -> Result<()> {
            Ok(())
        }
        fn list_actions(&self) -> Result<Vec<CustomScoreAction>> {
            Ok(vec![])
        }
        fn generate_events(&self, rng: &mut impl Rng) -> Vec<EventData> {
            self.inner.generate_events(rng)
        }
        fn apply_event(&mut self, event: &EventData, choice: usize, rng: &mut impl Rng) -> Result<()> {
            self.inner.apply_event(event, choice, rng)
        }
        fn persons(&self) -> &[LevelPerson] {
            self.inner.persons()
        }
        fn persons_mut(&mut self) -> &mut [LevelPerson] {
            self.inner.persons_mut()
        }
        fn init_persons(&mut self) -> Result<()> {
            self.inner.init_persons()
        }
        fn distribution(&self) -> &Vec<Vec<i32>> {
            self.inner.distribution()
        }
        fn distribution_mut(&mut self) -> &mut Vec<Vec<i32>> {
            self.inner.distribution_mut()
        }
        fn absent_rate_drop(&self) -> i32 {
            self.inner.absent_rate_drop()
        }
        fn deyilv(&mut self, person_index: i32) -> f32 {
            self.inner.deyilv(person_index)
        }
        fn has_group_buff(&self) -> bool {
            self.inner.has_group_buff()
        }
        fn train_level(&self, train: usize) -> usize {
            self.inner.train_level(train)
        }
        fn uma(&self) -> &Uma {
            self.inner.uma()
        }
        fn uma_mut(&mut self) -> &mut Uma {
            self.inner.uma_mut()
        }
        fn deck(&self) -> &Vec<SupportCard> {
            self.inner.deck()
        }
        fn score_parts(&self) -> Result<crate::game::ScoreParts> {
            let mut parts = self.inner.uma().score_parts()?;
            parts.pt += self.pt_bonus;
            Ok(parts)
        }
    }

    /// 层1：`Game::score_parts` 与 `Game::calc_score` 默认委托 `uma`，覆写 `score_parts` 后 `calc_score` 随之变化
    #[test]
    fn test_game_score_parts_and_calc_score_hook() -> Result<()> {
        use umaai_core::testing::data_root;
        Data::init(data_root()?)?;
        let mut game = level_game(1);
        game.uma.five_status = [800, 600, 700, 500, 650];
        game.uma.skill_pt = 400;
        game.uma.skill_score = 320;

        let default_parts = game.score_parts()?;
        let default_score = game.calc_score()?;
        assert_eq!(default_parts, game.uma().score_parts()?);
        assert_eq!(default_score, game.uma().calc_score()?);

        let custom = CustomScoreGame { inner: game, pt_bonus: 500 };
        let custom_parts = custom.score_parts()?;
        assert_eq!(custom_parts.pt, default_parts.pt + 500);
        assert_eq!(custom.calc_score()?, default_score + 500);
        assert_ne!(custom.calc_score()?, custom.uma().calc_score()?);
        Ok(())
    }

    /// 构造分布测试用桩：5 个训练槽，指定卡组与人头列表
    fn dist_game(deck: Vec<SupportCard>, persons: Vec<LevelPerson>) -> LevelGame {
        let mut game = level_game(1);
        game.distribution = vec![Vec::new(); 5];
        game.deck = deck;
        game.persons = persons;
        game
    }

    /// 参考实现（原 `Vec<(u32, i32)>` 语义）：用于逐位核对 `distribute_hint` 的零 RNG 漂移
    fn reference_distribute_hint(game: &mut LevelGame, rng: &mut impl Rng) -> Result<()> {
        let base_hint_rate = Data::get()?.consts.base_hint_rate / 100.0;
        let hint_probs: Vec<(u32, i32)> = game
            .deck()
            .iter()
            .map(|card| (card.card_id, card.card_value().hint_prob_increase))
            .collect();
        for person in game.persons_mut() {
            if person.person_type() == PersonType::Card {
                let bonus = person
                    .card_id()
                    .and_then(|cid| hint_probs.iter().find(|(id, _)| *id == cid))
                    .map_or(0, |(_, bonus)| *bonus);
                let hint_prob = (base_hint_rate * ((100 + bonus) as f64 / 100.0)).clamp(0.0, 1.0);
                person.set_hint(rng.random_bool(hint_prob));
            }
        }
        Ok(())
    }

    /// 验证 `Game::distribute_all` 按固定人头类型顺序分发、NPC 必出现，且与逐类型分发 RNG 消费完全一致
    #[test]
    fn test_distribute_all_order_and_determinism() -> Result<()> {
        use umaai_core::testing::data_root;
        Data::init(data_root()?)?;

        let standard_ids = [302424, 302464, 302484, 302564, 302574, 302644];
        let deck: Vec<SupportCard> = standard_ids
            .iter()
            .map(|&id| SupportCard::new(id))
            .collect::<Result<_>>()?;

        // 故意打乱 persons 中各 PersonType 顺序，验证分发严格按 SEQUENCE 类型顺序执行
        let mut persons = vec![
            LevelPerson::new(PersonType::Npc, 0, -1, None),
            LevelPerson::new(PersonType::Card, 1, 0, Some(deck[0].card_id)),
            LevelPerson::new(PersonType::TeamCard, 2, 5, None),
            LevelPerson::new(PersonType::ScenarioCard, 3, 5, None),
            LevelPerson::new(PersonType::Reporter, 4, -1, None),
            LevelPerson::new(PersonType::Yayoi, 5, -1, None),
            LevelPerson::new(PersonType::Card, 6, 1, Some(deck[1].card_id)),
        ];
        // 预设旧 hint，确认 distribute_all 先 reset_distribution 清空
        persons[1].set_hint(true);

        for seed in 42..62u64 {
            let mut game_actual = dist_game(deck.clone(), persons.clone());
            game_actual.distribution[0].push(99);
            let mut game_ref = game_actual.clone();

            let mut rng_actual = StdRng::seed_from_u64(seed);
            let mut rng_ref = StdRng::seed_from_u64(seed);

            game_actual.distribute_all(&mut rng_actual)?;

            // 按原 Vec 顺序手动调用 distribute_person 作为对照
            game_ref.reset_distribution();
            for ty in [
                PersonType::Yayoi,
                PersonType::Reporter,
                PersonType::ScenarioCard,
                PersonType::TeamCard,
                PersonType::Card,
                PersonType::Npc,
            ] {
                for i in 0..game_ref.persons().len() {
                    if game_ref.persons()[i].person_type() == ty && game_ref.person_is_available(i) {
                        let allow_absent = game_ref.persons()[i].person_type() != PersonType::Npc;
                        game_ref.distribute_person(i as i32, allow_absent, &mut rng_ref)?;
                    }
                }
            }

            assert_eq!(
                game_actual.distribution(),
                game_ref.distribution(),
                "seed={seed}: distribute_all 分布必须逐位一致"
            );
            assert_eq!(
                rng_actual.next_u64(),
                rng_ref.next_u64(),
                "seed={seed}: distribute_all RNG 状态必须零漂移"
            );
            assert!(!game_actual.persons()[1].hint(), "reset_distribution 应清空旧 hint");
            let npc_placed = game_actual.distribution().iter().any(|slot| slot.contains(&0));
            assert!(npc_placed, "seed={seed}: NPC 必须出现在某个训练槽中");
            assert!(
                !game_actual.distribution().iter().any(|slot| slot.contains(&99)),
                "reset_distribution 应清空旧分布"
            );
        }
        Ok(())
    }

    /// 验证 `Game::distribute_hint` 在标准卡组、空卡组与超 6 张卡组下与原实现逐位等价且零 RNG 漂移
    #[test]
    fn test_distribute_hint_standard_empty_and_large_deck() -> Result<()> {
        use umaai_core::testing::data_root;
        Data::init(data_root()?)?;

        let standard_ids = [302424, 302464, 302484, 302564, 302574, 302644];
        let standard_deck: Vec<SupportCard> = standard_ids
            .iter()
            .map(|&id| SupportCard::new(id))
            .collect::<Result<_>>()?;

        // 1. 标准 6 卡组：含非 Card 人头、重复 card_id、缺失 card_id
        let mut standard_persons: Vec<LevelPerson> = standard_deck
            .iter()
            .enumerate()
            .map(|(i, c)| LevelPerson::new(PersonType::Card, i as i32, c.card_type, Some(c.card_id)))
            .collect();
        standard_persons.push(LevelPerson::new(
            PersonType::Card,
            6,
            standard_deck[0].card_type,
            Some(standard_deck[0].card_id),
        ));
        standard_persons.push(LevelPerson::new(PersonType::Card, 7, 0, None));
        let mut yayoi = LevelPerson::new(PersonType::Yayoi, 8, -1, None);
        yayoi.set_hint(true);
        standard_persons.push(yayoi);
        let mut npc = LevelPerson::new(PersonType::Npc, 9, -1, None);
        npc.set_hint(false);
        standard_persons.push(npc);

        // 2. 空卡组：所有 Card 人头按 bonus=0 抽签，不 panic
        let empty_deck: Vec<SupportCard> = Vec::new();
        let empty_persons = vec![
            LevelPerson::new(PersonType::Card, 0, 0, Some(30242)),
            LevelPerson::new(PersonType::Card, 1, 1, None),
            LevelPerson::new(PersonType::Yayoi, 2, -1, None),
        ];

        // 3. 超 6 张卡组（8 张卡）：验证索引 >= 6 的支援卡也能直查匹配到 hint_prob_increase
        let mut large_deck = standard_deck.clone();
        let existing: std::collections::HashSet<u32> = large_deck.iter().map(|c| c.card_id).collect();
        let mut extra_ids: Vec<u32> = Data::get()?
            .card
            .iter()
            .filter_map(|(cid_str, data)| {
                let cid = cid_str.parse::<u32>().ok()?;
                (!existing.contains(&cid) && data.card_value[4].hint_prob_increase > 0).then_some(cid)
            })
            .collect();
        extra_ids.sort_unstable();
        assert!(extra_ids.len() >= 2, "测试数据应至少包含 2 张带 hint 加成的额外支援卡");
        for &cid in &extra_ids[..2] {
            large_deck.push(SupportCard::new(cid * 10 + 4)?);
        }
        assert!(large_deck.len() > 6, "超 6 卡组长度应大于 6");
        let large_persons: Vec<LevelPerson> = large_deck
            .iter()
            .enumerate()
            .map(|(i, c)| LevelPerson::new(PersonType::Card, i as i32, c.card_type, Some(c.card_id)))
            .collect();

        let cases = [
            ("standard_6", standard_deck, standard_persons),
            ("empty_0", empty_deck, empty_persons),
            ("large_8", large_deck, large_persons),
        ];

        for (label, deck, persons) in cases {
            for seed in 100..130u64 {
                let mut game_actual = dist_game(deck.clone(), persons.clone());
                let mut game_ref = game_actual.clone();
                let mut rng_actual = StdRng::seed_from_u64(seed);
                let mut rng_ref = StdRng::seed_from_u64(seed);

                game_actual.distribute_hint(&mut rng_actual)?;
                reference_distribute_hint(&mut game_ref, &mut rng_ref)?;

                let hints_actual: Vec<bool> = game_actual.persons().iter().map(|p| p.hint()).collect();
                let hints_ref: Vec<bool> = game_ref.persons().iter().map(|p| p.hint()).collect();
                assert_eq!(
                    hints_actual, hints_ref,
                    "case={label} seed={seed}: distribute_hint 结果必须逐位一致"
                );
                assert_eq!(
                    rng_actual.next_u64(),
                    rng_ref.next_u64(),
                    "case={label} seed={seed}: distribute_hint RNG 状态必须零漂移"
                );
                // 非 Card 人头的 hint 必须保持原值不被改写
                for (orig, after) in persons.iter().zip(game_actual.persons().iter()) {
                    if orig.person_type() != PersonType::Card {
                        assert_eq!(
                            after.hint(),
                            orig.hint(),
                            "case={label} seed={seed}: 非 Card 人头 hint 不应被修改"
                        );
                    }
                }
            }
        }
        Ok(())
    }
}
