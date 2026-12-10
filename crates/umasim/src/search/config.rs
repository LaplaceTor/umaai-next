//! 搜索配置
//!
//! 扁平蒙特卡洛搜索的参数。默认值沿用既有调参基线，入口层（`umaai`）按配置覆盖；
//! 搜索内核只读取本结构，不读任何全局状态。

use serde::{Deserialize, Serialize};

/// 搜索样本分配方案（默认 [`SearchScheme::Race`]；旧配置显式写 `ucb` / `sh` 仍生效）
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SearchScheme {
    /// 既有 UCB / 均匀分配路径（由 `use_ucb` 控制）
    Ucb,
    /// 固定组 CRN 配对 Successive Halving / Racing
    Sh {
        /// 终局两名候选各自的目标样本数（如 4096）
        target_n: usize,
        /// 淘汰置信保留阈值（边界差距 `< eliminate_z * indep_se` 时多保留一位，默认 `1.0`）
        eliminate_z: f64,
        /// 决赛两名候选配对翻转门限（仅均值护栏开启时生效；挑战者需超领先者 `final_z * paired_se`，默认 `1.5`）
        final_z: f64,
    },
    /// 自适应 CRN 配对 Racing（倍增批次 + 统计显著性淘汰）
    #[default]
    Race,
}

impl SearchScheme {
    /// 以推荐常数构造 SH 方案（`eliminate_z = 1.0`，`final_z = 1.5`）
    pub const fn sh(target_n: usize) -> Self {
        Self::Sh {
            target_n,
            eliminate_z: 1.0,
            final_z: 1.5,
        }
    }
}

/// 搜索配置
///
/// 字段分三类：预算（`search_n` / `max_depth` / `group_size`）、评分口径
/// （`radical_factor_max` / `pt_favor_rate`）、机制开关（UCB / 外挂 CRN / 有序原始分）。
///
/// 作为配置 DTO 时**不给字段默认值**：配置文件的缺字段必须报错，避免「代码缺省 /
/// 文件缺省」两份真相；[`Default`] 只服务不读配置文件的调用方（测试 / 探针）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchConfig {
    /// 每个动作的搜索次数（搜索越多越准，越慢）
    pub search_n: usize,

    /// 最大搜索深度（回合数）
    ///
    /// `0` = 搜到终局（推荐）。`> 0` 需要剧本提供 leaf 估值器，内核在入口显式拒绝
    /// 未声明支持的剧本，不静默降级为终局搜索。
    pub max_depth: usize,

    /// 激进度因子上限
    ///
    /// 每回合按剩余回合**确定性衰减**：`(剩余回合 / 总回合)^0.5 × 本值`。
    /// 越大越倾向高分高风险动作（`weighted_mean` 的排名加权指数越大越偏高分尾部）。
    pub radical_factor_max: f64,

    /// 是否启用 UCB 动态分配（`false` = 各候选均匀分配）
    pub use_ucb: bool,

    /// UCB 每次给选中动作追加的搜索次数
    pub search_group_size: usize,

    /// UCB 探索常数（`cpuct`）
    ///
    /// `search_value = value + cpuct × expected_stdev × sqrt(total_n) / n`，越大越倾向
    /// 探索搜索次数少的动作。与 `expected_search_stdev` 以乘积出现，两者只需同定其积。
    pub search_cpuct: f64,

    /// 探索项使用的预期分数标准差（分数量纲）
    ///
    /// `> 0` 取本配置常数；`0`（或负值）改用**本次搜索实测的合并样本标准差**，
    /// 让探索项随当前分数尺度变化。单一常数在剩余回合多的前期与末期必然有一端错配。
    pub expected_search_stdev: f64,

    /// 是否按 rollout 序号保留有序原始分（教师数据采集用）
    ///
    /// 默认关闭：生产路径不分配缓冲、不写 [`ordered_rollouts`](super::SearchOutput::ordered_rollouts)。
    /// 开启后失败序号记 `None`，不压缩槽位——否则后续元素会与其他候选的 CRN 配对错位。
    pub record_ordered_rollouts: bool,

    /// PT 偏好折算率（搜索排序口径）
    ///
    /// 搜索评分的 PT 项乘本值：`1.0` = 不偏 PT，`2.0` = 既有定档。归配置层，
    /// 剧本用自身注入的数值构造，内核不读全局配置。
    pub pt_favor_rate: f64,

    /// 搜索样本分配方案（默认 [`SearchScheme::Race`]，旧配置文件缺省时走 Racing）
    #[serde(default)]
    pub scheme: SearchScheme,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            search_n: 1024,
            max_depth: 0,
            radical_factor_max: 50.0,
            use_ucb: true,
            search_group_size: 256,
            search_cpuct: 1.0,
            expected_search_stdev: 2200.0,
            record_ordered_rollouts: false,
            pt_favor_rate: 2.0,
            // 代码构造默认仍走 UCB：`Default` 只服务测试 / 探针，
            // 与 serde 缺省一致（`SearchScheme::default()` = Race）；UCB / SH 是
            // 审计对照臂（feature `audit-arms`），生产构建选中会直接报错
            scheme: SearchScheme::Race,
        }
    }
}

