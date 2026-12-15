//! 一局终局汇总（`Runner::run` 的返回与 `Frontend::on_run_end` 的入参）
//!
//! 纯值协议：由 `runner` 构造、`frontend` 回调消费，两个模块都只依赖本模块。

use serde::{Deserialize, Serialize};

/// 一局终局汇总
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    /// 终局评分（`Uma::calc_score`）
    pub score: i32,
    /// 终局 PT（含 Hint 折算，评分口径）
    pub pt: i32,
    /// 终局剩余技能点（不折算 Hint）
    pub skill_pt: i32,
    /// 终局总 Hint 等级
    pub total_hints: i32,
    /// 评分档次名（查静态数据的分界表）
    pub rank: String,
    /// 终局五维
    pub five_status: [i32; 5],
    /// 终局回合（0 基）
    pub turn: i32,
    /// 走过的阶段数
    pub stages: usize,
    /// 捕获到的决策数
    pub decisions: usize,
}
