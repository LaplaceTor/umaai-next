//! 数据语义校验
//!
//! 校验载入后的数据满足程序依赖的不变量；失败时定位到「文件 / 条目 / 字段」。
//! 只做「缺了就会让下游静默算错」的检查，不追求穷尽数据本身的正确性。

use crate::gamedata::{EventCollection, ExtraStatus};
use crate::{RaceMask, UmaError, UmaResult};

use super::Data;

/// 校验载入后的数据
pub fn validate(data: &Data) -> UmaResult<()> {
    if data.uma.is_empty() {
        return Err(field("umaDB.json", "马娘表为空"));
    }
    if data.card.is_empty() {
        return Err(field("cardDB.json", "支援卡表为空"));
    }
    for (id, card) in &data.card {
        if card.card_value.len() < 5 {
            return Err(field(
                format!("cardDB.json/{id}/cardValue"),
                format!("档位数值数量 {} 至少应为 5", card.card_value.len()),
            ));
        }
    }
    if !data.text.contains_key("6") {
        return Err(field("text_data_dict.json/6", "缺少角色名分组（角色名查询依赖）"));
    }
    if data.events.story_events.is_empty() {
        return Err(field("events.json/story_events", "必发事件为空"));
    }
    if data.events.card_events.len() < 3 {
        return Err(field(
            "events.json/card_events",
            format!("支援卡事件数量 {} 至少应为 3", data.events.card_events.len()),
        ));
    }
    let Some(extra_train) = data.events.system_events.get("extra_train") else {
        return Err(field("events.json/system_events/extra_train", "缺少加练事件"));
    };
    if !extra_train.choices.first().is_some_and(|g| !g.is_empty()) {
        return Err(field(
            "events.json/system_events/extra_train/choices",
            "加练事件缺少首组选项结果",
        ));
    }
    validate_extra_status(&data.events)?;
    if data.consts.train_names.is_empty() {
        return Err(field("constants.json/train_names", "训练名为空"));
    }
    if data.consts.training_vital_threshold.len() != data.consts.train_names.len() {
        return Err(field(
            "constants.json/training_vital_threshold",
            format!(
                "训练位数 {} 与训练名数 {} 不一致",
                data.consts.training_vital_threshold.len(),
                data.consts.train_names.len()
            ),
        ));
    }
    if data.consts.hint_event_value.len() < 5 {
        return Err(field(
            "constants.json/hint_event_value",
            format!("红点属性事件数值数量 {} 至少应为 5", data.consts.hint_event_value.len()),
        ));
    }
    if data.consts.rest_probs.is_empty() {
        return Err(field("constants.json/rest_probs", "休息概率权重为空"));
    }
    if let Some(&bad) = data.consts.rest_probs.iter().find(|&&w| w < 0) {
        return Err(field("constants.json/rest_probs", format!("休息概率权重含负数: {bad}")));
    }
    let rest_prob_sum: i64 = data.consts.rest_probs.iter().map(|&w| i64::from(w)).sum();
    if rest_prob_sum <= 0 {
        return Err(field(
            "constants.json/rest_probs",
            format!("休息概率权重之和 {rest_prob_sum} 必须为正数"),
        ));
    }
    let mut event_prob_sum = 0.0_f64;
    for key in ["card_event", "uma_event", "drop_motivation"] {
        let Some(&prob) = data.consts.event_probs.get(key) else {
            return Err(field(format!("constants.json/event_probs/{key}"), "缺少随机事件分布键"));
        };
        if !prob.is_finite() || prob < 0.0 {
            return Err(field(
                format!("constants.json/event_probs/{key}"),
                format!("随机事件概率 {prob} 应为有限非负数"),
            ));
        }
        event_prob_sum += prob;
    }
    if !event_prob_sum.is_finite() || event_prob_sum > 1.0 {
        return Err(field(
            "constants.json/event_probs",
            format!("随机事件概率之和 {event_prob_sum} 应为有限值且不超过 1.0"),
        ));
    }
    for (id, uma) in &data.uma {
        for &race in &uma.races {
            if !in_race_window(race as i64) {
                return Err(field(
                    format!("umaDB.json/{id}/races"),
                    format!("比赛回合 {race} 超出位段窗口"),
                ));
            }
        }
        for (name, values, expect) in [
            ("properGround", &uma.proper_ground, 2),
            ("properDistance", &uma.proper_distance, 4),
        ] {
            if values.is_empty() {
                continue;
            }
            if values.len() != expect {
                return Err(field(
                    format!("umaDB.json/{id}/{name}"),
                    format!("长度 {} 应为 {expect}", values.len()),
                ));
            }
            if let Some(bad) = values.iter().find(|v| !(1..=8).contains(*v)) {
                return Err(field(
                    format!("umaDB.json/{id}/{name}"),
                    format!("适性取值 {bad} 应为 1–8（G–S）"),
                ));
            }
        }
        for fr in &uma.free_races {
            if fr.start_turn > fr.end_turn {
                return Err(field(
                    format!("umaDB.json/{id}/freeRaces"),
                    format!("自由比赛区间倒置: {} > {}", fr.start_turn, fr.end_turn),
                ));
            }
            if !(in_race_window(fr.start_turn as i64) && in_race_window(fr.end_turn as i64)) {
                return Err(field(
                    format!("umaDB.json/{id}/freeRaces"),
                    format!("区间 {}..={} 超出位段窗口", fr.start_turn, fr.end_turn),
                ));
            }
        }
    }
    Ok(())
}

