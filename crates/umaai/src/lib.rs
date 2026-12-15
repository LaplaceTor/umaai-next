//! # umaai（引擎层）
//!
//! 职责：`Runner` 主循环 · 协议解析（单场景直连）· `Config` · 决策编排
//! （无终端 / IO 重依赖）。把内部状态变化翻译成事件回调给 `Frontend`，**自己绝不打印**。
//!
//! 签名（目标形态）：`Runner::run(cfg, frontend, data) -> Result<Summary>`。
//!
//! 架构与依赖边界见 `ARCHITECTURE.md`。
#![warn(missing_docs)]

pub mod config;
pub mod decision;
pub mod frontend;
pub mod protocol;
pub mod runner;
pub mod summary;

pub use config::Config;
pub use decision::{Candidate, DecisionRecord, DecisionSource};
pub use frontend::{ErrorEvent, ErrorKind, Frontend, GameStart, RunStart, StageCtx, UmaStatus};
pub use protocol::{
    BaseParams, BasePersonStatus, BaseStatus, ChannelNote, FinalScoreFrame, FrameKind, FrameNote, FrameOutcome,
    RawFrame, ReplaySource, StoryStatus, parse_base_status, parse_final_score, plugin_dir,
};
#[cfg(feature = "file-channel")]
pub use protocol::{FileChannel, FrameSource, resolve_live_root};
pub use runner::Runner;
pub use summary::Summary;
