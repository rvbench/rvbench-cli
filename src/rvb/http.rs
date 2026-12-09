//! `rvb` 的 HTTP 层与失败契约。
//!
//! 三件事只在这里做一次，所有子命令复用：
//! 1. **目标解析**：`--base` > `--context` > 配置里的 current > 默认 `127.0.0.1:18801`；
//! 2. **模式识别**：worker 直连与 manager 控制面的信封不同，`/healthz` 是唯一真相源；
//! 3. **失败契约**：`--json` 下输出 `{ok:false,error:{code,stage,message,retryable,hint}}`，
//!    并把失败翻译成细粒度退出码（0/1/2/3/4/5）。
use std::time::Duration;

use serde_json::{Value, json};

/// 成功。
pub const EXIT_OK: i32 = 0;
/// 运行期 / 网络 / 服务端 5xx。
pub const EXIT_RUNTIME: i32 = 1;
/// 参数 / 契约 / 预检错误（客户端可修）。
pub const EXIT_USAGE: i32 = 2;
/// 作业执行失败，或 `done` 但 `correct=false`。
pub const EXIT_JOB_FAILED: i32 = 3;
/// 作业超时。
pub const EXIT_TIMEOUT: i32 = 4;
/// 作业已取消。
pub const EXIT_CANCELED: i32 = 5;

/// 一次失败：机器可读 code + 归属阶段 + 退出码。
#[derive(Debug, Clone)]
pub struct Failure {
    pub code: String,
    pub stage: &'static str,
    pub message: String,
    pub retryable: bool,
    pub hint: Option<String>,
    pub exit: i32,
    pub http_status: Option<u16>,
}

impl Failure {
    pub fn new(
        code: impl Into<String>,
        stage: &'static str,
        message: impl Into<String>,
        exit: i32,
    ) -> Self {
        Self {
            code: code.into(),
            stage,
            message: message.into(),
            retryable: exit == EXIT_RUNTIME,
            hint: None,
            exit,
            http_status: None,
        }
    }

    pub fn is_not_found(&self) -> bool {
        self.http_status == Some(404)
            || self.code == "HTTP_404"
            || self.code.eq_ignore_ascii_case("NOT_FOUND")
    }

    pub fn usage(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(code, "cli", message, EXIT_USAGE)
    }

    pub fn runtime(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(code, "http", message, EXIT_RUNTIME)
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn with_stage(mut self, stage: &'static str) -> Self {
        self.stage = stage;
        self
    }

    pub fn retryable(mut self, retryable: bool) -> Self {
        self.retryable = retryable;
        self
    }

    /// 结构化错误体（`--json` 与 `--format json` 共用）。
    pub fn to_json(&self) -> Value {
        json!({
            "ok": false,
            "error": {
                "code": self.code,
                "stage": self.stage,
                "message": self.message,
                "retryable": self.retryable,
                "hint": self.hint,
            }
        })
    }

    /// 人读错误（stderr）。
    pub fn render(&self) -> String {
        let mut text = format!("错误 [{}] {}", self.code, self.message);
        if let Some(hint) = &self.hint {
            text.push_str(&format!("\n提示：{hint}"));
        }
        text
    }
}

impl From<reqwest::Error> for Failure {
    fn from(error: reqwest::Error) -> Self {
        let stage = if error.is_connect() {
            "connect"
        } else if error.is_timeout() {
            "timeout"
        } else {
            "http"
        };
        let mut failure = Self::new(
            format!("HTTP_{}", stage.to_uppercase()),
            stage,
            error.to_string(),
            EXIT_RUNTIME,
        );
        if error.is_connect() {
            failure.hint = Some(
                "确认地址与端口（uvicorn/axum 是否在听）、防火墙与 Tailscale；再跑一次 `rvb doctor`"
                    .to_string(),
            );
        }
        failure
    }
}

impl From<serde_json::Error> for Failure {
    fn from(error: serde_json::Error) -> Self {
        Self::usage("JSON_INVALID", format!("JSON 解析失败：{error}"))
    }
}

impl From<std::io::Error> for Failure {
    fn from(error: std::io::Error) -> Self {
        Self::new("IO_ERROR", "io", error.to_string(), EXIT_RUNTIME)
    }
}

pub type Outcome<T> = Result<T, Failure>;

/// 对端角色。决定提交信封与可用路由集。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Worker,
    Manager,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Worker => "worker",
            Mode::Manager => "manager",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "worker" => Some(Mode::Worker),
            "manager" => Some(Mode::Manager),
            _ => None,
        }
    }
}

/// 解析后的目标：地址 + 模式 + 身份事实。
///
/// `health` 保存解析时顺带做的那次 `/healthz` 探测结果：它就在命令真正开始前发生，
/// 因此 `rvb health` 直接复用，不为同一个事实打两次往返。
#[derive(Debug, Clone)]
pub struct Target {
    pub base: String,
    pub mode: Mode,
    /// 模式是怎么定下来的：`flag` / `context` / `probe` / `default`。
    pub mode_source: &'static str,
    pub worker_id: Option<String>,
    pub protocol_version: Option<String>,
    pub context_name: Option<String>,
    pub health: Option<Health>,
}

