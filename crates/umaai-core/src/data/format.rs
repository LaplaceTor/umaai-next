//! 依赖静态数据的纯文本呈现（`ActionValue` 的紧凑增减摘要）
//!
//! 轴名取自静态数据（`GameConstants::train_name`），数据未载入时退化为下标；故与
//! `gamedata` 的纯 schema/DTO 分离，放在 data 侧，避免 DTO 反向依赖全局 `Data`。
//! 呈现调用方照常经 `Display` 格式化，`ActionValue` 类型路径不变。

use std::fmt;

use crate::Data;
use crate::gamedata::ActionValue;

impl fmt::Display for ActionValue {
    /// 紧凑增减摘要：`速+12 PT+7 体-20 羁绊+7`（零字段省略，全零为空串）
    ///
    /// 轴名取静态数据（不在代码里写第二份）；数据未载入时退化为下标（`#0+12`）。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts: Vec<String> = vec![];
        for (i, value) in self.status_pt.iter().enumerate().take(5) {
            if *value != 0 {
                parts.push(format!("{}{value:+}", axis_name(i)));
            }
        }
        if self.status_pt[5] != 0 {
            parts.push(format!("PT{:+}", self.status_pt[5]));
        }
        if self.vital != 0 {
            parts.push(format!("体{:+}", self.vital));
        }
        if self.max_vital != 0 {
            parts.push(format!("体上限{:+}", self.max_vital));
        }
        if self.motivation != 0 {
            parts.push(format!("干{:+}", self.motivation));
        }
        if self.hint_level != 0 {
            parts.push(format!("红点{:+}", self.hint_level));
        }
        if self.friendship != 0 {
            parts.push(format!("羁绊{:+}", self.friendship));
        }
        f.write_str(&parts.join(" "))
    }
}

/// 训练轴名：经 `crate::gamedata::GameConstants::train_name`（唯一出口），未载入退化为下标
fn axis_name(i: usize) -> String {
    Data::try_get().map_or_else(|| format!("#{i}"), |d| d.consts.train_name(i))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 层1：数值纯文本摘要——零字段省略、全零为空串、字段次序固定
    #[test]
    fn test_action_value_display() {
        // 轴名是否可取决于全局数据是否已载入（同进程其它测试可能已 init），
        // 两种形态都合法：具名（数据在）或下标（数据不在），断言自适应两者
        let named = Data::try_get().is_some();
        let v = ActionValue {
            status_pt: [12, 0, 0, 0, 0, 7],
            vital: -20,
            motivation: 1,
            friendship: 7,
            ..ActionValue::default()
        };
        let want = if named {
            "速+12 PT+7 体-20 干+1 羁绊+7"
        } else {
            "#0+12 PT+7 体-20 干+1 羁绊+7"
        };
        assert_eq!(v.to_string(), want);
        assert_eq!(ActionValue::default().to_string(), "");
    }
}
