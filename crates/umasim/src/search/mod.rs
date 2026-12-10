//! 搜索框架（计算层）
//!
//! 搜索排序只用**单轴**评分（口径见 [`FlatSearchGame::search_score`]）；不参与排序的
//! 终局观测量走 [`terminal`]。内核 [`FlatSearch`] 不认识任何剧本，一次 rollout 怎么跑
//! 由调用方以闭包注入。
//!
//! 纪律：剧本经 [`FlatSearchGame`] 接入，接入新剧本不应改动本模块任何一行。

pub mod config;
pub mod flat_search;
pub mod objective;
mod par;
pub mod result;
pub mod searchable;
pub mod terminal;
pub mod turn_trace;

pub use par::supported as parallel_supported;

/// 当前构建是否编入审计对照臂（UCB / SH 分配）
///
/// 生产构建只含 Race 与均匀分配；选择未编入的方案会在构造期明确报错，不静默退回。
#[must_use]
pub const fn audit_arms_supported() -> bool {
    cfg!(feature = "audit-arms")
}

pub use config::{SearchConfig, SearchScheme};
pub use flat_search::{
    FlatSearch, RaceFinish, RaceFirstRound, RacePrimed, SearchProbe, ShRanking, ShRoundView, race_paired_diff,
    race_z_threshold,
};
pub use objective::{Objective, RiskConfig, RiskContext, RiskGate, RiskPick};
pub use result::{ActionResult, OrderedRollouts, ScoreEntry, SearchOutput};
pub use searchable::FlatSearchGame;
pub use terminal::{NamedMetricRef, NoTerminal, NoTerminalStats, RolloutOutcome, TerminalRecord, TerminalStats};
pub use turn_trace::TurnTraceBase;
pub use umaai_core::stats::Moments;