/// `/healthz` 的响应摘要。
#[derive(Debug, Clone, Default)]
pub struct Health {
    pub ok: bool,
    pub service: Option<String>,
    pub protocol_version: Option<String>,
    pub worker_id: Option<String>,
    pub raw: Value,
}

/// 解析目标。按 `--base` > `--context` > `current` > 默认地址的顺序取一个候选，
/// 没有显式 `--mode` 时用 `/healthz` 识别角色。
pub fn resolve(
    base: Option<&str>,
    context: Option<&str>,
    mode: Option<&str>,
    timeout: Duration,
) -> Outcome<Target> {
    let config = crate::rvb::config::load().map_err(|message| {
        Failure::usage("CONFIG_INVALID", message)
            .with_hint("修好配置文件，或删掉它重新 `rvb context add`")
    })?;

    let (raw_base, context_name, context_mode) = if let Some(base) = base {
        (Some(base.to_string()), None, None)
    } else if let Some(name) = context {
        let entry = config.contexts.get(name).ok_or_else(|| {
            Failure::usage("CONTEXT_UNKNOWN", format!("没有名为 `{name}` 的 context")).with_hint(
                format!(
                    "已有：{}；用 `rvb context add {name} --base <URL>` 新建",
                    names(&config)
                ),
            )
        })?;
        (
            Some(entry.base.clone()),
            Some(name.to_string()),
            entry.mode.clone(),
        )
    } else if let Some(current) = &config.current {
        let entry = config.contexts.get(current);
        (
            entry.map(|entry| entry.base.clone()),
            Some(current.clone()),
            entry.and_then(|entry| entry.mode.clone()),
        )
    } else {
        (None, None, None)
    };

    let (base, from_default) = match raw_base {
        Some(base) => (base, false),
        None => ("http://127.0.0.1:18801".to_string(), true),
    };
    let base = crate::rvb::config::normalize_base(&base)
        .map_err(|message| Failure::usage("BASE_INVALID", message))?;

    let explicit_mode = match mode {
        Some(raw) => Some(Mode::parse(raw).ok_or_else(|| {
            Failure::usage("MODE_INVALID", format!("`{raw}` 不是 worker/manager"))
        })?),
        None => None,
    };

    let mut target = Target {
        base: base.clone(),
        mode: Mode::Worker,
        mode_source: "default",
        worker_id: None,
        protocol_version: None,
        context_name,
        health: None,
    };

    if let Some(flag_mode) = explicit_mode {
        target.mode = flag_mode;
        target.mode_source = "flag";
    } else if let Some(context_mode) = context_mode.as_deref().and_then(Mode::parse) {
        target.mode = context_mode;
        target.mode_source = "context";
    }

    // 探测一次：既是模式识别的唯一真相源，也顺带拿到 worker_id / protocol_version。
    // 只对默认地址（127.0.0.1:18801 = worker 直连端口）跳过：离线时也能立刻打帮助/报错，
    // 而不是先白等一次连接超时。
    if !from_default && let Ok(health) = probe_health(&base, timeout) {
        if target.mode_source == "default" {
            let manager = health.service.as_deref() == Some("rvbench-manager");
            target.mode = if manager { Mode::Manager } else { Mode::Worker };
            target.mode_source = "probe";
        }
        target.worker_id = health.worker_id.clone();
        target.protocol_version = health.protocol_version.clone();
        target.health = Some(health);
    }

    Ok(target)
}

