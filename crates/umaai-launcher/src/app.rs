//! 通用发布启动器：菜单、子进程装配、同伴程序拉起、通道只读体检、更新子菜单与启动自检。
//!
//! 只做七件事：解析工作目录与游戏根、按选项启动核心程序、
//! 另开控制台窗口拉起同伴程序、只读体检、按配置的频道表更新数据与程序本体、
//! 启动时只读自检每份清单（只显示结论）。剧本差异全部来自 [`LauncherConfig`]：
//! 品牌文案、可执行文件名、目录布局、帧契约、自检参数、更新源与频道表。
//!
//! 不改核心 CLI、不落日志；数据只写配置里的数据目录与便携目录，程序更新只写程序本体与程序资产。
//!
//! 两条数据路径勿混：数据目录由核心 CLI 按子进程 cwd 解析；
//! 真机帧由 `--root` 指向的游戏根拼「便携目录 / 插件父层 / 插件名」。
//!
//! 同伴程序是 Terminal.Gui 常驻 TUI（stdin / stdout 被重定向即报错退出），
//! 必须用 `CREATE_NEW_CONSOLE` 独立窗口启动，否则菜单与在线模式互相占屏。

use crate::config::{
    LauncherConfig, OnlineChoiceSpec, OnlineOptionSpec, OnlineSettingKind, SettingEntry, SettingValue,
};
use crate::ui::{Paint, Paths, Result, console, platform_exe};
use crate::{program, startup, update};

use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, SystemTime};

use inquire::Select;

/// 一屏菜单项：编号按位置生成（末项为 0），标签由调用方按状态拼好
struct Choice<T> {
    /// 非 TTY 输入的编号
    key: String,
    /// 菜单显示文本
    label: String,
    /// 选中后分派的值
    value: T,
}

/// 给菜单项编号：第 1..N 项为 1..N，最后一项固定 0（退出 / 返回）
fn numbered<T: Copy>(entries: Vec<(String, T)>) -> Vec<Choice<T>> {
    let last = entries.len().saturating_sub(1);
    entries
        .into_iter()
        .enumerate()
        .map(|(index, (label, value))| Choice {
            key: if index == last {
                "0".to_string()
            } else {
                (index + 1).to_string()
            },
            label,
            value,
        })
        .collect()
}

/// 运行设置的生效视图：安装根覆盖层 + 默认层深合并后的当前值
struct SettingsState {
    /// 默认层文件路径（`<install_dir>/<data_dir>/<settings_file>`，只读）
    base_path: PathBuf,
    /// 安装根覆盖层文件路径（`<install_dir>/<settings_file>`，启动器写入）
    path: PathBuf,
    /// 磁盘上的覆盖层表（写入基线）
    overlay: toml::Table,
    /// 默认层 + 覆盖层深合并后的生效表（菜单显示用）
    effective: toml::Table,
}

impl SettingsState {
    /// 装配运行设置：`online_options` 与 `settings_file` 任一为空时返回 `None`（隐藏入口）
    fn load(install_dir: &Path, config: &LauncherConfig) -> Option<Self> {
        if config.online_options.is_empty() || config.settings_file.is_empty() {
            return None;
        }
        let base_path = install_dir.join(config.layout.data_dir).join(config.settings_file);
        let path = install_dir.join(config.settings_file);
        let mut state = Self {
            base_path,
            path,
            overlay: toml::Table::new(),
            effective: toml::Table::new(),
        };
        state.refresh();
        Some(state)
    }

    /// 从磁盘重读默认层与覆盖层，刷新生效视图（读取失败按空表处理，不阻塞启动器）
    fn refresh(&mut self) {
        let base = read_toml_table(&self.base_path).unwrap_or_default();
        let overlay = read_toml_table(&self.path).unwrap_or_default();
        self.overlay = overlay.clone();
        let mut effective = base;
        merge_toml_table(&mut effective, overlay);
        self.effective = effective;
    }

    /// 把一组键值写进覆盖层（保留覆盖层里已有的其他键，不保留注释），写盘后刷新生效视图
    fn save_writes(&mut self, writes: &[SettingEntry]) -> std::io::Result<()> {
        let mut overlay = self.overlay.clone();
        for entry in writes {
            set_toml_path(&mut overlay, entry.key, entry.value.to_toml());
        }
        let text = toml::to_string(&overlay).map_err(std::io::Error::other)?;
        fs::write(&self.path, text)?;
        self.refresh();
        Ok(())
    }

    /// 设置项当前值：返回（摘要短文本，子菜单完整文本）
    fn current(&self, spec: &OnlineOptionSpec) -> (String, String) {
        match &spec.kind {
            OnlineSettingKind::Choice(choices) => match current_choice(choices, &self.effective) {
                Some(choice) => (choice.short_label.to_string(), choice.label.to_string()),
                None => ("自定义".to_string(), "自定义（配置文件不匹配任何预设档位）".to_string()),
            },
            OnlineSettingKind::Integer { key, default, zero_label, .. } => {
                let value = self.int_value(key, *default);
                if value == 0 && !zero_label.is_empty() {
                    (zero_label.to_string(), format!("0（{zero_label}）"))
                } else {
                    (value.to_string(), value.to_string())
                }
            }
        }
    }

