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
mod channel;
pub mod config;
mod program;
mod startup;
mod ui;
mod update;

pub use config::{
    AppConfig, BrandConfig, ChannelDest, ChannelGuard, ChannelSpec, ChecksConfig, FramesConfig, LauncherConfig,
    LayoutConfig, OnlineChoiceSpec, OnlineOptionSpec, ProgramConfig, SourceConfig,
};

use std::process::ExitCode;

/// 按配置运行启动器：自检 → 菜单 → 子进程 / 更新
pub fn run(config: &LauncherConfig) -> ExitCode {
    app::run(config)
}

/// 测试用剧本配置：同一套启动器代码要能只靠数据切换剧本。
///
/// MATSURI 复刻现网骏大祭配置（含插件频道的本地版本标记），ONSEN 是第二套虚构剧本：
/// 品牌 / exe 名 / 目录 / 帧名 / 超时 / 频道表 / 指纹全部不同，用于守住「配置即数据」。
#[cfg(test)]
pub(crate) mod testconfig {
    use crate::config::{
        AppConfig, BrandConfig, ChannelDest, ChannelGuard, ChannelSpec, ChecksConfig, FramesConfig, LauncherConfig,
        LayoutConfig, OnlineChoiceSpec, OnlineOptionSpec, ProgramConfig, SourceConfig,
    };

    const MATSURI_OBJECTIVES: [OnlineChoiceSpec; 2] = [
        OnlineChoiceSpec {
            label: "凸分模式（默认，追上限）",
            short_label: "凸分模式",
            args: &["--objective", "apex"],
        },
        OnlineChoiceSpec {
            label: "常规模式（偏稳健）",
            short_label: "常规模式",
            args: &["--objective", "darc"],
        },
    ];

    const MATSURI_QUIT_MODES: [OnlineChoiceSpec; 2] = [
        OnlineChoiceSpec {
            label: "稳健（25%→0%，默认）",
            short_label: "早退 稳健",
            args: &["--p90-mode", "conservative"],
        },
        OnlineChoiceSpec {
            label: "均衡（50%→25%）",
            short_label: "早退 均衡",
            args: &["--p90-mode", "balanced"],
        },
    ];

    const MATSURI_ONLINE_OPTIONS: [OnlineOptionSpec; 2] = [
        OnlineOptionSpec {
            label: "决策模式",
            choices: &MATSURI_OBJECTIVES,
            default: 0,
        },
        OnlineOptionSpec {
            label: "早退档位",
            choices: &MATSURI_QUIT_MODES,
            default: 0,
        },
    ];

    const MATSURI_CHANNELS: [ChannelSpec; 3] = [
        ChannelSpec {
            id: "ai_data",
            label: "AI 数据",
            dest: ChannelDest::Data,
            guard: ChannelGuard::ExactSet(&["umaDB.json", "cardDB.json", "text_data_dict.json"]),
            schema_gated: true,
            local_version: None,
        },
        ChannelSpec {
            id: "ura_data",
            label: "小黑板数据",
            dest: ChannelDest::Portable,
            guard: ChannelGuard::RootExt(".br"),
            schema_gated: false,
            local_version: None,
        },
        ChannelSpec {
            id: "ura_plugins",
            label: "小黑板插件",
            dest: ChannelDest::Portable,
            guard: ChannelGuard::SubdirZip {
                dir: "Plugins",
                ext: ".zip",
                root_files: &["version.json"],
            },
            schema_gated: false,
            local_version: Some("version.json"),
        },
    ];

    const MATSURI_FILES: [&str; 9] = [
        "bin/matsuri.exe",
        "data/ai_config.toml",
        "data/constants.json",
        "data/distilled.toml",
        "data/events.json",
        "data/manifest.json",
        "data/matsuri_config.toml",
        "data/scenario_matsuri.json",
        "matsuri-ai.exe",
    ];

