//! 基础动作类型（`BaseAction`）：契约侧的分类枚举与稳定标识
//!
//! 类型放在契约侧叶子模块（`ActionEnum::as_base_action` 的返回类型），`do_*` 与 `apply_to_base`
//! 对 [`BaseGame`](super::base::BaseGame) 的变换在 `game/base/action.rs`；路径经 `game` 与
//! `game::base` re-export 保持。

use std::fmt::Display;

use serde::{Deserialize, Serialize};

/// 基础动作枚举（剧本动作的公共子集）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BaseAction {
    /// 训练
    Train(i32),
    /// 比赛
    Race,
    /// 休息
    Sleep,
    /// 友人出行
    FriendOuting,
    /// 普通出行
    NormalOuting,
    /// 治病
    Clinic,
}

impl Display for BaseAction {
    /// 稳定标识（不读静态数据；人读文案由呈现层映射）
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BaseAction::Train(x) => write!(f, "Train({x})"),
            BaseAction::Race => write!(f, "Race"),
            BaseAction::Sleep => write!(f, "Sleep"),
            BaseAction::FriendOuting => write!(f, "FriendOuting"),
            BaseAction::NormalOuting => write!(f, "NormalOuting"),
            BaseAction::Clinic => write!(f, "Clinic"),
        }
    }
}