    /// 读整数设置值（缺失或类型不符时返回 `default`）
    fn int_value(&self, key: &str, default: i64) -> i64 {
        lookup_toml(&self.effective, key)
            .and_then(toml::Value::as_integer)
            .unwrap_or(default)
    }

    /// 主菜单与头部用的运行设置摘要
    fn summary(&self, options: &[OnlineOptionSpec]) -> String {
        options
            .iter()
            .map(|spec| {
                let (short, _) = self.current(spec);
                format!("{} {short}", spec.short)
            })
            .collect::<Vec<_>>()
            .join(" · ")
    }

    /// 测试用：直接以给定的生效 TOML 文本构造（不读盘）
    #[cfg(test)]
    fn from_effective_text(text: &str) -> Option<Self> {
        Some(Self {
            base_path: PathBuf::new(),
            path: PathBuf::new(),
            overlay: toml::Table::new(),
            effective: text.parse().ok()?,
        })
    }
}

/// 读取 TOML 表文件；不存在或解析失败返回 `None`
fn read_toml_table(path: &Path) -> Option<toml::Table> {
    let text = fs::read_to_string(path).ok()?;
    text.parse::<toml::Table>().ok()
}

/// 递归合并 TOML 表：覆盖层只覆盖写出的键，未写键沿用默认层
fn merge_toml_table(base: &mut toml::Table, overlay: toml::Table) {
    for (key, value) in overlay {
        match (base.get_mut(&key), value) {
            (Some(toml::Value::Table(base_child)), toml::Value::Table(overlay_child)) => {
                merge_toml_table(base_child, overlay_child);
            }
            (_, value) => {
                base.insert(key, value);
            }
        }
    }
}

/// 按点分隔键路径取 TOML 值
fn lookup_toml<'a>(table: &'a toml::Table, key: &str) -> Option<&'a toml::Value> {
    let mut parts = key.split('.');
    let mut current = table.get(parts.next()?)?;
    for part in parts {
        current = current.as_table()?.get(part)?;
    }
    Some(current)
}

/// 按点分隔键路径写 TOML 值（缺失的中间表自动创建；中间为非表值时覆盖成表）
fn set_toml_path(table: &mut toml::Table, key: &str, value: toml::Value) {
    let mut parts: Vec<&str> = key.split('.').collect();
    let Some(last) = parts.pop() else {
        return;
    };
    let mut current = table;
    for part in parts {
        let entry = current
            .entry(part.to_string())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        if !entry.is_table() {
            *entry = toml::Value::Table(toml::Table::new());
        }
        if let Some(child) = entry.as_table_mut() {
            current = child;
        } else {
            return;
        }
    }
    current.insert(last.to_string(), value);
}

/// 当前生效的枚举档位：全部 `probe` 键值匹配才命中；无命中返回 `None`（自定义）
fn current_choice<'a>(choices: &'a [OnlineChoiceSpec], effective: &toml::Table) -> Option<&'a OnlineChoiceSpec> {
    choices.iter().find(|choice| {
        choice
            .probe
            .iter()
            .all(|entry| lookup_toml(effective, entry.key).is_some_and(|value| entry.value.matches(value)))
    })
}

/// 主菜单选项
#[derive(Clone, Copy)]
enum Item {
    /// 在线模式：长驻监听真机帧
    Online,
    /// 在线运行设置子菜单（仅 `online_options` 非空时出现）
    Settings,
    /// 另开窗口拉起同伴程序
    Blackboard,
    /// 同伴程序通道只读体检
    Check,
    /// 进入更新子菜单
    Updates,
    /// 退出启动器
    Quit,
}

/// 主菜单条目（更新项后缀按自检结论拼；有运行设置时插入运行设置项）
fn main_menu(config: &LauncherConfig, up: &startup::Status, settings: Option<&SettingsState>) -> Vec<Choice<Item>> {
    let updates = match up.pending_count() {
        0 => "更新与插件（联网）".to_string(),
        count => format!("更新与插件（联网） · {count} 项可更新"),
    };
    let mut entries = Vec::with_capacity(6);
    entries.push(("在线模式（默认，回车）".to_string(), Item::Online));
    if let Some(state) = settings {
        let summary = state.summary(config.online_options);
        entries.push((format!("运行设置（{summary}）"), Item::Settings));
    }
    entries.push(("启动小黑板".to_string(), Item::Blackboard));
    entries.push(("检查小黑板连接".to_string(), Item::Check));
    entries.push((updates, Item::Updates));
    entries.push(("退出".to_string(), Item::Quit));
    numbered(entries)
}

/// 运行设置子菜单选项
#[derive(Clone, Copy)]
enum SettingItem {
    /// 第 `index` 组运行选项
    Option(usize),
    /// 返回主菜单
    Back,
}

/// 运行设置子菜单条目（当前值取默认层 + 覆盖层的生效值）
fn settings_entries(config: &LauncherConfig, state: &SettingsState) -> Vec<Choice<SettingItem>> {
    let options = config.online_options;
    let mut entries: Vec<(String, SettingItem)> = Vec::with_capacity(options.len() + 1);
    for (index, opt) in options.iter().enumerate() {
        let (_, full) = state.current(opt);
        entries.push((format!("{}：{full}", opt.label), SettingItem::Option(index)));
    }
    entries.push(("返回主菜单".to_string(), SettingItem::Back));
    numbered(entries)
}

