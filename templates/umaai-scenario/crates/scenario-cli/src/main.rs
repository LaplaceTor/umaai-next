//! 终端前端 bin `scenario`：装配一局样例剧本并打印，或进入在线示例循环
//!
//! 用法：
//! - `scenario [训练员]`：跑局（缺省 `scenario`；可切 `random` / `manual`）；
//! - `scenario online --root <目录>`：在线示例。目录含 `.portable` 时按真机目录监听，
//!   否则按回放目录读帧；回合帧还原局面后由样例训练员决策，终局帧解析后输出终局行；
//! - `scenario search [--seed <n>]`：在开局训练决策点跑一次 `FlatSearch`（默认 Race）示例；
//! - `scenario --version`：对齐启动器 `--version` 契约。
//!
//! 数据根是代码级配置 [`DATA_ROOT`]，不在命令行暴露。

mod manual;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use scenario_core::{ScenarioConfig, ScenarioData, ScenarioTrainer, build_game};
use umaai::Config;
use umaai::protocol::{
    BaseParams, FrameKind, FrameSource, connected_payload, error_payload, final_payload, plugin_dir,
};
use umaai::runner::Runner;
use umaai_cli::frontend::{PrintFrontend, PrintOptions, Verbosity};
use umaai_cli::logging::init_logger;
use umaai_cli::render::term;
use umaai_core::Data;
use umasim::game::Game;
use umasim::search::SearchConfig;
use umasim::trainer::RandomTrainer;

/// 统一数据根（代码级配置）：引擎静态数据拷贝 + 剧本资产 + 双配置默认层
const DATA_ROOT: &str = "data";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("错误: {err:#}");
            ExitCode::FAILURE
        }
    }
}

/// 参数分派：版本 / 在线示例 / 跑局
fn run() -> Result<()> {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("--version" | "-V") => {
            println!("scenario {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("online") => run_online(args.collect()),
        Some("search") => run_search(args.collect()),
        Some(trainer) => run_game(trainer),
        None => run_game("scenario"),
    }
}

/// 在线示例：真机目录监听或回放目录，逐帧输出 `protocol::output` JSON 行
fn run_online(args: Vec<String>) -> Result<()> {
    let mut root: Option<PathBuf> = None;
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--root" => {
                let value = iter.next().ok_or_else(|| anyhow!("--root 需要一个目录"))?;
                root = Some(PathBuf::from(value));
            }
            other => return Err(anyhow!("未知参数 {other}（online 只支持 --root <目录>）")),
        }
    }
    let root = root.unwrap_or_else(|| PathBuf::from("."));
    init_logger("warn")?;
    // 帧还原要读引擎静态表与剧本资产：与跑局同一数据根初始化（同根幂等）
    Data::init(DATA_ROOT)?;
    let cfg = Config::load_with_overlay_file(DATA_ROOT, ".").context("载入配置失败")?;
    let race_grades = cfg.race_grades()?.to_vec();
    let data = Arc::new(ScenarioData::load(DATA_ROOT).context("载入剧本数据失败")?);
    let scenario_cfg = ScenarioConfig::load_with_overlay_file(DATA_ROOT, ".").context("载入剧本配置失败")?;
    let scenario_id = u32::try_from(data.scenario_id).context("剧本 ID 必须非负")?;
    let params = BaseParams {
        extra_count: cfg.inherit().extra_count,
        race_grades: &race_grades,
        friend_chara_id: 0,
        friend_first_event: 0,
    };
    let mut source = if plugin_dir(&root).is_dir() {
        FrameSource::open_live(&root)?
    } else {
        FrameSource::open_replay(&root)?
    };
    println!("{}", connected_payload(scenario_ai::SCENARIO_KEY));
    while let Some(frame) = source.next_frame(Duration::from_millis(50))? {
        // 单帧失败不终止循环：输出错误行，宿主决定是否继续（协议口径）
        let payload = match frame.kind {
            FrameKind::ThisTurn => {
                match scenario_ai::decide_frame(&frame.contents, &params, &scenario_cfg, data.clone(), 0) {
                    Ok(value) => value,
                    Err(err) => error_payload(scenario_ai::SCENARIO_KEY, &format!("{err:#}")),
                }
            }
            FrameKind::FinalScore => match scenario_ai::final_example(&frame.contents, scenario_id) {
                Ok(value) => value,
                Err(err) => error_payload(scenario_ai::SCENARIO_KEY, &format!("{err:#}")),
            },
        };
        println!("{payload}");
    }
    println!(
        "{}",
        final_payload(0, scenario_ai::SCENARIO_KEY, false, None, None, Some("loop_finished"))
    );
    Ok(())
}

/// 搜索示例：开局训练决策点跑一次 `FlatSearch`（默认 `Race` 分配）
fn run_search(args: Vec<String>) -> Result<()> {
    let mut seed: u64 = 0;
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--seed" => {
                let value = iter.next().ok_or_else(|| anyhow!("--seed 需要整数"))?;
                seed = value.parse().context("--seed 必须是 u64")?;
            }
            other => return Err(anyhow!("未知参数 {other}（search 只支持 --seed <n>）")),
        }
    }
    Data::init(DATA_ROOT)?;
    let cfg = Config::load_with_overlay_file(DATA_ROOT, ".").context("载入配置失败")?;
    let data = Arc::new(ScenarioData::load(DATA_ROOT).context("载入剧本数据失败")?);
    let mut game = build_game(&cfg, data)?;
    // 建局停在 Begin：模板阶段机下推一格即训练决策点
    game.next();
    // 示例档：生产按预算调大（Race 首轮每候选至多 64 次）
    let search_cfg = SearchConfig {
        search_n: 64,
        ..SearchConfig::default()
    };
    let example = scenario_core::search::search_example(&game, search_cfg, seed)?;
    println!(
        "best={} idx={} n={:?} means={:?}",
        example.best_action, example.best_idx, example.candidate_n, example.candidate_means
    );
    Ok(())
}

/// 装配一局并跑到底
fn run_game(trainer_name: &str) -> Result<()> {
    // 配置两份同名不同位：默认层在数据根、覆盖层在当前目录（与引擎约定一致）
    let cfg = Config::load_with_overlay_file(DATA_ROOT, ".").context("载入配置失败")?;
    Data::init(DATA_ROOT)?;
    let data = Arc::new(ScenarioData::load(DATA_ROOT).context("载入剧本数据失败")?);
    let scenario_cfg = ScenarioConfig::load_with_overlay_file(DATA_ROOT, ".").context("载入剧本配置失败")?;

    let consts = &Data::get()?.consts;
    let mut out = std::io::stdout();
    let opts = PrintOptions {
        verbosity: Verbosity::Normal,
        width: term::resolve_width(None),
        color: false,
    };
    let mut fe = PrintFrontend::new(&mut out, opts, consts);
    let game = build_game(&cfg, data)?;
    // 规则主种子由 Runner 注入（`cfg.sim.seed`）：引擎两轴与剧本策略轴都按它派生
    let mut runner = Runner::new(&cfg, &mut fe)?;
    match trainer_name {
        "scenario" => {
            let trainer = ScenarioTrainer::new(scenario_cfg);
            runner.run_game(game, &trainer, None)?;
        }
        "random" => {
            runner.run_game(game, &RandomTrainer, None)?;
        }
        "manual" => {
            runner.run_game(game, &manual::ManualTrainer, None)?;
        }
        other => {
            return Err(anyhow!("未知训练员: {other}（可选 scenario / random / manual）"));
        }
    }
    Ok(())
}
