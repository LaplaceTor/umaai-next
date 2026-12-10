//! # umaai-launcher（发布启动器）
//!
//! 菜单、子进程装配、通道只读体检、数据/程序更新。**不依赖引擎模拟与搜索 crate**：
//! 剧本在编译期用 [`LauncherConfig`] 注入品牌、可执行文件名、目录布局、更新源与频道表。
//!
//! 用法：
//!
//! ```ignore
//! const CONFIG: umaai_launcher::LauncherConfig = umaai_launcher::LauncherConfig { /* 剧本常量 */ };
//! fn main() -> std::process::ExitCode { umaai_launcher::run(&CONFIG) }
//! ```

mod app;
pub mod config;
mod program;
mod startup;
mod update;

pub use config::{
    AppConfig, BrandConfig, ChannelDest, ChannelGuard, ChannelSpec, ChecksConfig, FramesConfig, LauncherConfig,
    LayoutConfig, ProgramConfig, SourceConfig,
};

use std::process::ExitCode;

/// 按配置运行启动器：自检 → 菜单 → 子进程 / 更新
pub fn run(config: &LauncherConfig) -> ExitCode {
    app::run(config)
}
