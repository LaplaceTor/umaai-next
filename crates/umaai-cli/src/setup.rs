//! 无剧本基础局的装配辅助
//!
//! 选择器口径只此一处：`scenario = "basic"` + `trainer = "random"`；具体剧本由剧本仓
//! 自带 bin 装配。工具件（跑批 / 探针）与下游共用本模块，保证看到的局面同源。

use anyhow::{Result, bail};
use umaai::Config;
use umasim::game::base::basic::BasicGame;
use umasim::trainer::RandomTrainer;

/// 数据根的默认值（相对当前目录；发布形态的定位留打包阶段定）
pub const DEFAULT_DATA_ROOT: &str = "gamedata";

/// 覆盖层所在目录：约定为当前目录（覆盖层与默认层同名，靠目录区分角色）
pub const CONFIG_DIR: &str = ".";

/// 本 crate 认识的无剧本基础局选择器
const BASIC_SCENARIO: &str = "basic";
/// 本 crate 认识的契约参考训练员选择器
const RANDOM_TRAINER: &str = "random";

/// 按 `sim.scenario` 装配一局（本 crate 只认无剧本基础局）
pub fn build_game(cfg: &Config) -> Result<BasicGame> {
    match cfg.sim.scenario.as_str() {
        BASIC_SCENARIO => BasicGame::newgame(cfg.sim.uma, &cfg.sim.cards, cfg.inherit(), cfg.race_grades()?),
        other => bail!("未知剧本 \"{other}\"（本 crate 只认 {BASIC_SCENARIO}；具体剧本由剧本仓自带的 bin 装配）"),
    }
}

/// 按 `sim.trainer` 装配训练员（本 crate 只认契约参考实现）
pub fn build_trainer(cfg: &Config) -> Result<RandomTrainer> {
    match cfg.sim.trainer.as_str() {
        RANDOM_TRAINER => Ok(RandomTrainer),
        other => bail!("未知训练员 \"{other}\"（本 crate 只认 {RANDOM_TRAINER}）"),
    }
}
