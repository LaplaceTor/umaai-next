//! 轻量待执行事件包装（`QueuedEvent`）
//!
//! rollout 热路径上的绝大多数事件（比赛、红点、加练、友人/理事长/记者点击、普通出行、
//! 支援卡/马娘随机事件）均直接借用全局只读静态模板或纯值载荷，避免克隆 `EventData`
//! （`name: String` + 两层 `Vec<EventChoice>`）；仅协议帧还原与剧本自定义动态事件
//! 回退至 [`QueuedEvent::Owned`]。

use std::borrow::Cow;
use std::sync::Arc;

use umaai_core::Data;
use umaai_core::gamedata::{ActionValue, ChoiceResult, EventChoice, EventData};

use crate::game::SupportCard;

/// 红点事件固定 ID（与 [`crate::game::hint_attr_event`] / [`crate::game::hint_skill_event`] 一致）
pub const HINT_EVENT_ID: u32 = 101;

/// 待执行事件（零深拷贝入队，结算期原地应用）
#[derive(Debug, Clone, PartialEq)]
pub enum QueuedEvent {
    /// 直接借用全局只读静态事件，可选覆写归属人头下标
    Static {
        /// 全局静态事件模板
        event: &'static EventData,
        /// 归属人头下标覆盖（`None` 时沿用模板自带 `person_index`）
        person_index: Option<i32>,
    },
    /// 比赛奖励事件（借用静态模板，结算期对五维 / PT / 额外属性按 `floor` 缩放）
    ScaledRace {
        /// 比赛系统事件模板
        event: &'static EventData,
        /// 赛后总倍率
        scale: f64,
        /// 技能点单独倍率（`1.0` 表示不变）
        pt_rate: f64,
    },
    /// 记者点击事件（借用静态模板，结算期为指定训练位写 `+2`）
    ReporterClick {
        /// `reporter_click` 系统事件模板
        event: &'static EventData,
        /// 本回合训练下标（0–4）
        train: usize,
        /// 记者人头下标
        person_index: Option<i32>,
    },
    /// 加练事件（借用静态模板，结算期为指定训练位写 `+5`）
    ExtraTrain {
        /// `extra_train` 系统事件模板
        event: &'static EventData,
        /// 本回合训练下标（0–4）
        train: usize,
        /// 理事长人头下标
        person_index: Option<i32>,
    },
    /// 红点属性事件（纯值载荷，零堆分配）
    HintAttr {
        /// 人头训练轴（0–4）
        train: usize,
        /// 归属人头下标
        person_index: usize,
        /// 对应卡组槽位（仅诊断 / 物化名称用）
        card_slot: Option<usize>,
    },
    /// 红点技能事件（纯值载荷，零堆分配）
    HintSkill {
        /// 红点等级
        hint_level: i32,
        /// 归属人头下标
        person_index: usize,
        /// 对应卡组槽位（仅诊断 / 物化名称用）
        card_slot: Option<usize>,
    },
    /// 共享只读事件（供剧本自有 `Arc<EventData>` 零深拷贝入队，可选覆写归属人头）
    Shared {
        /// 共享只读事件模板
        event: Arc<EventData>,
        /// 归属人头下标覆盖
        person_index: Option<i32>,
    },
    /// 通用自有事件回退（协议帧 `story` / 剧本动态构造事件）
    Owned(EventData),
}

impl Default for QueuedEvent {
    fn default() -> Self {
        Self::Owned(EventData::default())
    }
}

impl From<EventData> for QueuedEvent {
    #[inline]
    fn from(event: EventData) -> Self {
        Self::Owned(event)
    }
}

impl From<&'static EventData> for QueuedEvent {
    #[inline]
    fn from(event: &'static EventData) -> Self {
        Self::Static {
            event,
            person_index: None,
        }
    }
}

impl QueuedEvent {
    /// 从全局静态事件构造（不覆写人头归属）
    #[inline]
    pub const fn from_static(event: &'static EventData) -> Self {
        Self::Static {
            event,
            person_index: None,
        }
    }

    /// 从全局静态事件构造并指定归属人头下标
    #[inline]
    pub const fn from_static_with_person(event: &'static EventData, person_index: Option<i32>) -> Self {
        Self::Static { event, person_index }
    }

    /// 从共享 `Arc<EventData>` 构造并指定归属人头下标（零深拷贝）
    #[inline]
    pub fn from_shared(event: Arc<EventData>, person_index: Option<i32>) -> Self {
        Self::Shared { event, person_index }
    }

    /// 事件 ID
    #[inline]
    pub fn id(&self) -> u32 {
        match self {
            Self::Static { event, .. }
            | Self::ScaledRace { event, .. }
            | Self::ReporterClick { event, .. }
            | Self::ExtraTrain { event, .. } => event.id,
            Self::HintAttr { .. } | Self::HintSkill { .. } => HINT_EVENT_ID,
            Self::Shared { event, .. } => event.id,
            Self::Owned(event) => event.id,
        }
    }

    /// 事件归属人头下标（显式覆写优先）
    #[inline]
    pub fn person_index(&self) -> Option<i32> {
        match self {
            Self::Static { event, person_index } => (*person_index).or(event.person_index),
            Self::ScaledRace { event, .. } => event.person_index,
            Self::ReporterClick {
                event, person_index, ..
            }
            | Self::ExtraTrain {
                event, person_index, ..
            } => (*person_index).or(event.person_index),
            Self::HintAttr { person_index, .. } | Self::HintSkill { person_index, .. } => Some(*person_index as i32),
            Self::Shared { event, person_index } => (*person_index).or(event.person_index),
            Self::Owned(event) => event.person_index,
        }
    }