    pub(crate) const MATSURI: LauncherConfig = LauncherConfig {
        brand: BrandConfig {
            window_title: "骏大祭 AI",
            header_title: "骏大祭 AI · 駿大祭編",
            version: "0.1.0",
        },
        app: AppConfig {
            launcher_exe_stem: "matsuri-ai",
            core_exe_stem: "matsuri",
            core_dir: "bin",
            companion_exe_stem: "UmamusumeResponseAnalyzer",
            online_subcommand: "online",
        },
        layout: LayoutConfig {
            data_dir: "data",
            portable_dir: ".portable",
            plugin_parent: "PluginData",
            plugin_name: "SendGameStatusPlugin",
        },
        frames: FramesConfig {
            this_turn: "thisTurn.json",
            final_score_suffix: "_finalScore.json",
            game_prefix: "game",
        },
        checks: ChecksConfig {
            disable_env: "MATSURI_NO_UPDATE_CHECK",
            fresh_secs: 120,
            connect_timeout_secs: 5,
            total_timeout_secs: 8,
            detail_chars: 28,
        },
        source: SourceConfig {
            base_url: "https://cdn2.viktorlab.cn/uma",
            headers: &[("Referer", "https://viktorlab.cn")],
        },
        channels: &MATSURI_CHANNELS,
        schema_manifest: "data/manifest.json",
        program: ProgramConfig {
            channel: "program",
            protocol: 1,
            files: &MATSURI_FILES,
            launcher_rel: "matsuri-ai.exe",
            core_rel: "bin/matsuri.exe",
            thumbprints: &["327CCE93FC7AAA25CD88CADD5C7280B9FFA58E92"],
            updated_env: "MATSURI_UPDATED",
            work_root: ".umaai-update",
            temp_dir: "program",
        },
        online_options: &MATSURI_ONLINE_OPTIONS,
    };

    const ONSEN_CHANNELS: [ChannelSpec; 2] = [
        ChannelSpec {
            id: "onsen_data",
            label: "温泉数据",
            dest: ChannelDest::Data,
            guard: ChannelGuard::ExactSet(&["hotelDB.json", "text_data.json"]),
            schema_gated: true,
            local_version: None,
        },
        ChannelSpec {
            id: "onsen_assets",
            label: "温泉资源",
            dest: ChannelDest::Portable,
            guard: ChannelGuard::RootExt(".bin"),
            schema_gated: false,
            local_version: None,
        },
    ];

    const ONSEN_FILES: [&str; 3] = ["bin/onsen.exe", "data/a.json", "onsen-ai.exe"];

    pub(crate) const ONSEN: LauncherConfig = LauncherConfig {
        brand: BrandConfig {
            window_title: "温泉 AI",
            header_title: "温泉 AI · 湯けむり編",
            version: "0.2.0",
        },
        app: AppConfig {
            launcher_exe_stem: "onsen-ai",
            core_exe_stem: "onsen",
            core_dir: "bin",
            companion_exe_stem: "OnsenBoard",
            online_subcommand: "listen",
        },
        layout: LayoutConfig {
            data_dir: "onsen_data",
            portable_dir: ".portable",
            plugin_parent: "PluginData",
            plugin_name: "OnsenStatusPlugin",
        },
        frames: FramesConfig {
            this_turn: "turn.json",
            final_score_suffix: "_result.json",
            game_prefix: "g",
        },
        checks: ChecksConfig {
            disable_env: "ONSEN_NO_UPDATE_CHECK",
            fresh_secs: 60,
            connect_timeout_secs: 3,
            total_timeout_secs: 6,
            detail_chars: 20,
        },
        source: SourceConfig {
            base_url: "https://cdn.example/onsen",
            headers: &[],
        },
        channels: &ONSEN_CHANNELS,
        schema_manifest: "onsen_data/manifest.json",
        program: ProgramConfig {
            channel: "app",
            protocol: 2,
            files: &ONSEN_FILES,
            launcher_rel: "onsen-ai.exe",
            core_rel: "bin/onsen.exe",
            thumbprints: &["0000000000000000000000000000000000000000"],
            updated_env: "ONSEN_UPDATED",
            work_root: ".onsen-update",
            temp_dir: "program",
        },
        online_options: &[],
    };
}