/// 更新子菜单选项：每个数据频道一项，另加只读检查、程序更新与返回
#[derive(Clone, Copy)]
enum UpdateItem {
    /// 重跑一次只读自检，刷新头部与后缀
    Check,
    /// 第 `index` 个数据频道
    Data(usize),
    /// 程序频道（整包更新程序本体）
    Program,
    /// 回主菜单
    Back,
}

/// 更新子菜单条目（顺序：检查 → 各数据频道 → 程序 → 返回）
fn update_entries(config: &LauncherConfig, up: &startup::Status) -> Vec<Choice<UpdateItem>> {
    let mut entries: Vec<(String, UpdateItem)> = Vec::with_capacity(config.channels.len() + 3);
    entries.push(("检查更新（只读，刷新状态）".to_string(), UpdateItem::Check));
    for (index, spec) in config.channels.iter().enumerate() {
        let suffix = if up.channel_pending(index) { " · 有更新" } else { "" };
        entries.push((format!("更新 {}{suffix}", spec.label), UpdateItem::Data(index)));
    }
    let suffix = if up.program_pending() { " · 有更新" } else { "" };
    entries.push((format!("更新程序本体{suffix}"), UpdateItem::Program));
    entries.push(("返回主菜单".to_string(), UpdateItem::Back));
    numbered(entries)
}

/// 头部信息：标题分隔线长度（列）
const SEPARATOR_COLS: usize = 46;
/// 头部信息：标签列显示宽度（4 个全角字 + 2 列间隔）
const LABEL_COLS: usize = 10;

/// 启动器入口：控制台能力准备 → 路径解析 → 菜单循环
pub(crate) fn run(config: &LauncherConfig) -> ExitCode {
    let paint = Paint::new(console::setup());
    console::set_title(&format!("{} v{}", config.brand.window_title, config.brand.version));

    let paths = match resolve_paths(config) {
        Ok(paths) => paths,
        Err(err) => {
            eprintln!("启动失败：{err}");
            pause("按回车关闭…");
            return ExitCode::FAILURE;
        }
    };
    program::startup(config, &paths.install_dir);
    let mut update = startup::run(&paths, &paint, config);
    menu_loop(config, &paths, &paint, &mut update)
}

/// 解析安装根、启动时 cwd、核心 exe 与游戏根
fn resolve_paths(config: &LauncherConfig) -> Result<Paths> {
    let exe = std::env::current_exe()?;
    let install_dir = exe
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "取不到启动器所在目录"))?;
    let launch_cwd = std::env::current_dir()?;
    let core_exe = install_dir
        .join(config.app.core_dir)
        .join(platform_exe(config.app.core_exe_stem));
    let ura_exe = install_dir.join(platform_exe(config.app.companion_exe_stem));
    let game_root = find_game_root(&launch_cwd, &install_dir, config);
    Ok(Paths {
        install_dir,
        core_exe,
        ura_exe,
        game_root,
    })
}

/// 同伴程序插件目录：`<root>/<便携目录>/<插件父层>/<插件名>`
fn plugin_dir(root: &Path, config: &LauncherConfig) -> PathBuf {
    root.join(config.layout.portable_dir)
        .join(config.layout.plugin_parent)
        .join(config.layout.plugin_name)
}

/// 游戏根解析：启动时 cwd 优先，其次安装根；两处都没有返回 `None`
fn find_game_root(launch_cwd: &Path, install_dir: &Path, config: &LauncherConfig) -> Option<PathBuf> {
    [launch_cwd, install_dir]
        .into_iter()
        .find(|root| plugin_dir(root, config).is_dir())
        .map(Path::to_path_buf)
}

/// 核心 CLI 版本（`--version`）；取不到时显示「未知」
fn core_version(paths: &Paths) -> String {
    match Command::new(&paths.core_exe)
        .current_dir(&paths.install_dir)
        .arg("--version")
        .output()
    {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if text.is_empty() { "未知".to_string() } else { text }
        }
        _ => "未知".to_string(),
    }
}

/// 主菜单循环：头部只读信息 + 在线 / 运行设置 / 小黑板 / 体检 / 更新子菜单 / 退出
fn menu_loop(config: &LauncherConfig, paths: &Paths, paint: &Paint, up: &mut startup::Status) -> ExitCode {
    let core_ver = core_version(paths);
    let mut settings = SettingsState::load(&paths.install_dir, config);
    let mut first = true;
    loop {
        // 每次操作回到菜单前清屏，避免上一轮输出堆叠
        if !first {
            paint.clear();
        }
        first = false;
        if let Some(state) = settings.as_mut() {
            state.refresh();
        }
        print_header(config, paths, paint, &core_ver, up, settings.as_ref());
        let choices = main_menu(config, up, settings.as_ref());
        let Some(item) = choose("请选择", &choices) else {
            return ExitCode::SUCCESS;
        };
        match item {
            Item::Online => {
                if let Err(err) = run_online(config, paths) {
                    eprintln!("在线模式：{err}");
                }
                pause("按回车返回菜单…");
            }
            Item::Settings => {
                if let Some(state) = settings.as_mut() {
                    settings_menu(config, paint, state);
                }
            }
            Item::Blackboard => {
                if let Err(err) = run_blackboard(config, paths) {
                    eprintln!("小黑板：{err}");
                    pause("按回车返回菜单…");
                }
            }
            Item::Check => {
                if let Err(err) = check_channel(config, paths) {
                    eprintln!("体检：{err}");
                }
                pause("按回车返回菜单…");
            }
            Item::Updates => update_menu(config, paths, paint, up),
            Item::Quit => return ExitCode::SUCCESS,
        }
    }
}

