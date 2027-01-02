//! 启动器配置：剧本在编译期以常量注入品牌、可执行文件名、目录布局、更新源与频道表。
//!
//! 全部用 `'static` 借用：启动器只读配置，不做运行期合并。逐条交互文案暂用样例默认值；
//! 需要多剧本共存时再把文案并入配置。

/// 品牌与版本（窗口标题 / 头部标题）
#[derive(Debug, Clone, Copy)]
pub struct BrandConfig {
    /// 窗口标题前段（后接 ` v{version}`）
    pub window_title: &'static str,
    /// 头部标题
    pub header_title: &'static str,
    /// 启动器版本（显式注入，不能用引擎 crate 的 `CARGO_PKG_VERSION`）
    pub version: &'static str,
}

/// 可执行文件命名与子命令契约
#[derive(Debug, Clone, Copy)]
pub struct AppConfig {
    /// 启动器本体文件名（不含扩展名）
    pub launcher_exe_stem: &'static str,
    /// 核心 CLI 文件名（不含扩展名，位于 `core_dir`）
    pub core_exe_stem: &'static str,
    /// 核心 CLI 相对安装根的子目录
    pub core_dir: &'static str,
    /// 小黑板可执行文件名（不含扩展名，与启动器同目录）
    pub companion_exe_stem: &'static str,
    /// 在线模式子命令
    pub online_subcommand: &'static str,
}

/// 游戏与插件目录布局
#[derive(Debug, Clone, Copy)]
pub struct LayoutConfig {
    /// 数据目录名（`ai_data` 频道落地处）
    pub data_dir: &'static str,
    /// 游戏根下的便携目录名
    pub portable_dir: &'static str,
    /// 插件输出目录的中间层
    pub plugin_parent: &'static str,
    /// 小黑板插件目录名
    pub plugin_name: &'static str,
}

/// 帧文件名契约（与引擎 `protocol::channel` 对齐）
#[derive(Debug, Clone, Copy)]
pub struct FramesConfig {
    /// 回合帧固定名
    pub this_turn: &'static str,
    /// 终局帧后缀
    pub final_score_suffix: &'static str,
    /// 终局帧前缀（后接纯数字局号）
    pub game_prefix: &'static str,
}

/// 自检参数
#[derive(Debug, Clone, Copy)]
pub struct ChecksConfig {
    /// 跳过联网自检的环境变量
    pub disable_env: &'static str,
    /// 「近期活跃」判定窗口（秒）
    pub fresh_secs: u64,
    /// 连接超时（秒）
    pub connect_timeout_secs: u64,
    /// 总超时（秒）
    pub total_timeout_secs: u64,
    /// 明细裁剪宽度（字符）
    pub detail_chars: usize,
}

/// 更新源
#[derive(Debug, Clone, Copy)]
pub struct SourceConfig {
    /// 源基址（各频道清单为 `<base>/<id>/update.json`）
    pub base_url: &'static str,
    /// 共用请求头
    pub headers: &'static [(&'static str, &'static str)],
}

/// 频道落地位置
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelDest {
    /// 安装根 `data/`
    Data,
    /// 游戏根 `.portable/`
    Portable,
}

/// 频道包内文件白名单口径
#[derive(Debug, Clone, Copy)]
pub enum ChannelGuard {
    /// 清单文件集合必须与给定集合严格相等
    ExactSet(&'static [&'static str]),
    /// 只允许根目录下指定扩展名的文件
    RootExt(&'static str),
    /// 只允许指定子目录下的单层文件（指定扩展名）+ 根目录指定文件
    SubdirZip {
        /// 子目录名（不含分隔符）
        dir: &'static str,
        /// 子目录内允许的扩展名
        ext: &'static str,
        /// 允许落在根目录的固定文件名
        root_files: &'static [&'static str],
    },
}

/// 一个远端频道
#[derive(Debug, Clone, Copy)]
pub struct ChannelSpec {
    /// 频道 id（同时是远端目录名）
    pub id: &'static str,
    /// 显示名
    pub label: &'static str,
    /// 落地位置
    pub dest: ChannelDest,
    /// 白名单口径
    pub guard: ChannelGuard,
    /// 是否用本地清单（`LauncherConfig::schema_manifest`）的 schema 版本门控
    pub schema_gated: bool,
    /// 已安装版本标记文件名（相对落地目录）；`Latest` 时优先显示本地版本
    pub local_version: Option<&'static str>,
}

/// 程序更新频道
#[derive(Debug, Clone, Copy)]
pub struct ProgramConfig {
    /// 远端频道目录名
    pub channel: &'static str,
    /// 清单协议版本
    pub protocol: u32,
    /// 包内文件白名单（字典序；清单必须与它严格相等）
    pub files: &'static [&'static str],
    /// 启动器本体在包内的相对路径
    pub launcher_rel: &'static str,
    /// 核心程序在包内的相对路径
    pub core_rel: &'static str,
    /// 允许的签名证书指纹
    pub thumbprints: &'static [&'static str],
    /// 更新完成后由新进程读取的标记环境变量
    pub updated_env: &'static str,
    /// 解压与下载的临时根（相对安装根）
    pub work_root: &'static str,
    /// 程序频道在临时根下的子目录
    pub temp_dir: &'static str,
}

