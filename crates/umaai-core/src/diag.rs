//! 可裁剪的诊断日志宏与进程级开关
//!
//! 与游戏、与算法无关，供各层共用：规则层与搜索层的诊断输出走 [`diag!`](macro@crate::diag)，业务日志
//! 仍直接走 `log::{info, warn, error}`。
//!
//! # 两层开关
//!
//! - **编译期**（本 crate 的 feature `diag`，默认开启）：关闭时宏展开为空，连 `format_args!`
//!   都不执行；下游整块消除只需对 `umaai-core` 用 `default-features = false`。
//! - **运行时**（[`enabled`] / [`set_enabled`] / [`DiagGuard`]）：进程级 `AtomicBool`，供
//!   rollout 期间临时静默；`Relaxed` 序是尽力而为语义，最坏只多/少几条边界日志。
//!
//! feature 开启时宏体引用 `::log`，故**调用方 crate 必须依赖 `log`**（未装 logger 静默丢弃）：
//! `let _g = umaai_core::diag::DiagGuard::suppress(); umaai_core::diag!("回合 {}", 12);`

use std::sync::atomic::{AtomicBool, Ordering};

/// 诊断输出运行时开关（进程级，默认开启）
static DIAG_ENABLED: AtomicBool = AtomicBool::new(true);

/// 诊断输出是否在**编译期**被启用（本 crate 的 feature `diag`）
///
/// 常量求值：关闭该 feature 的构建里取值恒为 `false`，编译器整块消除 [`diag!`](macro@crate::diag) 展开体，
/// 因此关闭态是真正的零运行时开销。
#[inline]
#[must_use]
pub const fn compiled_in() -> bool {
    cfg!(feature = "diag")
}

/// 诊断输出当前是否开启（运行时开关）
#[inline]
#[must_use]
pub fn enabled() -> bool {
    DIAG_ENABLED.load(Ordering::Relaxed)
}

/// 诊断输出当前是否**有效**（编译期 feature、运行时开关与日志后端级别同时成立）
///
/// 热路径上「先在宏外构造诊断载荷、再交给 diag 宏」的调用点应先问本函数：
/// 宏参数本就惰性，宏外的格式化却照付。未安装日志后端或 `"diagnostic"` 目标不接受
/// `Info` 级别时返回 `false`；feature 关闭时恒为 `false`，整块可被消除。
#[inline]
#[must_use]
pub fn active() -> bool {
    #[cfg(feature = "diag")]
    {
        enabled() && log::log_enabled!(target: "diagnostic", log::Level::Info)
    }
    #[cfg(not(feature = "diag"))]
    {
        false
    }
}

/// 设置诊断输出开关（进程级，跨线程可见）
///
/// 直接调用请优先考虑 [`DiagGuard`]：guard 以 RAII 方式恢复进入前的开关值，
/// 天然免疫提前返回（`Err` / `?`）导致的开关泄漏。
pub fn set_enabled(on: bool) {
    DIAG_ENABLED.store(on, Ordering::Relaxed);
}

/// 诊断输出抑制 guard（RAII）
///
/// 创建时关闭诊断输出，[`Drop`] 时恢复**进入前的值**（栈式嵌套安全：
/// 内层 guard 提前 drop 不会误开外层的抑制状态）。开关是进程级的，因此多局并行时
/// 任一局的抑制会顺带静默其他局的诊断输出。
#[derive(Debug)]
pub struct DiagGuard {
    /// 进入 guard 前的开关值（Drop 时恢复）
    prev: bool,
}

impl DiagGuard {
    /// 关闭诊断输出并返回恢复 guard
    ///
    /// 只在**需要切换**时写开关：开关已关闭时不再重复 store。该开关在训练 / 资源预览里
    /// 每个候选创建一次 guard，是并行 rollout 的热路径；重复 store 会让缓存行在核心间
    /// 反复失效。语义不变：guard 仍恢复进入前的值。
    #[must_use = "guard 被 drop 前诊断输出一直关闭，请绑定到变量以覆盖整个作用域"]
    pub fn suppress() -> Self {
        let prev = enabled();
        if prev {
            set_enabled(false);
        }
        Self { prev }
    }
}

impl Drop for DiagGuard {
    fn drop(&mut self) {
        // 当前值已等于进入前的值时不写：内层 guard（prev=false）的 drop 不产生冗余 store
        if enabled() != self.prev {
            set_enabled(self.prev);
        }
    }
}

/// 可裁剪的诊断日志宏（`feature = "diag"` 开启时的形态）
///
/// 运行时开关关闭时连 `format_args!` 都不执行；feature 关闭时，本宏整体展开为空。
#[cfg(feature = "diag")]
#[macro_export]
macro_rules! diag {
    ($($arg:tt)*) => {
        if $crate::diag::enabled() {
            ::log::info!(target: "diagnostic", $($arg)*);
        }
    };
}