    /// 是否允许玩家选择选项
    #[inline]
    pub fn player_select(&self) -> bool {
        match self {
            Self::Static { event, .. }
            | Self::ScaledRace { event, .. }
            | Self::ReporterClick { event, .. }
            | Self::ExtraTrain { event, .. } => event.player_select,
            Self::HintAttr { .. } | Self::HintSkill { .. } => false,
            Self::Shared { event, .. } => event.player_select,
            Self::Owned(event) => event.player_select,
        }
    }

    /// 选项组数量
    #[inline]
    pub fn choices_len(&self) -> usize {
        match self {
            Self::Static { event, .. }
            | Self::ScaledRace { event, .. }
            | Self::ReporterClick { event, .. }
            | Self::ExtraTrain { event, .. } => event.choices.len(),
            Self::HintAttr { .. } | Self::HintSkill { .. } => 1,
            Self::Shared { event, .. } => event.choices.len(),
            Self::Owned(event) => event.choices.len(),
        }
    }

    /// 静态事件或自有事件的只读引用（`Static` / `Shared` 无覆写 / `Owned` 零分配；其余返回 `None`）
    #[inline]
    pub fn as_event_data(&self) -> Option<&EventData> {
        match self {
            Self::Static {
                event,
                person_index: None,
            } => Some(event),
            Self::Shared {
                event,
                person_index: None,
            } => Some(event.as_ref()),
            Self::Owned(event) => Some(event),
            _ => None,
        }
    }

    /// 取底层完整事件模板引用（`Static` / `Shared` / `Owned` 零分配，供多选决策直读 `id` / `choices`）
    #[inline]
    pub fn template_event(&self) -> Option<&EventData> {
        match self {
            Self::Static { event, .. } => Some(event),
            Self::Shared { event, .. } => Some(event.as_ref()),
            Self::Owned(event) => Some(event),
            _ => None,
        }
    }

    /// 物化为完整 [`EventData`]（冷路径：玩家多选决策、协议会话、诊断日志与单元测试）
    pub fn materialize(&self, deck: &[SupportCard]) -> Cow<'_, EventData> {
        match self {
            Self::Static {
                event,
                person_index: None,
            } => Cow::Borrowed(event),
            Self::Static {
                event,
                person_index: Some(idx),
            } => {
                let mut owned = (*event).clone();
                owned.person_index = Some(*idx);
                Cow::Owned(owned)
            }
            Self::ScaledRace { event, scale, pt_rate } => {
                let mut owned = (*event).clone();
                owned.map_status(|x| (f64::from(x) * *scale).floor() as i32);
                if *pt_rate != 1.0
                    && let Some(first) = owned.choices.first_mut().and_then(|g| g.first_mut())
                {
                    first.value.status_pt[5] = (f64::from(first.value.status_pt[5]) * *pt_rate).floor() as i32;
                }
                Cow::Owned(owned)
            }
            Self::ReporterClick {
                event,
                train,
                person_index,
            } => {
                let mut owned = (*event).clone();
                if *train < 5
                    && let Some(first) = owned.choices.first_mut().and_then(|g| g.first_mut())
                {
                    first.value.status_pt[*train] = 2;
                }
                if person_index.is_some() {
                    owned.person_index = *person_index;
                }
                Cow::Owned(owned)
            }
            Self::ExtraTrain {
                event,
                train,
                person_index,
            } => {
                let mut owned = (*event).clone();
                if *train < 5
                    && let Some(first) = owned.choices.first_mut().and_then(|g| g.first_mut())
                {
                    first.value.status_pt[*train] = 5;
                }
                if person_index.is_some() {
                    owned.person_index = *person_index;
                }
                Cow::Owned(owned)
            }
            Self::HintAttr {
                train,
                person_index,
                card_slot,
            } => {
                let mut owned = Data::try_get()
                    .and_then(|d| {
                        let status_pt = *d.consts.hint_event_value.get(*train)?;
                        let train_name = d.consts.train_name(*train);
                        let value = ActionValue {
                            status_pt,
                            friendship: 5,
                            ..Default::default()
                        };
                        Some(EventData {
                            id: HINT_EVENT_ID,
                            name: format!("Hint - {train_name}属性"),
                            person_index: Some(*person_index as i32),
                            choices: vec![vec![EventChoice::from_action_value(&value, ChoiceResult::Normal)]],
                            ..Default::default()
                        })
                    })
                    .unwrap_or_default();
                if let Some(idx) = card_slot
                    && let Some(card) = deck.get(*idx)
                {
                    owned.name = format!("{} - {}", owned.name, card.short_name());
                }
                Cow::Owned(owned)
            }
            Self::HintSkill {
                hint_level,
                person_index,
                card_slot,
            } => {
                let mut owned = crate::game::hint_skill_event(*hint_level, *person_index);
                if let Some(idx) = card_slot
                    && let Some(card) = deck.get(*idx)
                {
                    owned.name = format!("{} - {}", owned.name, card.short_name());
                }
                Cow::Owned(owned)
            }
            Self::Shared {
                event,
                person_index: None,
            } => Cow::Borrowed(event.as_ref()),
            Self::Shared {
                event,
                person_index: Some(idx),
            } => {
                let mut owned = (**event).clone();
                owned.person_index = Some(*idx);
                Cow::Owned(owned)
            }
            Self::Owned(event) => Cow::Borrowed(event),
        }
    }
}