/// 运行设置写入 TOML 覆盖层的一个标量值
#[derive(Debug, Clone, Copy)]
pub enum SettingValue {
    /// 字符串（如 `"race"` / `"conservative"`）
    Str(&'static str),
    /// 整数（如 8192 / 0）
    Int(i64),
    /// 布尔（如 true / false）
    Bool(bool),
}

impl SettingValue {
    /// 转成写入覆盖层的 TOML 值
    pub(crate) fn to_toml(self) -> toml::Value {
        match self {
            Self::Str(value) => toml::Value::String(value.to_string()),
            Self::Int(value) => toml::Value::Integer(value),
            Self::Bool(value) => toml::Value::Boolean(value),
        }
    }

    /// 判定从生效配置读到的 TOML 值是否等于本值（数值按同类型比较）
    pub(crate) fn matches(self, value: &toml::Value) -> bool {
        match (self, value) {
            (Self::Str(expected), toml::Value::String(actual)) => actual == expected,
            (Self::Int(expected), toml::Value::Integer(actual)) => actual == &expected,
            (Self::Bool(expected), toml::Value::Boolean(actual)) => actual == &expected,
            _ => false,
        }
    }
}

/// 运行设置写入覆盖层的一项：点分隔 TOML 键路径 → 标量值
#[derive(Debug, Clone, Copy)]
pub struct SettingEntry {
    /// 点分隔键路径（如 `search.apex.enabled`）
    pub key: &'static str,
    /// 写入的值
    pub value: SettingValue,
}

/// 枚举型设置的一个可选档位
#[derive(Debug, Clone, Copy)]
pub struct OnlineChoiceSpec {
    /// 设置子菜单中展示的完整文案
    pub label: &'static str,
    /// 主菜单与头部摘要用的简短文案
    pub short_label: &'static str,
    /// 选中该档位时写入覆盖层的键值列表（可联动多个键，如策略切换同时写 scheme / apex / darc / sau）
    pub writes: &'static [SettingEntry],
    /// 判定当前生效值是本档位的键值列表（合并后的生效配置全部匹配才命中）
    pub probe: &'static [SettingEntry],
}

/// 运行设置项的取值类型
#[derive(Debug, Clone, Copy)]
pub enum OnlineSettingKind {
    /// 枚举型：从固定档位中选一项，写入该档位的 `writes`
    Choice(&'static [OnlineChoiceSpec]),
    /// 整数型：写入单个 TOML 键；`zero_label` 为值 0 时的短文案（如「自动」；空串 = 直接显示 0）
    Integer {
        /// 点分隔键路径（如 `search.search_n`）
        key: &'static str,
        /// 取值下界（含）
        min: i64,
        /// 取值上界（含）
        max: i64,
        /// 配置文件缺失该键时的显示默认值
        default: i64,
        /// 值为 0 时的短文案（非空时摘要显示「自动」、完整文本显示「0（自动）」）
        zero_label: &'static str,
    },
}

/// 运行设置子菜单的一项（搜索策略、重开预警档位、搜索预算、线程数等）
#[derive(Debug, Clone, Copy)]
pub struct OnlineOptionSpec {
    /// 子菜单显示名（如「搜索策略」）
    pub label: &'static str,
    /// 摘要前缀（如「策略」）
    pub short: &'static str,
    /// 取值类型与写入方式
    pub kind: OnlineSettingKind,
}

/// 启动器完整配置
#[derive(Debug, Clone, Copy)]
pub struct LauncherConfig {
    /// 品牌
    pub brand: BrandConfig,
    /// 可执行文件名与子命令
    pub app: AppConfig,
    /// 目录布局
    pub layout: LayoutConfig,
    /// 帧文件名
    pub frames: FramesConfig,
    /// 自检参数
    pub checks: ChecksConfig,
    /// 更新源
    pub source: SourceConfig,
    /// 远端频道表（数据侧）
    pub channels: &'static [ChannelSpec],
    /// 本地数据清单（schema 门控源，相对安装根）
    pub schema_manifest: &'static str,
    /// 程序更新频道
    pub program: ProgramConfig,
    /// 运行设置项表（空切片 = 隐藏运行设置入口与头部配置行）
    pub online_options: &'static [OnlineOptionSpec],
    /// 运行设置写入的 TOML 覆盖层文件名（相对安装根；空串 = 不提供运行设置）
    ///
    /// 核心按「默认层 `<data_dir>/<settings_file>` + 工作目录覆盖层 `<settings_file>`」读取；
    /// 启动器只写安装根下的覆盖层，不改随程序更新下发的默认层。
    pub settings_file: &'static str,
}