/// 运行设置子菜单：直接改写安装根的 TOML 覆盖层，持久保存（下次启动仍生效）
fn settings_menu(config: &LauncherConfig, paint: &Paint, state: &mut SettingsState) {
    let options = config.online_options;
    let mut first = true;
    loop {
        if !first {
            paint.clear();
        }
        first = false;
        state.refresh();
        println!();
        println!(
            "{}",
            paint.bold(&format!(
                "运行设置（写入安装目录的 {}，下次启动仍生效）",
                config.settings_file
            ))
        );
        println!("{}", paint.dim(&"─".repeat(SEPARATOR_COLS)));
        info_row("当前配置", &state.summary(options));
        println!();
        let entries = settings_entries(config, state);
        let Some(item) = choose("运行设置", &entries) else {
            return;
        };
        match item {
            SettingItem::Back => return,
            SettingItem::Option(opt_idx) => {
                let Some(opt) = options.get(opt_idx) else {
                    continue;
                };
                match &opt.kind {
                    OnlineSettingKind::Choice(choices) => {
                        if choices.is_empty() {
                            continue;
                        }
                        let mut sub: Vec<(String, Option<usize>)> = choices
                            .iter()
                            .enumerate()
                            .map(|(idx, choice)| (choice.label.to_string(), Some(idx)))
                            .collect();
                        sub.push(("返回".to_string(), None));
                        let sub_choices = numbered(sub);
                        if let Some(Some(picked)) = choose(opt.label, &sub_choices)
                            && let Some(choice) = choices.get(picked)
                            && let Err(err) = state.save_writes(choice.writes)
                        {
                            eprintln!("保存运行设置失败：{err}");
                        }
                    }
                    OnlineSettingKind::Integer { key, min, max, default, .. } => {
                        let current = state.int_value(key, *default);
                        if let Some(value) = prompt_integer(opt.label, current, *min, *max)
                            && let Err(err) = state.save_writes(&[SettingEntry {
                                key,
                                value: SettingValue::Int(value),
                            }])
                        {
                            eprintln!("保存运行设置失败：{err}");
                        }
                    }
                }
            }
        }
    }
}

/// 整数设置输入：TTY 用文本框（默认当前值），非 TTY 读一行；返回 `None` = 取消 / 不修改
fn prompt_integer(label: &str, current: i64, min: i64, max: i64) -> Option<i64> {
    if !io::stdin().is_terminal() {
        loop {
            print!("{label}（{min}..={max}，当前 {current}，回车保持不变）：");
            let _ = io::stdout().flush();
            let mut line = String::new();
            match io::stdin().read_line(&mut line) {
                Ok(0) | Err(_) => return None,
                Ok(_) => {}
            }
            let answer = line.trim();
            if answer.is_empty() {
                return Some(current);
            }
            match answer.parse::<i64>() {
                Ok(value) if (min..=max).contains(&value) => return Some(value),
                _ => println!("请输入 {min}..={max} 之间的整数。"),
            }
        }
    }
    let default = current.to_string();
    let answer = inquire::Text::new(&format!("{label}（{min}..={max}）"))
        .with_default(&default)
        .prompt()
        .ok()?;
    match answer.trim().parse::<i64>() {
        Ok(value) if (min..=max).contains(&value) => Some(value),
        _ => {
            println!("输入无效：需要 {min}..={max} 之间的整数。");
            None
        }
    }
}

/// 更新子菜单：每项只跑自己的频道；动作返回后重跑自检刷新头部与后缀
fn update_menu(config: &LauncherConfig, paths: &Paths, paint: &Paint, up: &mut startup::Status) {
    let mut first = true;
    loop {
        if !first {
            paint.clear();
        }
        first = false;
        print_update_header(config, paint, up);
        let choices = update_entries(config, up);
        let Some(item) = choose("更新", &choices) else {
            return;
        };
        match item {
            UpdateItem::Back => return,
            // 只读检查：不打印、不确认，直接重跑自检刷新状态
            UpdateItem::Check => {
                *up = startup::run(paths, paint, config);
                continue;
            }
            UpdateItem::Program => {
                if let Err(err) = program::run(paths, paint, config) {
                    eprintln!("更新程序：{err}");
                }
            }
            UpdateItem::Data(index) => {
                let Some(spec) = config.channels.get(index) else {
                    continue;
                };
                if let Err(err) = update::run(paths, paint, spec, config) {
                    eprintln!("更新 {}：{err}", spec.label);
                }
            }
        }
        pause("按回车返回更新菜单…");
        // 动作后重跑自检：让头部的「更新」行与菜单后缀反映最新状态
        *up = startup::run(paths, paint, config);
    }
}

/// 更新子菜单头：标题 + 分隔线 + 当前自检结论
fn print_update_header(config: &LauncherConfig, paint: &Paint, up: &startup::Status) {
    println!();
    println!("{}", paint.bold("更新与插件"));
    println!("{}", paint.dim(&"─".repeat(SEPARATOR_COLS)));
    info_row("状态", &up.summary(paint, config));
    println!();
}

