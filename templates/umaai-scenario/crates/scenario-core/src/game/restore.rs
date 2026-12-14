//! 帧还原（模板只接通用段）
//!
//! 在线帧 `thisTurn.json` → 局面。通用段（回合 / 五维 / 体力 / 卡组 / 羁绊 / 状态位）
//! 由引擎 [`BaseStatus::to_base_game`] 负责；**剧本专属还原归剧本**：阶段投影
//! （`playing_state` / `source`）、检查点、友人 / 赛事进度等必须在真实剧本里补。
//! 模板用 [`Stage::Train`] 占位：它只表示「停在训练决策点」，不解释回合状态机。
//!
//! 复制模板到剧本仓后，把本文件替换为剧本自己的还原层（完整参考见骏大祭剧本仓的
//! `game/restore.rs`：帧人头 → 剧本人头、时段 → 阶段、检查点与赛程进度）。

use std::sync::Arc;

use anyhow::Result;
use umaai::{BaseParams, BaseStatus, FrameNote, FrameOutcome};
use umasim::game::Game;

use super::{ScenarioGame, Stage};
use crate::data::ScenarioData;

impl ScenarioGame {
    /// 从一帧 `thisTurn.json` 还原局面（**模板只还原通用段**）
    ///
    /// `params` 是协议不发、由宿主注入的量（继承额外属性 / 比赛等级表 / 剧本友人）；
    /// `data` 是剧本自持资产。要求宿主已初始化引擎静态数据（`umaai_core::Data::init`）。
    ///
    /// 返回的 `notes` 是引擎的非致命告警（事件数值不完整导致该事件被跳过），
    /// 调用方应记录或上报，不能当作无异常静默丢弃。
    ///
    /// # 真实剧本要补的部分
    ///
    /// - 阶段：按 `status.playing_state` / `source` 投影到自己的阶段机（模板固定 `Train`）；
    /// - 人头：非卡人头（理事长 / 记者 / 剧本角色）的字段与位置；
    /// - 剧本专属状态：检查点、赛程进度、友人段数等。
    pub fn from_frame(
        status: &BaseStatus,
        params: &BaseParams,
        data: Arc<ScenarioData>,
    ) -> Result<(Self, Vec<FrameNote>)> {
        let FrameOutcome { game: base, notes } = status.to_base_game(params)?;
        let mut game = Self {
            base,
            persons: Vec::new(),
            stage: Stage::Train,
            strategy: None,
            data,
        };
        game.init_persons()?;
        Ok((game, notes))
    }
}
