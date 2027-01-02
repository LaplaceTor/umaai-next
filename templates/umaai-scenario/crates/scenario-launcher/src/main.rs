//! 发布启动器薄壳：只声明剧本常量，菜单 / 自检 / 数据与程序更新都在引擎。
//!
//! 复制到真实剧本仓后，把品牌、exe 名、目录、更新源、频道表与程序文件表换成本剧本的值；
//! 验签指纹填发布证书的 SHA-1 指纹（Windows 整包更新才会用到）。

use std::process::ExitCode;

use umaai_launcher::{
    AppConfig, BrandConfig, ChannelDest, ChannelGuard, ChannelSpec, ChecksConfig, FramesConfig, LauncherConfig,
    LayoutConfig, ProgramConfig, SourceConfig,
};

/// 数据侧频道表（顺序即菜单与自检顺序）
const CHANNELS: [ChannelSpec; 2] = [
    ChannelSpec {
        id: "scenario_data",
        label: "剧本数据",
        dest: ChannelDest::Data,
        guard: ChannelGuard::ExactSet(&["scenarioDB.json"]),
        schema_gated: true,
        local_version: None,
    },
    ChannelSpec {
        id: "scenario_assets",
        label: "剧本资源",
        dest: ChannelDest::Portable,
        guard: ChannelGuard::RootExt(".bin"),
        schema_gated: false,
        local_version: None,
    },
];

/// 程序更新包内文件白名单（字典序；清单必须与它严格相等）
const PROGRAM_FILES: [&str; 3] = ["bin/scenario.exe", "data/scenario_config.toml", "scenario-ai.exe"];

/// 剧本配置（编译期常量注入）
const CONFIG: LauncherConfig = LauncherConfig {
    brand: BrandConfig {
        window_title: "Scenario AI",
        header_title: "Scenario AI · Template",
        version: "0.1.0",
    },
    app: AppConfig {
        launcher_exe_stem: "scenario-ai",
        core_exe_stem: "scenario",
        core_dir: "bin",
        companion_exe_stem: "ScenarioBoard",
        online_subcommand: "online",
    },
    layout: LayoutConfig {
        data_dir: "data",
        portable_dir: ".portable",
        plugin_parent: "PluginData",
        plugin_name: "ScenarioPlugin",
    },
    frames: FramesConfig {
        this_turn: "thisTurn.json",
        final_score_suffix: "_finalScore.json",
        game_prefix: "game",
    },
    checks: ChecksConfig {
        disable_env: "SCENARIO_NO_UPDATE_CHECK",
        fresh_secs: 120,
        connect_timeout_secs: 5,
        total_timeout_secs: 8,
        detail_chars: 28,
    },
    source: SourceConfig {
        base_url: "https://cdn.example/scenario",
        headers: &[],
    },
    channels: &CHANNELS,
    schema_manifest: "data/manifest.json",
    program: ProgramConfig {
        channel: "program",
        protocol: 1,
        files: &PROGRAM_FILES,
        launcher_rel: "scenario-ai.exe",
        core_rel: "bin/scenario.exe",
        thumbprints: &["0000000000000000000000000000000000000000"],
        updated_env: "SCENARIO_UPDATED",
        work_root: ".scenario-update",
        temp_dir: "program",
    },
    online_options: &[],
    settings_file: "",
};

fn main() -> ExitCode {
    umaai_launcher::run(&CONFIG)
}