/// 头部信息：标题 + 分隔线 + 只读状态（标签列按显示宽度对齐）
fn print_header(
    config: &LauncherConfig,
    paths: &Paths,
    paint: &Paint,
    core_ver: &str,
    up: &startup::Status,
    settings: Option<&SettingsState>,
) {
    let ura_ok = paths.ura_exe.is_file();
    let plugin_ok = paths
        .game_root
        .as_deref()
        .is_some_and(|root| plugin_dir(root, config).is_dir());
    println!();
    println!(
        "{}",
        paint.bold(&format!("{} · v{}", config.brand.header_title, config.brand.version))
    );
    println!("{}", paint.dim(&"─".repeat(SEPARATOR_COLS)));
    info_row("安装目录", &paths.install_dir.display().to_string());
    info_row(
        "游戏根",
        &match &paths.game_root {
            Some(root) => root.display().to_string(),
            None => paint.red(&format!("未找到（需要含 {} 的游戏根）", config.layout.portable_dir)),
        },
    );
    let (dot, text) = match (ura_ok, plugin_ok) {
        (true, true) => (paint.green("●"), "程序在位 · 插件目录就绪"),
        (true, false) => (paint.yellow("●"), "程序在位 · 插件目录未找到"),
        (false, true) => (paint.red("○"), "程序缺失 · 插件目录就绪"),
        (false, false) => (paint.red("○"), "程序缺失 · 插件目录未找到"),
    };
    info_row("小黑板", &format!("{dot} {text}"));
    let core_exe_name = paths
        .core_exe
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let core_rel = if config.app.core_dir.is_empty() {
        core_exe_name
    } else {
        format!("{}/{core_exe_name}", config.app.core_dir)
    };
    info_row(
        "核心程序",
        &if paths.core_exe.is_file() {
            format!("{} {core_rel} · {core_ver}", paint.green("●"))
        } else {
            format!("{} {core_rel} 缺失", paint.red("○"))
        },
    );
    info_row("更新", &up.summary(paint, config));
    if let Some(state) = settings {
        info_row("运行配置", &state.summary(config.online_options));
    }
    println!();
}

/// 头部信息行：标签按显示宽度补齐到 `LABEL_COLS` 列
fn info_row(label: &str, value: &str) {
    let pad = LABEL_COLS.saturating_sub(display_width(label));
    println!("{label}{}{value}", " ".repeat(pad));
}

/// 终端显示宽度：全角 / 宽字符按 2 列计，只用于头部标签对齐
fn display_width(text: &str) -> usize {
    text.chars().map(|ch| if is_wide(ch) { 2 } else { 1 }).sum()
}

/// 是否宽字符（CJK / 假名 / 全角标点 / 常用 emoji）
fn is_wide(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3041..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA000..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE6F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1F64F
            | 0x1F900..=0x1F9FF
            | 0x20000..=0x3FFFD
    )
}

/// 读取一次菜单选择；`None` 表示结束程序 / 返回上级
fn choose<T: Copy>(title: &str, choices: &[Choice<T>]) -> Option<T> {
    if !io::stdin().is_terminal() {
        return choose_plain(choices);
    }
    let labels: Vec<&str> = choices.iter().map(|choice| choice.label.as_str()).collect();
    match Select::new(title, labels).prompt() {
        Ok(choice) => choices.iter().find(|item| item.label == choice).map(|item| item.value),
        // 取消（ESC / Ctrl+C）、非 TTY 或其它 inquire 错误一律退出，不空转。
        Err(_) => None,
    }
}

/// 非 TTY（管道 / 重定向）兜底：编号输入，供脚本调用与自动化验证
fn choose_plain<T: Copy>(choices: &[Choice<T>]) -> Option<T> {
    loop {
        for choice in choices {
            println!("  {}. {}", choice.key, choice.label);
        }
        print!("请选择：");
        let _ = io::stdout().flush();
        let mut line = String::new();
        // EOF（0 字节）必须和「用户按回车」区分开，否则管道场景会无限循环。
        match io::stdin().read_line(&mut line) {
            Ok(0) | Err(_) => return None,
            Ok(_) => {}
        }
        let answer = line.trim().to_ascii_lowercase();
        if answer.is_empty() {
            return choices.first().map(|choice| choice.value);
        }
        if answer == "q" {
            return None;
        }
        if let Some(choice) = choices.iter().find(|choice| choice.key == answer) {
            return Some(choice.value);
        }
        let keys: Vec<&str> = choices.iter().map(|choice| choice.key.as_str()).collect();
        println!("无此选项，请输入 {}。", keys.join(" / "));
    }
}

