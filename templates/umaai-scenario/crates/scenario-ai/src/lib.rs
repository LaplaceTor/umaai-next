//! # 剧本在线决策核心（`scenario-ai`）
//!
//! 本模板把在线侧的引擎零件接成最小可运行示例：
//! - `decide_frame`：帧 → 局面还原 → 样例训练员决策 → 决策信封的闭环；
//! - `protocol::output`：决策行 10 字段信封、握手 / 跳帧 / 终局行；
//! - `protocol::final_score`：终局帧解析与终局行；
//! - `umasim::luck`：零漂移运气追踪与 P90 重开快照。
//!
//! 帧循环归宿主（`scenario-cli` 给终端示例；Web / Android 自建循环），本 crate 不持有帧通道、
//! 不打印输出。

use std::sync::Arc;

use anyhow::Result;
use rand::SeedableRng;
use rand::rngs::StdRng;
use scenario_core::{ScenarioConfig, ScenarioData, ScenarioGame, ScenarioTrainer};
use serde_json::{Value, json};
use umaai::protocol::{BaseParams, DecisionEnvelope, final_payload, parse_base_status, parse_final_score};
use umasim::game::{Game, Trainer};
use umasim::luck::{DecisionInput, DecisionSurface, LuckTracker, P90Config};
use umasim::search::FlatSearchGame;

/// 信封里的剧本键（模板值；复制后改成自己的剧本名）
pub const SCENARIO_KEY: &str = "scenario";

/// 决策行示例：候选与评分由剧本训练员 / 搜索给出，这里用固定值演示信封形状
#[must_use]
pub fn decision_example(turn: i32) -> Value {
    let scores = [Some(1200.0), None];
    let descriptions = ["训练".to_string(), "休息".to_string()];
    DecisionEnvelope {
        turn,
        scenario: SCENARIO_KEY,
        decision_kind: "train",
        action_index: 0,
        score: 1200.0,
        candidate_scores: &scores,
        candidate_descriptions: &descriptions,
        candidate_n: 16,
        scenario_extra: json!({"note": "template"}),
    }
    .to_json()
}

/// 运气 / P90 快照示例：每个主训练回合调用一次 `observe_decision`
pub fn luck_snapshot_example(total_turns: i32) -> Result<Value> {
    let mut tracker = LuckTracker::new(P90Config::default(), total_turns)?;
    let input = DecisionInput {
        turn: 0,
        surface: DecisionSurface::Train,
        hand_official_score: 1200.0,
        best_official_score: 1260.0,
        rollout_stdev: 90.0,
        career_failed_rate: 0.0,
        hard_quit_triggered: false,
    };
    let snapshot = tracker.observe_decision(input)?;
    Ok(json!({
        "p90_prob": snapshot.p90_prob,
        "luck_z": snapshot.luck_z,
        "quit_status": format!("{:?}", snapshot.quit_status),
    }))
}

/// 在线决策入口：一帧 `thisTurn.json` → 局面还原 → 样例训练员选动作 → 决策信封
///
/// 这是「帧 → 局面 → 决策」的最小闭环。真实剧本替换两处：`ScenarioGame::from_frame`
/// 里的剧本专属还原（阶段 / 人头 / 检查点），以及 `ScenarioTrainer` 换成手写或搜索训练员。
///
/// 手写档没有搜索分：`score` 给根局面分作参考、`candidate_n` 归零（协议口径）；
/// 接上 [`scenario_core::search::search_example`] 后改用 `SearchOutput` 填候选分与样本数。
pub fn decide_frame(
    frame_json: &str,
    params: &BaseParams,
    config: &ScenarioConfig,
    data: Arc<ScenarioData>,
    decision_seed: u64,
) -> Result<Value> {
    let status = parse_base_status(frame_json)?;
    let (game, notes) = ScenarioGame::from_frame(&status, params, data)?;
    // 模板丢弃引擎告警；真实剧本应记日志或回传给宿主
    let _ = notes;
    let actions = game.list_actions()?;
    let trainer = ScenarioTrainer::new(config.clone());
    let mut rng = StdRng::seed_from_u64(decision_seed);
    let action_index = trainer.select_action(&game, &actions, &mut rng)?;
    let root_score = game.search_score(1.0)?;
    let candidate_scores = vec![None; actions.len()];
    let candidate_descriptions: Vec<String> = actions.iter().map(ToString::to_string).collect();
    Ok(DecisionEnvelope {
        turn: status.turn,
        scenario: SCENARIO_KEY,
        decision_kind: "train",
        action_index,
        score: root_score,
        candidate_scores: &candidate_scores,
        candidate_descriptions: &candidate_descriptions,
        candidate_n: 0,
        scenario_extra: json!({"source": "template", "score_kind": "root"}),
    }
    .to_json())
}