impl SearchConfig {
    /// 设置每个动作的搜索次数
    pub fn with_search_n(mut self, n: usize) -> Self {
        self.search_n = n;
        self
    }

    /// 设置最大搜索深度（`0` = 搜到终局）
    pub fn with_max_depth(mut self, depth: usize) -> Self {
        self.max_depth = depth;
        self
    }

    /// 设置激进度因子上限
    pub fn with_radical_factor_max(mut self, max: f64) -> Self {
        self.radical_factor_max = max;
        self
    }

    /// 启用 / 禁用 UCB 动态分配
    pub fn with_ucb(mut self, enabled: bool) -> Self {
        self.use_ucb = enabled;
        self
    }

    /// 设置 UCB 每组搜索次数
    pub fn with_search_group_size(mut self, size: usize) -> Self {
        self.search_group_size = size;
        self
    }

    /// 设置 UCB 探索常数
    pub fn with_search_cpuct(mut self, cpuct: f64) -> Self {
        self.search_cpuct = cpuct;
        self
    }

    /// 设置探索项使用的预期分数标准差
    pub fn with_expected_search_stdev(mut self, stdev: f64) -> Self {
        self.expected_search_stdev = stdev;
        self
    }

    /// 启用 / 禁用按 rollout 序号保留有序原始分
    pub fn with_record_ordered_rollouts(mut self, enabled: bool) -> Self {
        self.record_ordered_rollouts = enabled;
        self
    }

    /// 设置 PT 偏好折算率
    pub fn with_pt_favor_rate(mut self, rate: f64) -> Self {
        self.pt_favor_rate = rate;
        self
    }

    /// 设置搜索样本分配方案
    pub fn with_scheme(mut self, scheme: SearchScheme) -> Self {
        self.scheme = scheme;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 层1：默认值锁定既有基线（改动即视为口径变更）
    #[test]
    fn test_defaults() {
        let c = SearchConfig::default();
        assert_eq!(c.search_n, 1024);
        assert_eq!(c.max_depth, 0);
        assert!(c.use_ucb);
        assert_eq!(c.search_group_size, 256);
        assert_eq!(c.expected_search_stdev, 2200.0);
        assert_eq!(c.pt_favor_rate, 2.0);
        assert!(!c.record_ordered_rollouts);
        assert_eq!(c.scheme, SearchScheme::Race, "代码构造默认与 serde 缺省一致（Race）");
        assert_eq!(SearchScheme::default(), SearchScheme::Race, "配置缺省走 Racing");
    }

    /// 层1：builder 逐字段生效
    #[test]
    fn test_builders() {
        let c = SearchConfig::default()
            .with_search_n(8)
            .with_max_depth(0)
            .with_ucb(false)
            .with_search_group_size(2)
            .with_radical_factor_max(10.0)
            .with_pt_favor_rate(1.0)
            .with_record_ordered_rollouts(true)
            .with_scheme(SearchScheme::sh(4096));
        assert_eq!(c.search_n, 8);
        assert!(!c.use_ucb);
        assert_eq!(c.search_group_size, 2);
        assert_eq!(c.radical_factor_max, 10.0);
        assert_eq!(c.pt_favor_rate, 1.0);
        assert!(c.record_ordered_rollouts);
        assert_eq!(
            c.scheme,
            SearchScheme::Sh {
                target_n: 4096,
                eliminate_z: 1.0,
                final_z: 1.5,
            }
        );
    }
}
