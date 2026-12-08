//! `rvb` —— rvbench 的人机双轨客户端。
//!
//! 与 `rvbench` / `rb-cli` 的关系：三者共享同一个库（本 crate），`rvb` 是**新增**入口，
//! 只提供面向日常迭代的短命令；旧的 `control` / `worker` / `validate` 组完全保留，
//! 因此既有脚本与 CI 不受影响。
//!
//! 契约约定（`DRAFT_worker-webui-and-rvb-cli-usability` §3.3）：
//! - `stdout` 只放最终结果（表格/摘要，或 `--json` 下唯一合法 JSON）；
//! - `stderr` 放 `--wait` 进度与人类错误提示；
//! - 退出码 `0` 成功 / `1` 运行期或 5xx / `2` 参数契约或预检错 / `3` 执行失败或
//!   `correct=false` / `4` 超时 / `5` 取消。
pub mod cmds;
pub mod config;
pub mod explain;
pub mod http;
pub mod render;

use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;

/// 输出格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fmt {
    Table,
    Json,
    Quiet,
}

impl Fmt {
    pub fn is_json(self) -> bool {
        matches!(self, Fmt::Json)
    }

    pub fn is_quiet(self) -> bool {
        matches!(self, Fmt::Quiet)
    }
}

#[derive(Parser, Debug)]
#[command(
    name = "rvb",
    version,
    about = "rvbench 客户端：worker 直连或 manager 控制面（stdout 只放结果）",
    after_help = "退出码：0 成功 / 1 运行期或 5xx / 2 参数契约或预检错 / 3 执行失败或 correct=false / 4 超时 / 5 取消"
)]
pub struct Cli {
    /// 目标地址；省略时用 context 的 current，再省略是 127.0.0.1:18801（worker）。
    #[arg(long, short = 'B', global = true, env = "RVB_BASE", value_name = "URL")]
    pub base: Option<String>,
    /// 临时覆盖当前 context。
    #[arg(
        long,
        short = 'c',
        global = true,
        env = "RVB_CONTEXT",
        value_name = "NAME"
    )]
    pub context: Option<String>,
    /// 强制对端角色；省略时按 /healthz 识别。
    #[arg(long, global = true, env = "RVB_MODE", value_name = "worker|manager")]
    pub mode: Option<String>,
    /// 输出格式。
    #[arg(
        long,
        global = true,
        env = "RVB_FORMAT",
        default_value = "table",
        value_name = "table|json|quiet"
    )]
    pub format: String,
    /// 等价于 --format json。
    #[arg(long, global = true)]
    pub json: bool,
    /// 单次 HTTP 超时（秒）。
    #[arg(long, global = true, env = "RVB_HTTP_TIMEOUT", default_value_t = 35)]
    pub timeout: u64,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// 多目标配置管理（告别重复 --base）。
    Context {
        #[command(subcommand)]
        action: ContextAction,
    },
    /// 一键体检：连通性 / 版本 / runtime ready / flags / context。
    Doctor,
    /// GET /healthz。
    Health,
    /// GET /capabilities（含核簇拓扑与 runtime 列表）。
    Caps,
    /// 提交前预检：本地契约 + 远端能力匹配 + 经验护栏。
    Preflight(PreflightArgs),
    /// 免手写 JSON 提交源码文件（核心高频命令）。
    Run(RunArgs),
    /// 提交现成的 JobRequest JSON。
    Submit(SubmitArgs),
    /// 任务列表。
    Jobs(JobsArgs),
    /// 单个任务详情；`--wait` 等到终态。
    Get(GetArgs),
    /// 取消任务。
    Cancel { job_id: String },
    /// 结果账本。
    Results(FilterArgs),
    /// 排行榜。
    Leaderboard(FilterArgs),
    /// 硬件指标（按簇分组；未采集时明确说明）。
    Hw { job_id: String },
    /// 本地运维端点 /flags（不进 OpenAPI）。
    Flags {
        #[command(subcommand)]
        action: FlagsAction,
    },
    /// 打印内嵌契约里的某个 schema。
    Schema {
        /// 例如 JobRequest / JobRecord / WorkerSubmission / WorkerRegistration。
        name: String,
    },
    /// 解释错误码 / 失败分类 / not-ready reason。
    Explain { key: String },
    /// L2 结构化报告（需要 2.0 反馈契约）。
    Report { job_id: String },
    /// L1 不可变存证（result.json：成绩、指纹、分簇硬件）。
    Result { job_id: String },
    /// L3 分阶段日志（需要 2.0 反馈契约）。
    Logs(LogsArgs),
    /// 发起回放（需要 2.0 反馈契约）。
    Replay(ReplayArgs),
    /// 两两作业口径校验与 delta。
    Compare {
        base_job: String,
        target_job: String,
    },
    /// 生成 shell 补全脚本。
    Completions { shell: String },
}

