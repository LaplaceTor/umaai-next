//! 在线输出 JSON 行（10 字段信封）
//!
//! 决策行固定 10 字段：`type / turn / scenario / decision_kind / action_index / score /
//! candidate_scores / candidate_descriptions / candidate_n / scenario_extra`。本层只产
//! [`serde_json::Value`]，不打印、不落盘；`scenario_extra` 由宿主填充，引擎不解释。
//!
//! 其余行（握手 / 跳帧 / 单帧错误 / 内部矛盾 / 终局）是同一信封的变体。

use serde_json::{Value, json};

/// 决策行（`type = "decision"`）
///
/// 候选分数与描述逐项对齐；无评分的候选分数记 `null`，手写档由宿主把 `score` /
/// `candidate_n` 归零。
#[derive(Debug, Clone)]
pub struct DecisionEnvelope<'a> {
    /// 回合（0 基）
    pub turn: i32,
    /// 剧本名
    pub scenario: &'a str,
    /// 决策类别（机器可读键，取值由剧本约定）
    pub decision_kind: &'a str,
    /// 中选候选下标
    pub action_index: usize,
    /// 中选候选分数（无搜索分为 0）
    pub score: f64,
    /// 各候选分数（无评分为 `None`）
    pub candidate_scores: &'a [Option<f64>],
    /// 各候选描述（与 `candidate_scores` 对齐）
    pub candidate_descriptions: &'a [String],
    /// 中选候选的搜索样本数（手写档为 0）
    pub candidate_n: i64,
    /// 剧本专属附加字段
    pub scenario_extra: Value,
}

impl DecisionEnvelope<'_> {
    /// 序列化为 10 字段 JSON 对象
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "type": "decision",
            "turn": self.turn,
            "scenario": self.scenario,
            "decision_kind": self.decision_kind,
            "action_index": self.action_index,
            "score": self.score,
            "candidate_scores": self.candidate_scores,
            "candidate_descriptions": self.candidate_descriptions,
            "candidate_n": self.candidate_n,
            "scenario_extra": self.scenario_extra,
        })
    }
}

/// 启动握手行（`--json` 模式的第一行，表示已开始接收帧）
#[must_use]
pub fn connected_payload(scenario: &str) -> Value {
    json!({
        "type": "info",
        "event": "connected",
        "scenario": scenario,
    })
}

/// 跳帧行（重复帧 / 结算中间态 / 无待选事件）
#[must_use]
pub fn skipped_payload(turn: i32, scenario: &str, story_id: Option<i32>, reason: &str) -> Value {
    json!({
        "type": "info",
        "event": "frame_skipped",
        "turn": turn,
        "scenario": scenario,
        "story_id": story_id,
        "reason": reason,
    })
}

/// 内部矛盾行：要求决策却没有决策记录（退化为 info，不 panic）
#[must_use]
pub fn decision_missing_payload(turn: i32, scenario: &str) -> Value {
    json!({
        "type": "info",
        "event": "decision_missing",
        "turn": turn,
        "scenario": scenario,
    })
}

/// 单帧错误行（真机档不终止循环，是否继续由宿主决定）
#[must_use]
pub fn error_payload(scenario: &str, message: &str) -> Value {
    json!({
        "type": "error",
        "scenario": scenario,
        "message": message,
    })
}

/// 终局行（`type = "final"`）
#[must_use]
pub fn final_payload(
    turn: i32,
    scenario: &str,
    accepted: bool,
    score: Option<i32>,
    rank: Option<&str>,
    reason: Option<&str>,
) -> Value {
    json!({
        "type": "final",
        "turn": turn,
        "scenario": scenario,
        "accepted": accepted,
        "score": score,
        "rank": rank,
        "reason": reason,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 决策行固定 10 字段，值与切片逐项对齐
    #[test]
    fn decision_envelope_has_ten_fields() {
        let scores = [Some(1.5), None];
        let descriptions = ["a".to_string(), "b".to_string()];
        let envelope = DecisionEnvelope {
            turn: 32,
            scenario: "matsuri",
            decision_kind: "train",
            action_index: 0,
            score: 1.5,
            candidate_scores: &scores,
            candidate_descriptions: &descriptions,
            candidate_n: 16,
            scenario_extra: json!({"score_source": "search"}),
        };
        let value = envelope.to_json();
        let object = value.as_object().expect("对象");
        assert_eq!(object.len(), 10, "固定 10 字段");
        assert_eq!(value["type"], json!("decision"));
        assert_eq!(value["turn"], json!(32));
        assert_eq!(value["scenario"], json!("matsuri"));
        assert_eq!(value["decision_kind"], json!("train"));
        assert_eq!(value["action_index"], json!(0));
        assert_eq!(value["score"], json!(1.5));
        assert_eq!(value["candidate_scores"], json!([1.5, null]));
        assert_eq!(value["candidate_descriptions"], json!(["a", "b"]));
        assert_eq!(value["candidate_n"], json!(16));
        assert_eq!(value["scenario_extra"]["score_source"], json!("search"));
    }

    /// 握手 / 错误行的剧本名由宿主注入
    #[test]
    fn payloads_carry_injected_scenario() {
        assert_eq!(connected_payload("onsen")["scenario"], json!("onsen"));
        let err = error_payload("onsen", "坏了");
        assert_eq!(err["type"], json!("error"));
        assert_eq!(err["scenario"], json!("onsen"));
        assert_eq!(err["message"], json!("坏了"));
    }
}