/// 事件额外属性效果的取值约束（随机项数 1–5；越界会在结算抽样时出错）
fn validate_extra_status(events: &EventCollection) -> UmaResult<()> {
    let all = events
        .story_events
        .iter()
        .chain(events.uma_events.iter())
        .chain(events.card_events.iter())
        .chain(events.friend_events.values())
        .chain(events.system_events.values());
    for event in all {
        for (group_index, group) in event.choices.iter().enumerate() {
            for (choice_index, choice) in group.iter().enumerate() {
                if let Some(ExtraStatus::Random { count, .. }) = choice.extra_status
                    && !(1..=5).contains(&count)
                {
                    return Err(field(
                        "events.json/extra_status",
                        format!(
                            "事件 #{}（{}）组 {group_index} 结果 {choice_index} 的随机项数越界: {count}（应为 1–5）",
                            event.id, event.name
                        ),
                    ));
                }
            }
        }
    }
    Ok(())
}

/// 回合是否落在位段窗口内
fn in_race_window(turn: i64) -> bool {
    (RaceMask::MIN_TURN as i64..=RaceMask::MAX_TURN as i64).contains(&turn)
}

/// 构造带定位串的校验错误
fn field(target: impl Into<String>, detail: impl Into<String>) -> UmaError {
    UmaError::Validation {
        target: target.into(),
        detail: detail.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gamedata::{ActionValue, ChoiceResult, EventChoice, EventData};

    /// 构造只含一条随机额外属性效果的临时事件表
    fn events_with_random(count: u8) -> EventCollection {
        let mut choice = EventChoice::from_action_value(&ActionValue::default(), ChoiceResult::Success);
        choice.extra_status = Some(ExtraStatus::Random { count, value: 10 });
        let event = EventData {
            id: 1,
            name: "临时事件".to_string(),
            choices: vec![vec![choice]],
            ..Default::default()
        };
        let mut events = EventCollection::default();
        events.system_events.insert("临时".to_string(), event);
        events
    }

    /// 层1：随机项数 1–5 通过、0 / 6 报错
    #[test]
    fn test_validate_extra_status_range() {
        assert!(validate_extra_status(&events_with_random(1)).is_ok());
        assert!(validate_extra_status(&events_with_random(5)).is_ok());
        assert!(validate_extra_status(&events_with_random(0)).is_err());
        assert!(validate_extra_status(&events_with_random(6)).is_err());
    }
}