/// 可裁剪的诊断日志宏（`feature = "diag"` 关闭时的形态：零代码）
#[cfg(not(feature = "diag"))]
#[macro_export]
macro_rules! diag {
    ($($arg:tt)*) => {};
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::{DiagGuard, active, compiled_in, enabled, set_enabled};

    /// 全局开关测试互斥锁：开关是进程级状态，相关测试必须串行执行
    static SWITCH_LOCK: Mutex<()> = Mutex::new(());

    /// 测试日志器安装标志（`log::set_boxed_logger` 进程全局只装一次）
    #[cfg(feature = "diag")]
    static TEST_LOGGER: std::sync::Once = std::sync::Once::new();

    /// 接受 `"diagnostic"` 目标的最小测试日志器
    #[cfg(feature = "diag")]
    struct DiagTestLogger;

    #[cfg(feature = "diag")]
    impl log::Log for DiagTestLogger {
        fn enabled(&self, meta: &log::Metadata<'_>) -> bool {
            meta.target() == "diagnostic"
        }
        fn log(&self, _record: &log::Record<'_>) {}
        fn flush(&self) {}
    }

    /// 幂等安装测试日志器
    #[cfg(feature = "diag")]
    fn install_test_logger() {
        TEST_LOGGER.call_once(|| {
            let _ = log::set_boxed_logger(Box::new(DiagTestLogger));
        });
    }

    /// 层1：`compiled_in()` 与本 crate 的 feature 一致
    #[test]
    fn test_compiled_in_follows_feature() {
        assert_eq!(compiled_in(), cfg!(feature = "diag"));
    }

    /// 层1：`active()` 同时受编译期 feature、运行时开关与日志后端级别支配
    #[test]
    fn test_active_follows_both_switches() {
        // unwrap：测试代码，锁中毒只可能来自其他测试 panic，无恢复意义
        let _serial = SWITCH_LOCK.lock().unwrap();
        set_enabled(true);
        #[cfg(feature = "diag")]
        {
            install_test_logger();
            log::set_max_level(log::LevelFilter::Off);
            assert!(!active(), "日志级别为 Off 时 active 必须为 false");

            log::set_max_level(log::LevelFilter::Warn);
            assert!(!active(), "日志级别低于 Info 时 active 必须为 false");

            log::set_max_level(log::LevelFilter::Info);
            assert!(active(), "开关打开且日志级别为 Info 时 active 必须为 true");
            {
                let _guard = DiagGuard::suppress();
                assert!(!active(), "运行时静默时 active 必须为 false");
            }
            assert!(active(), "guard drop 后恢复为 true");

            log::set_max_level(log::LevelFilter::Off);
        }
        #[cfg(not(feature = "diag"))]
        {
            assert!(!active(), "feature 关闭时 active 恒为 false");
            {
                let _guard = DiagGuard::suppress();
                assert!(!active(), "运行时静默时 active 必须为 false");
            }
            assert!(!active(), "guard drop 后 feature 关闭态仍为 false");
        }
    }

    /// 层1：guard 抑制后 `enabled()` 为 false，drop 后恢复进入前的值
    #[test]
    fn test_guard_suppress_and_restore() {
        // unwrap：测试代码，锁中毒只可能来自其他测试 panic，无恢复意义
        let _serial = SWITCH_LOCK.lock().unwrap();
        assert!(enabled(), "前置条件：诊断开关默认开启");
        {
            let _guard = DiagGuard::suppress();
            assert!(!enabled(), "guard 作用域内诊断输出必须被抑制");
        }
        assert!(enabled(), "guard drop 后必须恢复开启");
    }

    /// 层1：guard 恢复的是**进入前的值**而非硬编码 true（栈式嵌套安全）
    #[test]
    fn test_guard_restores_prev_value() {
        // unwrap：测试代码，锁中毒只可能来自其他测试 panic，无恢复意义
        let _serial = SWITCH_LOCK.lock().unwrap();
        set_enabled(false);
        {
            let _guard = DiagGuard::suppress();
            assert!(!enabled(), "内层 guard 作用域内仍为关闭");
        }
        assert!(!enabled(), "guard 应恢复进入前的 false，而非硬编码 true");
        set_enabled(true);
        assert!(enabled(), "清理：恢复默认开启");
    }

    /// 层1：嵌套 guard 内层 drop 后外层抑制继续保持
    #[test]
    fn test_nested_guards() {
        // unwrap：测试代码，锁中毒只可能来自其他测试 panic，无恢复意义
        let _serial = SWITCH_LOCK.lock().unwrap();
        {
            let _outer = DiagGuard::suppress();
            {
                let _inner = DiagGuard::suppress();
                assert!(!enabled());
            }
            assert!(!enabled(), "内层 drop 后外层的抑制必须继续保持");
        }
        assert!(enabled(), "全部 guard drop 后恢复开启");
    }
}