/// 在线模式：装配 `<核心程序> <在线子命令> --root <game_root>`，cwd 必须是安装根
///
/// 运行设置由核心从 cwd 的覆盖层 `<settings_file>` 读取；启动器不再透传命令行参数。
fn run_online(config: &LauncherConfig, paths: &Paths) -> Result<()> {
    let root = paths.game_root.as_deref().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "未找到同伴程序目录：请在含 {} 的游戏根目录下启动，或检查插件是否安装",
                config.layout.portable_dir
            ),
        )
    })?;
    if !paths.core_exe.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("核心程序不存在：{}（请检查发布包完整性）", paths.core_exe.display()),
        )
        .into());
    }
    println!();
    println!(
        "启动：{} {} --root {}",
        paths.core_exe.display(),
        config.app.online_subcommand,
        root.display()
    );
    if config.settings_file.is_empty() {
        println!("（长驻监听真机帧；Ctrl+C 结束）");
    } else {
        println!(
            "（长驻监听真机帧；Ctrl+C 结束。运行设置读自安装目录的 {}）",
            config.settings_file
        );
    }
    let status = Command::new(&paths.core_exe)
        .current_dir(&paths.install_dir)
        .arg(config.app.online_subcommand)
        .arg("--root")
        .arg(root)
        .status()?;
    match status.code() {
        Some(code) => println!("核心程序退出码：{code}"),
        None => println!("核心程序被信号终止"),
    }
    if !status.success() {
        println!("非正常退出；请确认游戏根目录与插件目录是否正确。");
    }
    Ok(())
}

/// 小黑板：同目录 URA 另开控制台窗口拉起，不等待（它要与在线模式同时常驻）
fn run_blackboard(config: &LauncherConfig, paths: &Paths) -> Result<()> {
    let exe = &paths.ura_exe;
    if !exe.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "同伴程序不存在：{}（发布包应与 {} 放在同一目录）",
                exe.display(),
                platform_exe(config.app.launcher_exe_stem)
            ),
        )
        .into());
    }
    spawn_detached(exe, &paths.install_dir)?;
    println!();
    println!("已在新窗口启动小黑板：{}", exe.display());
    println!("  1. 在该窗口点「启动」，确认监听地址与端口（默认 4693）");
    println!("  2. 回到本窗口选「在线模式」，再打开游戏");
    println!("  3. 结束小黑板用 Ctrl+C");
    println!("（工作目录沿用小黑板自身设置：exe 旁有 .portable 即便携模式）");
    Ok(())
}

/// 独立控制台启动：TUI 抢占终端，且父进程不能等它退出
#[cfg(windows)]
fn spawn_detached(exe: &Path, dir: &Path) -> io::Result<()> {
    use std::os::windows::process::CommandExt;
    /// 新开一个控制台窗口（不继承本进程的 stdin / stdout）
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    Command::new(exe)
        .current_dir(dir)
        .creation_flags(CREATE_NEW_CONSOLE)
        .spawn()
        .map(|_| ())
}

/// 非 Windows 无控制台窗口概念，只能普通启动（不等待）
#[cfg(not(windows))]
fn spawn_detached(exe: &Path, dir: &Path) -> io::Result<()> {
    Command::new(exe).current_dir(dir).spawn().map(|_| ())
}

/// 通道体检：只读检查插件目录与白名单帧新鲜度，不启动子进程、不写文件
fn check_channel(config: &LauncherConfig, paths: &Paths) -> Result<()> {
    let root = paths
        .game_root
        .as_deref()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "未找到游戏根目录，无法体检"))?;
    let dir = plugin_dir(root, config);
    println!();
    println!("插件目录：{}", dir.display());
    if !dir.is_dir() {
        println!("结论：目录缺失 —— 检查游戏根目录与转发插件是否安装并产生过帧。");
        return Ok(());
    }
    let mut frames: Vec<(String, SystemTime)> = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_frame_name(&name, config) {
            frames.push((name, entry.metadata()?.modified()?));
        }
    }
    if frames.is_empty() {
        println!("结论：目录存在但没有白名单帧 —— 可能还没开始育成，或插件尚未写出。");
        println!(
            "（白名单：{} 与 {}<id>{}）",
            config.frames.this_turn, config.frames.game_prefix, config.frames.final_score_suffix
        );
        return Ok(());
    }
    frames.sort_by_key(|frame| std::cmp::Reverse(frame.1));
    let (name, latest) = frames.first().ok_or_else(|| io::Error::other("帧列表为空"))?;
    let age = match SystemTime::now().duration_since(*latest) {
        Ok(duration) => duration,
        Err(_) => Duration::ZERO,
    };
    let fresh = config.checks.fresh_secs;
    println!("白名单帧数：{}", frames.len());
    println!("最近一帧：{name}（{} 秒前）", age.as_secs());
    if age.as_secs() <= fresh {
        println!("结论：最近 {fresh} 秒内有写入，通道近期活跃。");
    } else {
        println!("结论：超过 {fresh} 秒没有新帧 —— 可能未在育成中，或插件已停止输出。");
    }
    println!("说明：文件时间只证明「曾被写过」，不代表插件此刻在线；停在育成界面时可能误报。");
    Ok(())
}

/// 是否属于引擎实时通道白名单（口径见引擎 `channel.rs:98-114`）
fn is_frame_name(name: &str, config: &LauncherConfig) -> bool {
    if name == config.frames.this_turn {
        return true;
    }
    let Some(id) = name
        .strip_prefix(config.frames.game_prefix)
        .and_then(|rest| rest.strip_suffix(config.frames.final_score_suffix))
    else {
        return false;
    };
    !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())
}