/// 终局行示例：解析终局帧并判断是否可用（局号 / 剧本过滤由宿主自己加闸）
pub fn final_example(frame_json: &str, expected_scenario_id: u32) -> Result<Value> {
    let frame = parse_final_score(frame_json, expected_scenario_id)?;
    Ok(final_payload(
        frame.turn,
        SCENARIO_KEY,
        frame.is_usable(),
        None,
        None,
        None,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 最小合法回合帧（引擎 `protocol::base` 测试帧同源；turn=32 用来区分固定 0）
    const FRAME: &str = r#"{"baseGame":{"scenarioId":0,"umaId":101901,"umaStar":3,"turn":32,"vital":100,"maxVital":100,"motivation":3,"fiveStatus":[300,200,150,100,100],"fiveStatusLimit":[1200,1200,1200,1200,1200],"skillPt":10,"skillScore":0,"totalHints":21,"trainLevelCount":[0,0,0,0,0],"failureRateBias":0,"isIll":false,"isQieZhe":false,"isAiJiao":false,"zhongMaBlueCount":[1,0,0,0,0],"isRacing":false,"cardId":[302424],"lockedTrainingId":-1,"friendship_noncard_yayoi":0,"friendship_noncard_reporter":0,"friend_stage":0,"friend_outgoingUsed":0,"playing_state":1}}"#;

    /// 帧还原 + 决策闭环：回合来自帧、动作下标落在候选内（数据未补齐时跳过）
    #[test]
    fn decide_frame_reflects_frame_turn() -> Result<()> {
        let Some(engine_dir) = scenario_core::testing::static_data_dir() else {
            return Ok(());
        };
        umaai_core::Data::init(&engine_dir)?;
        let cfg = umaai::Config::load_from_data_root(&engine_dir, None)?;
        let race_grades = cfg.race_grades()?.to_vec();
        let params = BaseParams {
            extra_count: cfg.inherit().extra_count,
            race_grades: &race_grades,
            friend_chara_id: 0,
            friend_first_event: 0,
        };
        let data = Arc::new(ScenarioData::load(scenario_core::testing::data_dir())?);
        let value = decide_frame(FRAME, &params, &ScenarioConfig::default(), data, 0)?;
        assert_eq!(value["type"], json!("decision"));
        assert_eq!(value["turn"], json!(32), "回合必须来自帧，不是固定 0");
        assert!(value["action_index"].as_u64().expect("下标") < 6);
        assert_eq!(value["candidate_n"], json!(0), "模板手写档无搜索样本");
        Ok(())
    }

    /// 决策行固定 10 字段
    #[test]
    fn decision_has_ten_fields() {
        let value = decision_example(3);
        assert_eq!(value.as_object().expect("对象").len(), 10);
        assert_eq!(value["turn"], json!(3));
        assert_eq!(value["scenario"], json!("scenario"));
    }

    /// 运气快照带 P90 概率与 Z 值
    #[test]
    fn luck_snapshot_has_probability() {
        let value = luck_snapshot_example(scenario_core::MAX_TURN).expect("快照");
        assert!(value["p90_prob"].as_f64().is_some_and(f64::is_finite));
        assert!(value["luck_z"].as_f64().is_some_and(f64::is_finite));
    }

    /// 终局帧解析后产终局行（accepted 取 is_usable）
    #[test]
    fn final_frame_produces_final_payload() {
        let frame =
            r#"{"scenarioId":0,"fiveStatus":[1,2,3,4,5],"fiveStatusLimit":[10,10,10,10,10],"skillPt":50,"turn":77}"#;
        let value = final_example(frame, 0).expect("终局帧");
        assert_eq!(value["type"], json!("final"));
        assert_eq!(value["accepted"], json!(true));
    }
}