#[derive(Subcommand, Debug)]
pub enum ContextAction {
    /// 新增（或覆盖）一个 context 并设为当前。
    Add {
        name: String,
        #[arg(long, value_name = "URL")]
        base: String,
        #[arg(long, value_name = "worker|manager")]
        mode: Option<String>,
        #[arg(long)]
        note: Option<String>,
    },
    /// 切换当前 context。
    Use { name: String },
    /// 列出全部 context。
    List,
    /// 打印当前 context。
    Current,
    /// 删除一个 context。
    Remove { name: String },
}

#[derive(Subcommand, Debug)]
pub enum FlagsAction {
    /// 列出服务端全部 flag（动态，不写死闭集）。
    List,
    /// 查看单个 flag。
    Get { key: String },
    /// 热改一个 flag（loopback 或允许远程时）。
    Set { key: String, value: String },
    /// 清除运行期覆盖，回到配置/默认值。
    Unset { key: String },
    /// 最近的变更审计。
    Audit {
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
}

/// `run` / `preflight` 共用的作业参数。
#[derive(Args, Debug, Clone, Default)]
pub struct JobSpecArgs {
    /// runtime id，可钉版本：`triton` 或 `triton@0.3.1`。
    #[arg(long, value_name = "ID[@VER]")]
    pub runtime: Option<String>,
    /// 算子名，如 add / mm。
    #[arg(long)]
    pub op: Option<String>,
    /// 形状：`1048576` 或 `15,160,1024`（1–6 维）。
    #[arg(long)]
    pub shape: Option<String>,
    /// 数据类型。
    #[arg(long, default_value = "float32", value_name = "float32|float16")]
    pub dtype: String,
    /// 任务类型。
    #[arg(
        long,
        default_value = "correctness",
        value_name = "func|correctness|performance"
    )]
    pub kind: String,
    /// 随机种子。
    #[arg(long, default_value_t = 42)]
    pub seed: u64,
    /// 预热次数。
    #[arg(long, default_value_t = 3)]
    pub warmup: u64,
    /// 采样次数。
    #[arg(long, default_value_t = 5)]
    pub repetitions: u64,
    /// 超时；省略时 triton 默认 600，其余 180。
    #[arg(long)]
    pub timeout_secs: Option<u64>,
    /// 源码方言；省略时按扩展名推断。
    #[arg(long, value_name = "c|python|triton|mlir")]
    pub source_kind: Option<String>,
    /// 入口符号。
    #[arg(long, default_value = "candidate")]
    pub entry: String,
    /// 后端；省略时取 /capabilities.backend。
    #[arg(long)]
    pub backend: Option<String>,
    /// 执行上下文/簇（写入 attributes.lane）。
    #[arg(long)]
    pub lane: Option<String>,
    /// 任意透传属性 `k=v`，可重复。约定键：memory_tier / buffer_alignment_bytes / data_cache_policy。
    #[arg(long = "attr", value_name = "K=V")]
    pub attrs: Vec<String>,
    /// 显式开启 Pass 2 的 ROI 门控 trace（默认关闭）。需要 worker 侧策略允许。
    #[arg(long)]
    pub roi_trace: bool,
}

#[derive(Args, Debug)]
pub struct RunArgs {
    /// 候选源码文件（.c / .cpp / .py / .mlir）。
    pub file: PathBuf,
    #[command(flatten)]
    pub job: JobSpecArgs,
    /// 只做校验与能力匹配，打印将发送的 JSON，不提交。
    #[arg(long)]
    pub dry_run: bool,
    /// 把构造好的 JobRequest 写盘，便于归档复现。
    #[arg(long, value_name = "PATH")]
    pub save_job: Option<PathBuf>,
    /// 等到终态并按结果给退出码。
    #[arg(long)]
    pub wait: bool,
}

#[derive(Args, Debug)]
pub struct PreflightArgs {
    /// 已有 JobRequest JSON；省略时用命令行参数构造。
    pub file: Option<PathBuf>,
    #[command(flatten)]
    pub job: JobSpecArgs,
}