/// 停留窗口：打印提示并读一行（不调用外部 shell）
fn pause(prompt: &str) {
    print!("{prompt}");
    let _ = io::stdout().flush();
    let mut line = String::new();
    let _ = io::stdin().read_line(&mut line);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testconfig::{MATSURI, ONSEN};

    /// 测试用默认层（只含运行设置段；启动器只按 TOML 表读写，不反序列化成剧本结构）
    const MATSURI_BASE: &str = "[search]\n\
        scheme = \"race\"\n\
        search_n = 8192\n\
        threads = 0\n\
        [search.apex]\n\
        enabled = true\n\
        [search.darc]\n\
        enabled = false\n\
        [search.sau]\n\
        enabled = false\n\
        [p90]\n\
        enabled = true\n\
        mode = \"balanced\"\n";

    /// 测试用生效视图：直接给出合并后的 TOML 文本（不读盘）
    fn state_from(effective_text: &str) -> SettingsState {
        SettingsState::from_effective_text(effective_text).expect("测试生效表应为合法 TOML")
    }

    /// 测试临时根：放测试二进制旁边（target 内可写），沙箱下系统临时目录不可写
    fn temp_base() -> PathBuf {
        std::env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(Path::to_path_buf))
            .map_or_else(std::env::temp_dir, |path| path.join("tmp-tests"))
    }

    /// 测试落盘目录：建临时安装目录并写入默认层（可选覆盖层文本）
    fn temp_install(tag: &str, overlay: Option<&str>) -> PathBuf {
        let dir = temp_base().join(format!("umaai_launcher_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("data")).expect("建临时安装目录");
        std::fs::write(dir.join("data").join("matsuri_config.toml"), MATSURI_BASE).expect("写默认层");
        if let Some(text) = overlay {
            std::fs::write(dir.join("matsuri_config.toml"), text).expect("写覆盖层");
        }
        dir
    }

    /// 主菜单：ONSEN 无运行选项保持 5 项，MATSURI 有运行选项为 6 项且第 2 项带摘要
    #[test]
    fn main_menu_labels() {
        let none = startup::Status::for_test(false, &[false; 3]);
        let labels: Vec<String> = main_menu(&ONSEN, &none, None)
            .into_iter()
            .map(|choice| choice.label)
            .collect();
        assert_eq!(labels.len(), 5);
        assert_eq!(labels[0], "在线模式（默认，回车）");
        assert_eq!(labels[3], "更新与插件（联网）");
        assert_eq!(labels[4], "退出");

        let state = state_from(MATSURI_BASE);
        let some = startup::Status::for_test(true, &[false, false, true]);
        let labels: Vec<String> = main_menu(&MATSURI, &some, Some(&state))
            .into_iter()
            .map(|choice| choice.label)
            .collect();
        assert_eq!(labels.len(), 6);
        assert_eq!(labels[0], "在线模式（默认，回车）");
        assert_eq!(labels[1], "运行设置（策略 APEX · 预警 均衡 · 预算 8192 · 线程 自动）");
        assert_eq!(labels[4], "更新与插件（联网） · 2 项可更新");
        assert_eq!(labels[5], "退出");
    }

    /// 运行设置子菜单：四项按当前生效值显示，数值项 0 带单位说明
    #[test]
    fn settings_entries_show_effective_values() {
        let state = state_from(MATSURI_BASE);
        let labels: Vec<String> = settings_entries(&MATSURI, &state)
            .into_iter()
            .map(|choice| choice.label)
            .collect();
        assert_eq!(
            labels,
            [
                "搜索策略：APEX 凸分（默认，追上限）",
                "重开预警档位：均衡（默认）：红线 50%→25%，前期低于均值就预警，后期落到后 25% 才预警",
                "搜索预算：8192",
                "线程数：0（自动）",
                "返回主菜单",
            ]
        );
    }

    /// 设置写入安装根覆盖层：联动键齐全、已有覆盖键保留、重新加载仍生效、默认层不动
    #[test]
    fn settings_writes_persist_to_install_overlay() {
        let dir = temp_install("persist", Some("[search]\npt_favor_rate = 1.0\n"));
        let mut state = SettingsState::load(&dir, &MATSURI).expect("运行设置应启用");
        assert_eq!(
            state.summary(MATSURI.online_options),
            "策略 APEX · 预警 均衡 · 预算 8192 · 线程 自动"
        );

        let OnlineSettingKind::Choice(strategies) = &MATSURI.online_options[0].kind else {
            panic!("第 1 项应为枚举型搜索策略");
        };
        let OnlineSettingKind::Choice(quit_modes) = &MATSURI.online_options[1].kind else {
            panic!("第 2 项应为枚举型重开预警档位");
        };
        state.save_writes(strategies[1].writes).expect("写 D-ARC");
        state.save_writes(quit_modes[2].writes).expect("写激进重开预警");
        state
            .save_writes(&[SettingEntry {
                key: "search.search_n",
                value: SettingValue::Int(4096),
            }])
            .expect("写搜索预算");
        state
            .save_writes(&[SettingEntry {
                key: "search.threads",
                value: SettingValue::Int(16),
            }])
            .expect("写线程数");
        assert_eq!(
            state.summary(MATSURI.online_options),
            "策略 D-ARC · 预警 激进 · 预算 4096 · 线程 16"
        );

        let text = std::fs::read_to_string(dir.join("matsuri_config.toml")).expect("覆盖层应已写入");
        let overlay: toml::Table = text.parse().expect("覆盖层应为合法 TOML");
        assert_eq!(
            lookup_toml(&overlay, "search.scheme").and_then(toml::Value::as_str),
            Some("race")
        );
        assert_eq!(
            lookup_toml(&overlay, "search.apex.enabled").and_then(toml::Value::as_bool),
            Some(false)
        );
        assert_eq!(
            lookup_toml(&overlay, "search.darc.enabled").and_then(toml::Value::as_bool),
            Some(true)
        );
        assert_eq!(
            lookup_toml(&overlay, "p90.mode").and_then(toml::Value::as_str),
            Some("aggressive")
        );
        assert_eq!(
            lookup_toml(&overlay, "search.threads").and_then(toml::Value::as_integer),
            Some(16)
        );
        assert_eq!(
            lookup_toml(&overlay, "search.pt_favor_rate").and_then(toml::Value::as_float),
            Some(1.0),
            "覆盖层里已有的其他键应保留"
        );
        let base_text = std::fs::read_to_string(dir.join("data").join("matsuri_config.toml")).expect("默认层仍在");
        assert_eq!(base_text, MATSURI_BASE, "默认层不得被启动器改写");

        let again = SettingsState::load(&dir, &MATSURI).expect("模拟下次启动重新加载");
        assert_eq!(
            again.summary(MATSURI.online_options),
            "策略 D-ARC · 预警 激进 · 预算 4096 · 线程 16"
        );

        state
            .save_writes(&[SettingEntry {
                key: "search.threads",
                value: SettingValue::Int(0),
            }])
            .expect("线程改回自动");
        assert!(state.summary(MATSURI.online_options).contains("线程 自动"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 无运行设置（ONSEN）或覆盖层文件缺失时：入口隐藏 / 显示默认值
    #[test]
    fn settings_disabled_or_missing_overlay() {
        let dir = temp_install("missing", None);
        assert!(
            SettingsState::load(&dir, &ONSEN).is_none(),
            "online_options 为空时隐藏入口"
        );
        let state = SettingsState::load(&dir, &MATSURI).expect("覆盖层缺失仍显示默认值");
        assert_eq!(
            state.summary(MATSURI.online_options),
            "策略 APEX · 预警 均衡 · 预算 8192 · 线程 自动"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 更新子菜单只在对应频道待更新时追加后缀，标签来自频道表
    #[test]
    fn update_menu_labels() {
        let some = startup::Status::for_test(true, &[false, true, false]);
        let choices = update_entries(&MATSURI, &some);
        assert_eq!(choices[0].label, "检查更新（只读，刷新状态）");
        assert_eq!(choices[1].label, "更新 AI 数据");
        assert_eq!(choices[2].label, "更新 小黑板数据 · 有更新");
        assert_eq!(choices[3].label, "更新 小黑板插件");
        assert_eq!(choices[4].label, "更新程序本体 · 有更新");
        assert_eq!(choices[5].label, "返回主菜单");
    }

    /// 编号：ONSEN 主菜单 1–4/0，MATSURI 主菜单 1–5/0，更新子菜单 1–5/0（非 TTY 脚本依赖它）
    #[test]
    fn menu_keys() {
        let up = startup::Status::for_test(false, &[false; 3]);
        let onsen_main = main_menu(&ONSEN, &up, None);
        let onsen_keys: Vec<&str> = onsen_main.iter().map(|choice| choice.key.as_str()).collect();
        assert_eq!(onsen_keys, ["1", "2", "3", "4", "0"]);

        let state = state_from(MATSURI_BASE);
        let matsuri_main = main_menu(&MATSURI, &up, Some(&state));
        let matsuri_keys: Vec<&str> = matsuri_main.iter().map(|choice| choice.key.as_str()).collect();
        assert_eq!(matsuri_keys, ["1", "2", "3", "4", "5", "0"]);

        let update = update_entries(&MATSURI, &up);
        let keys: Vec<&str> = update.iter().map(|choice| choice.key.as_str()).collect();
        assert_eq!(keys, ["1", "2", "3", "4", "5", "0"]);
    }

    /// 第二套虚构配置（onsen）：菜单项与编号随频道表变化，不依赖骏大祭常量
    #[test]
    fn second_config_drives_menu() {
        let up = startup::Status::for_test(false, &[true, false]);
        let choices = update_entries(&ONSEN, &up);
        assert_eq!(choices.len(), 5);
        assert_eq!(choices[1].label, "更新 温泉数据 · 有更新");
        assert_eq!(choices[2].label, "更新 温泉资源");
        assert_eq!(choices[3].label, "更新程序本体");
        assert_eq!(choices[4].label, "返回主菜单");
        let keys: Vec<&str> = choices.iter().map(|choice| choice.key.as_str()).collect();
        assert_eq!(keys, ["1", "2", "3", "4", "0"]);
    }

    /// 帧白名单跟随配置：换剧本改帧名，判定同源
    #[test]
    fn frame_whitelist_follows_config() {
        assert!(is_frame_name("thisTurn.json", &MATSURI));
        assert!(is_frame_name("game12_finalScore.json", &MATSURI));
        assert!(!is_frame_name("game12.json", &MATSURI));
        assert!(is_frame_name("turn.json", &ONSEN));
        assert!(!is_frame_name("thisTurn.json", &ONSEN));
    }
}