fn names(config: &crate::rvb::config::Config) -> String {
    if config.contexts.is_empty() {
        "（空）".to_string()
    } else {
        config
            .contexts
            .keys()
            .cloned()
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// 建客户端。loopback 不走 `HTTP_PROXY`，否则本机调试会被代理拦掉。
fn build_client(base: &str, timeout: Duration) -> Outcome<reqwest::blocking::Client> {
    let loopback = reqwest::Url::parse(base)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .is_some_and(|host| matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1"));
    let builder = reqwest::blocking::Client::builder().timeout(timeout);
    let builder = if loopback {
        builder.no_proxy()
    } else {
        builder
    };
    builder.build().map_err(Failure::from)
}

/// 探测 `/healthz`。失败返回原始错误，由调用方决定是否降级。
pub fn probe_health(base: &str, timeout: Duration) -> Outcome<Health> {
    let probe_timeout = std::cmp::min(timeout, Duration::from_secs(8));
    let client = build_client(base, probe_timeout)?;
    let response = client.get(format!("{base}/healthz")).send()?;
    let status = response.status();
    let text = response.text()?;
    let raw: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(Failure::new(
            "HEALTHZ_NOT_OK",
            "doctor",
            format!("/healthz 返回 HTTP {status}：{text}"),
            EXIT_RUNTIME,
        ));
    }
    Ok(Health {
        ok: raw.get("ok").and_then(Value::as_bool).unwrap_or(false),
        service: raw
            .get("service")
            .and_then(Value::as_str)
            .map(str::to_owned),
        protocol_version: raw
            .get("protocol_version")
            .and_then(Value::as_str)
            .map(str::to_owned),
        worker_id: raw
            .get("worker_id")
            .and_then(Value::as_str)
            .map(str::to_owned),
        raw,
    })
}

/// 带目标的 HTTP 客户端。
#[derive(Debug, Clone)]
pub struct Http {
    client: reqwest::blocking::Client,
    target: Target,
    timeout: Duration,
}

impl Http {
    pub fn new(target: Target, timeout: Duration) -> Outcome<Self> {
        let client = build_client(&target.base, timeout)?;
        Ok(Self {
            client,
            target,
            timeout,
        })
    }

    pub fn target(&self) -> &Target {
        &self.target
    }

    pub fn base(&self) -> &str {
        &self.target.base
    }

    pub fn mode(&self) -> Mode {
        self.target.mode
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
        stage: &'static str,
    ) -> Outcome<Value> {
        let url = format!("{}{}", self.target.base, path);
        let mut request = self.client.request(method.clone(), &url);
        if let Some(header) = crate::auth::bearer_header(&self.target.base) {
            request = request.header("Authorization", header);
        }
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send()?;
        let status = response.status();
        let text = response.text()?;
        let value: Value = match serde_json::from_str(&text) {
            Ok(value) => value,
            Err(_) => {
                if status.is_success() {
                    return Ok(Value::String(text));
                }
                return Err(Failure::new(
                    "HTTP_NON_JSON",
                    stage,
                    format!("{method} {path} → HTTP {status}：{}", snippet(&text)),
                    exit_for_status(status.as_u16()),
                ));
            }
        };
        if status.is_success() {
            return Ok(value);
        }
        let (code, message) = match value.get("error") {
            Some(Value::Object(obj)) => {
                let code = obj
                    .get("code")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("HTTP_{}", status.as_u16()));
                let message = obj
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| snippet(&text));
                (code, message)
            }
            Some(Value::String(err_str)) => {
                let has_explicit_message = value.get("message").and_then(Value::as_str);
                if let Some(msg) = has_explicit_message {
                    (err_str.clone(), msg.to_string())
                } else {
                    (format!("HTTP_{}", status.as_u16()), err_str.clone())
                }
            }
            _ => (
                format!("HTTP_{}", status.as_u16()),
                value
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| snippet(&text)),
            ),
        };
        let mut failure = Failure::new(code, stage, message, exit_for_status(status.as_u16()));
        failure.http_status = Some(status.as_u16());
        if status == reqwest::StatusCode::NOT_FOUND && self.target.mode == Mode::Worker {
            failure.hint = Some(format!(
                "worker 直连没有这个路由（{path}）；控制面类端点请用 manager 地址，或 `rvb --mode manager`"
            ));
        }
        Err(failure)
    }

    pub fn get(&self, path: &str) -> Outcome<Value> {
        self.request(reqwest::Method::GET, path, None, "http")
    }

    pub fn get_stage(&self, path: &str, stage: &'static str) -> Outcome<Value> {
        self.request(reqwest::Method::GET, path, None, stage)
    }

    pub fn post(&self, path: &str, body: &Value) -> Outcome<Value> {
        self.request(reqwest::Method::POST, path, Some(body), "submit")
    }

    pub fn post_stage(&self, path: &str, body: &Value, stage: &'static str) -> Outcome<Value> {
        self.request(reqwest::Method::POST, path, Some(body), stage)
    }

    pub fn delete(&self, path: &str) -> Outcome<Value> {
        self.request(reqwest::Method::DELETE, path, None, "http")
    }

    pub fn get_text(&self, path: &str) -> Outcome<String> {
        let url = format!("{}{}", self.target.base, path);
        let mut request = self.client.get(&url);
        if let Some(header) = crate::auth::bearer_header(&self.target.base) {
            request = request.header("Authorization", header);
        }
        let response = request.send()?;
        let status = response.status();
        let text = response.text()?;
        if !status.is_success() {
            return Err(Failure::new(
                "HTTP_ERROR",
                "http",
                format!("GET {path} → HTTP {status}：{}", snippet(&text)),
                exit_for_status(status.as_u16()),
            ));
        }
        Ok(text)
    }
}

/// HTTP 状态 → 退出码：4xx 是客户端可修的，5xx 是运行期故障。
pub fn exit_for_status(status: u16) -> i32 {
    match status {
        400..=499 => EXIT_USAGE,
        _ => EXIT_RUNTIME,
    }
}

fn snippet(text: &str) -> String {
    let trimmed = text.trim();
    let mut out: String = trimmed.chars().take(240).collect();
    if trimmed.chars().count() > 240 {
        out.push('…');
    }
    out
}

/// 统一的退出码翻译：终态 + 正确性 → 0/3/4/5。
pub fn exit_for_job(state: &str, correct: Option<bool>) -> i32 {
    match state {
        "queued" | "running" => EXIT_RUNTIME,
        "done" => {
            if correct == Some(false) {
                EXIT_JOB_FAILED
            } else {
                EXIT_OK
            }
        }
        "failed" => EXIT_JOB_FAILED,
        "timeout" => EXIT_TIMEOUT,
        "canceled" => EXIT_CANCELED,
        _ => EXIT_RUNTIME,
    }
}