#[derive(Args, Debug)]
pub struct SubmitArgs {
    /// JobRequest（或 `{"request": ...}` 信封）JSON 文件。
    pub file: PathBuf,
    #[arg(long)]
    pub wait: bool,
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Args, Debug)]
pub struct JobsArgs {
    #[arg(long)]
    pub state: Option<String>,
    #[arg(long, default_value_t = 20)]
    pub limit: usize,
    #[arg(long)]
    pub op: Option<String>,
    #[arg(long)]
    pub runtime: Option<String>,
}

#[derive(Args, Debug)]
pub struct GetArgs {
    pub job_id: String,
    #[arg(long)]
    pub wait: bool,
}

#[derive(Args, Debug)]
pub struct FilterArgs {
    #[arg(long)]
    pub op: Option<String>,
    #[arg(long)]
    pub runtime: Option<String>,
    #[arg(long)]
    pub kind: Option<String>,
    #[arg(long, default_value_t = 20)]
    pub limit: usize,
    #[arg(long)]
    pub metric: Option<String>,
    #[arg(long = "group-by")]
    pub group_by: Option<String>,
}

#[derive(Args, Debug)]
pub struct LogsArgs {
    pub job_id: String,
    /// build | smoke | measure | observe
    #[arg(long)]
    pub stage: Option<String>,
    /// stdout | stderr | combined
    #[arg(long)]
    pub stream: Option<String>,
    #[arg(long, default_value_t = 0)]
    pub offset: usize,
    #[arg(long, default_value_t = 16384)]
    pub limit: usize,
    /// 原样输出，不加任何包装。
    #[arg(long)]
    pub raw: bool,
}

#[derive(Args, Debug)]
pub struct ReplayArgs {
    pub job_id: String,
    /// exact | latest_runtime | cross_board
    #[arg(long = "replay-mode", default_value = "exact")]
    pub replay_mode: String,
    /// cross_board 时的目标后端。
    #[arg(long)]
    pub backend: Option<String>,
    #[arg(long)]
    pub wait: bool,
}

/// 本地内嵌契约的版本号（`openapi.json` 的 `info.version`）。
///
/// 不依赖协议 crate 是否暴露同名常量：客户端自己从 `SPEC` 读一次，
/// 这样 CLI 升级契约时只需要同步 `contracts/api/openapi.json` 一个文件。
pub fn contract_version() -> &'static str {
    static VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    VERSION
        .get_or_init(|| {
            let spec: serde_json::Value =
                serde_json::from_str(rvbench_protocol::SPEC).expect("checked contract");
            spec.get("info")
                .and_then(|info| info.get("version"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown")
                .to_string()
        })
        .as_str()
}

/// `rvb` 的进程入口。错误统一在这里翻译成退出码与结构化错误体。
pub fn main() -> ! {
    let cli = Cli::parse();
    let fmt = match cli.resolve_format() {
        Ok(fmt) => fmt,
        Err(failure) => {
            eprintln!("{}", failure.render());
            std::process::exit(failure.exit);
        }
    };
    match cmds::dispatch(&cli, fmt) {
        Ok(code) => std::process::exit(code),
        Err(failure) => {
            if fmt.is_json() {
                let body = serde_json::to_string_pretty(&failure.to_json())
                    .unwrap_or_else(|_| "{\"ok\":false}".to_string());
                println!("{body}");
            } else {
                eprintln!("{}", failure.render());
            }
            std::process::exit(failure.exit);
        }
    }
}

impl Cli {
    pub fn resolve_format(&self) -> http::Outcome<Fmt> {
        if self.json {
            return Ok(Fmt::Json);
        }
        match self.format.as_str() {
            "table" => Ok(Fmt::Table),
            "json" => Ok(Fmt::Json),
            "quiet" => Ok(Fmt::Quiet),
            other => Err(http::Failure::usage(
                "FORMAT_INVALID",
                format!("`{other}` 不是 table/json/quiet"),
            )),
        }
    }

    /// 建立到目标的 HTTP 客户端。
    pub fn http(&self, fmt: Fmt) -> http::Outcome<http::Http> {
        let _ = fmt;
        let timeout = std::time::Duration::from_secs(self.timeout.max(1));
        let target = http::resolve(
            self.base.as_deref(),
            self.context.as_deref(),
            self.mode.as_deref(),
            timeout,
        )?;
        http::Http::new(target, timeout)
    }
}
