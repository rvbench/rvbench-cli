//! `rvb` 各子命令的实现。
//!
//! 分层约定：本文件只做「取参数 → 组请求 → 打网络 → 渲染」，
//! 退出码与结构化错误由 [`crate::rvb::http::Failure`] 统一表达。
use std::{
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use serde_json::{Map, Value, json};

use crate::rvb::{
    Cli, Command, ContextAction, FilterArgs, FlagsAction, Fmt, GetArgs, JobSpecArgs, JobsArgs,
    LogsArgs, PreflightArgs, ReplayArgs, RunArgs, SubmitArgs, config, explain,
    http::{EXIT_OK, EXIT_RUNTIME, EXIT_TIMEOUT, EXIT_USAGE, Failure, Http, Mode, Outcome},
    render,
};

/// 等待预算：一个作业最多等一小时。
const WAIT_BUDGET: Duration = Duration::from_secs(3600);

pub fn dispatch(cli: &Cli, fmt: Fmt) -> Outcome<i32> {
    match &cli.command {
        Command::Context { action } => context(action, fmt),
        Command::Explain { key } => explain_key(key, fmt),
        Command::Schema { name } => schema(name, fmt),
        Command::Completions { shell } => completions(shell),
        other => {
            let http = cli.http(fmt)?;
            dispatch_remote(other, &http, fmt)
        }
    }
}

fn dispatch_remote(command: &Command, http: &Http, fmt: Fmt) -> Outcome<i32> {
    match command {
        Command::Health => health(http, fmt),
        Command::Caps => caps(http, fmt),
        Command::Doctor => doctor(http, fmt),
        Command::Preflight(args) => preflight(args, http, fmt),
        Command::Run(args) => run(args, http, fmt),
        Command::Submit(args) => submit(args, http, fmt),
        Command::Jobs(args) => jobs(args, http, fmt),
        Command::Get(args) => get(args, http, fmt),
        Command::Cancel { job_id } => cancel(job_id, http, fmt),
        Command::Results(args) => results(args, http, fmt),
        Command::Leaderboard(args) => leaderboard(args, http, fmt),
        Command::Hw { job_id } => hw(job_id, http, fmt),
        Command::Flags { action } => flags(action, http, fmt),
        Command::Report { job_id } => report(job_id, http, fmt),
        Command::Result { job_id } => result(job_id, http, fmt),
        Command::Logs(args) => logs(args, http, fmt),
        Command::Replay(args) => replay(args, http, fmt),
        Command::Compare {
            base_job,
            target_job,
        } => compare(base_job, target_job, http, fmt),
        Command::Context { .. }
        | Command::Explain { .. }
        | Command::Schema { .. }
        | Command::Completions { .. } => unreachable!("handled in dispatch"),
    }
}

// ---------------------------------------------------------------------------
// 输出
// ---------------------------------------------------------------------------

fn emit(fmt: Fmt, value: &Value, human: impl FnOnce() -> String) -> Outcome<i32> {
    match fmt {
        Fmt::Json => {
            println!(
                "{}",
                serde_json::to_string_pretty(value).unwrap_or_default()
            );
        }
        Fmt::Quiet => {
            println!("{}", compact(value));
        }
        Fmt::Table => {
            println!("{}", human());
        }
    }
    Ok(EXIT_OK)
}

fn compact(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn short_id(value: &Value) -> String {
    render::string_of(value, "job_id")
        .map(|id| id.chars().take(8).collect())
        .unwrap_or_else(|| "?".to_string())
}

// ---------------------------------------------------------------------------
// context
// ---------------------------------------------------------------------------

fn context(action: &ContextAction, fmt: Fmt) -> Outcome<i32> {
    let mut store = config::load().map_err(|message| {
        Failure::usage("CONFIG_INVALID", message)
            .with_hint("删掉配置文件重新 `rvb context add`，或手工修正后重试")
    })?;
    match action {
        ContextAction::Add {
            name,
            base,
            mode,
            note,
        } => {
            config::validate_name(name)
                .map_err(|message| Failure::usage("CONTEXT_NAME_INVALID", message))?;
            let base = config::normalize_base(base)
                .map_err(|message| Failure::usage("BASE_INVALID", message))?;
            if let Some(mode) = mode
                && Mode::parse(mode).is_none()
            {
                return Err(Failure::usage(
                    "MODE_INVALID",
                    format!("`{mode}` 不是 worker/manager"),
                ));
            }
            store.contexts.insert(
                name.clone(),
                config::Context {
                    base: base.clone(),
                    mode: mode.clone(),
                    note: note.clone(),
                },
            );
            store.current = Some(name.clone());
            config::save(&store).map_err(|message| Failure::usage("CONFIG_WRITE", message))?;
            let payload = json!({
                "ok": true,
                "context": name,
                "base": base,
                "mode": mode,
                "current": store.current,
                "path": config::config_path().display().to_string(),
            });
            emit(fmt, &payload, || {
                format!(
                    "已保存 context `{name}` → {base}（当前）\n配置文件：{}",
                    config::config_path().display()
                )
            })
        }
        ContextAction::Use { name } => {
            if !store.contexts.contains_key(name) {
                return Err(Failure::usage(
                    "CONTEXT_UNKNOWN",
                    format!("没有名为 `{name}` 的 context"),
                )
                .with_hint("`rvb context list` 看已有条目"));
            }
            store.current = Some(name.clone());
            config::save(&store).map_err(|message| Failure::usage("CONFIG_WRITE", message))?;
            let entry = store.contexts.get(name).cloned().unwrap_or_default();
            let payload =
                json!({"ok": true, "current": name, "base": entry.base, "mode": entry.mode});
            emit(fmt, &payload, || {
                format!("当前 context：`{name}` → {}", entry.base)
            })
        }
        ContextAction::List => {
            let payload = config::as_json(&store);
            emit(fmt, &payload, || {
                if store.contexts.is_empty() {
                    return "（还没有 context）用 `rvb context add <name> --base <URL>` 新建"
                        .into();
                }
                let rows = store
                    .contexts
                    .iter()
                    .map(|(name, entry)| {
                        vec![
                            if store.current.as_deref() == Some(name.as_str()) {
                                "*".to_string()
                            } else {
                                String::new()
                            },
                            name.clone(),
                            entry.base.clone(),
                            entry.mode.clone().unwrap_or_else(|| "auto".to_string()),
                            entry.note.clone().unwrap_or_default(),
                        ]
                    })
                    .collect::<Vec<_>>();
                format!(
                    "{}\n配置文件：{}",
                    render::table(&["", "NAME", "BASE", "MODE", "NOTE"], &rows),
                    config::config_path().display()
                )
            })
        }
        ContextAction::Current => match &store.current {
            Some(name) => {
                let entry = store.contexts.get(name).cloned().unwrap_or_default();
                let payload =
                    json!({"ok": true, "current": name, "base": entry.base, "mode": entry.mode});
                emit(fmt, &payload, || {
                    format!(
                        "{name} → {}{}",
                        entry.base,
                        entry
                            .mode
                            .map(|mode| format!(" ({mode})"))
                            .unwrap_or_default()
                    )
                })
            }
            None => Err(Failure::usage("CONTEXT_NONE", "还没有设置当前 context")
                .with_hint("`rvb context add <name> --base <URL>` 新建一条")),
        },
        ContextAction::Remove { name } => {
            if store.contexts.remove(name).is_none() {
                return Err(Failure::usage(
                    "CONTEXT_UNKNOWN",
                    format!("没有名为 `{name}` 的 context"),
                ));
            }
            if store.current.as_deref() == Some(name.as_str()) {
                store.current = store.contexts.keys().next().cloned();
            }
            config::save(&store).map_err(|message| Failure::usage("CONFIG_WRITE", message))?;
            let payload = json!({"ok": true, "removed": name, "current": store.current});
            emit(fmt, &payload, || {
                format!(
                    "已删除 `{name}`；当前：{}",
                    store.current.clone().unwrap_or_else(|| "（无）".into())
                )
            })
        }
    }
}

// ---------------------------------------------------------------------------
// schema / explain / completions
// ---------------------------------------------------------------------------

fn schema(name: &str, fmt: Fmt) -> Outcome<i32> {
    let spec: Value = serde_json::from_str(rvbench_protocol::SPEC)
        .map_err(|error| Failure::usage("CONTRACT_INVALID", error.to_string()))?;
    let Some(component) = spec
        .get("components")
        .and_then(|components| components.get("schemas"))
        .and_then(|schemas| schemas.get(name))
    else {
        let available = spec
            .get("components")
            .and_then(|components| components.get("schemas"))
            .and_then(Value::as_object)
            .map(|map| map.keys().cloned().collect::<Vec<_>>().join(", "))
            .unwrap_or_default();
        return Err(
            Failure::usage("SCHEMA_UNKNOWN", format!("契约里没有 schema `{name}`"))
                .with_hint(format!("可用：{available}")),
        );
    };
    emit(fmt, component, || {
        serde_json::to_string_pretty(component).unwrap_or_default()
    })
}

fn explain_key(key: &str, fmt: Fmt) -> Outcome<i32> {
    if key == "all" || key == "--all" {
        let payload = explain::all_json();
        return emit(fmt, &payload, || {
            explain::ENTRIES
                .iter()
                .map(|entry| {
                    format!(
                        "[{}] {}\n  {}\n  提示：{}",
                        entry.kind, entry.key, entry.summary, entry.hint
                    )
                })
                .collect::<Vec<_>>()
                .join("\n\n")
        });
    }
    let Some(entry) = explain::lookup(key) else {
        return Err(
            Failure::usage("EXPLAIN_UNKNOWN", format!("没有 `{key}` 的解释条目"))
                .with_hint("`rvb explain all` 打印全表"),
        );
    };
    let payload = explain::to_json(entry);
    emit(fmt, &payload, || {
        format!(
            "[{}] {}\n{}\n提示：{}",
            entry.kind, entry.key, entry.summary, entry.hint
        )
    })
}

/// 手写补全：不引入 `clap_complete`，输出确定性、易审计的片段。
fn completions(shell: &str) -> Outcome<i32> {
    const SUBCOMMANDS: &[&str] = &[
        "context",
        "doctor",
        "health",
        "caps",
        "preflight",
        "run",
        "submit",
        "jobs",
        "get",
        "cancel",
        "results",
        "leaderboard",
        "hw",
        "flags",
        "schema",
        "explain",
        "report",
        "result",
        "logs",
        "replay",
        "compare",
        "completions",
    ];
    let words = SUBCOMMANDS.join(" ");
    let script = match shell {
        "bash" => format!(
            "_rvb() {{\n  local cur=\"${{COMP_WORDS[COMP_CWORD]}}\"\n  if [ \"$COMP_CWORD\" -eq 1 ]; then\n    COMPREPLY=( $(compgen -W \"{words}\" -- \"$cur\") )\n  fi\n}}\ncomplete -F _rvb rvb\n"
        ),
        "zsh" => format!(
            "#compdef rvb\n_rvb() {{\n  local -a cmds\n  cmds=({words})\n  _describe 'rvb command' cmds\n}}\ncompdef _rvb rvb\n"
        ),
        "fish" => SUBCOMMANDS
            .iter()
            .map(|cmd| format!("complete -c rvb -f -n '__fish_use_subcommand' -a {cmd}\n"))
            .collect::<String>(),
        "powershell" => format!(
            "Register-ArgumentCompleter -Native -CommandName rvb -ScriptBlock {{\n  param($wordToComplete, $commandAst, $cursorPosition)\n  '{words}'.Split(' ') | Where-Object {{ $_ -like \"$wordToComplete*\" }} | ForEach-Object {{ [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_) }}\n}}\n"
        ),
        other => {
            return Err(Failure::usage(
                "SHELL_UNSUPPORTED",
                format!("`{other}` 不是 bash/zsh/fish/powershell"),
            ));
        }
    };
    print!("{script}");
    Ok(EXIT_OK)
}

// ---------------------------------------------------------------------------
// 只读探测
// ---------------------------------------------------------------------------

fn health(http: &Http, fmt: Fmt) -> Outcome<i32> {
    // 解析目标时已经 GET 过一次 /healthz：直接复用，避免同一个事实打两次往返。
    let (value, rtt_ms) = match http.target().health.clone() {
        Some(health) => (health.raw, 0.0_f64),
        None => {
            let started = Instant::now();
            let value = http.get_stage("/healthz", "healthz")?;
            (value, started.elapsed().as_secs_f64() * 1000.0)
        }
    };
    let payload = json!({
        "ok": true,
        "base": http.base(),
        "mode": http.target().mode.as_str(),
        "rtt_ms": rtt_ms,
        "healthz": value,
    });
    emit(fmt, &payload, || {
        render::kv(&[
            (
                "service",
                render::string_of(&value, "service")
                    .unwrap_or("—")
                    .to_string(),
            ),
            (
                "protocol",
                render::string_of(&value, "protocol_version")
                    .unwrap_or("—")
                    .to_string(),
            ),
            (
                "worker_id",
                render::string_of(&value, "worker_id")
                    .unwrap_or("—")
                    .to_string(),
            ),
            ("mode", http.target().mode.as_str().to_string()),
            ("rtt", format!("{rtt_ms:.1} ms")),
        ])
    })
}

fn caps(http: &Http, fmt: Fmt) -> Outcome<i32> {
    let value = http.get_stage("/capabilities", "capabilities")?;
    let payload = json!({
        "ok": true,
        "base": http.base(),
        "mode": http.target().mode.as_str(),
        "capabilities": value,
    });
    emit(fmt, &payload, || caps_human(&value))
}

fn caps_human(value: &Value) -> String {
    let mut out = String::new();
    out.push_str(&render::kv(&[
        (
            "backend",
            render::string_of(value, "backend")
                .unwrap_or("—")
                .to_string(),
        ),
        (
            "worker_id",
            render::string_of(value, "worker_id")
                .unwrap_or("—")
                .to_string(),
        ),
        (
            "board_id",
            render::string_of(value, "board_id")
                .unwrap_or("—")
                .to_string(),
        ),
        (
            "capacity",
            value
                .get("capacity")
                .map(render::number)
                .unwrap_or_else(|| "—".to_string()),
        ),
        (
            "ready",
            value
                .get("ready")
                .and_then(Value::as_bool)
                .map(|ready| ready.to_string())
                .unwrap_or_else(|| "—".to_string()),
        ),
    ]));
    out.push('\n');

    let contexts = value
        .get("contexts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if !contexts.is_empty() {
        out.push_str("\n执行上下文（核簇 / 亲和）\n");
        let rows = contexts
            .iter()
            .map(|entry| {
                vec![
                    render::string_of(entry, "id").unwrap_or("—").to_string(),
                    render::string_of(entry, "cpus").unwrap_or("—").to_string(),
                    render::string_of(entry, "cluster")
                        .unwrap_or("—")
                        .to_string(),
                    entry
                        .get("ai_thread")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                        .to_string(),
                ]
            })
            .collect::<Vec<_>>();
        out.push_str(&render::table(
            &["CONTEXT", "CPUS", "CLUSTER", "AI_THREAD"],
            &rows,
        ));
    }

    let runtimes = value
        .get("runtimes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if !runtimes.is_empty() {
        out.push_str("\nruntime（ready=false 的声明保留用于报错）\n");
        let rows = runtimes
            .iter()
            .map(|entry| {
                let id = render::string_of(entry, "id").unwrap_or("—");
                let version = render::string_of(entry, "version").unwrap_or("—");
                let ready = entry.get("ready").and_then(Value::as_bool).unwrap_or(false);
                let ops = entry
                    .get("ops")
                    .and_then(Value::as_array)
                    .map(|ops| ops.len().to_string())
                    .unwrap_or_else(|| "0".into());
                let dtypes = entry
                    .get("dtypes")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join("/")
                    })
                    .unwrap_or_default();
                let kinds = entry
                    .get("kinds")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join("/")
                    })
                    .unwrap_or_default();
                let source_kinds = entry
                    .get("source_kinds")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join("/")
                    })
                    .unwrap_or_default();
                vec![
                    format!("{id}@{version}"),
                    if ready { "ready" } else { "NOT READY" }.to_string(),
                    source_kinds,
                    dtypes,
                    kinds,
                    format!("{ops} ops"),
                ]
            })
            .collect::<Vec<_>>();
        out.push_str(&render::table(
            &["RUNTIME", "STATUS", "SOURCE", "DTYPES", "KINDS", "OPS"],
            &rows,
        ));
    }
    out.trim_end().to_string()
}

fn doctor(http: &Http, fmt: Fmt) -> Outcome<i32> {
    let mut checks: Vec<Value> = Vec::new();
    let started = Instant::now();
    let health = match http.get_stage("/healthz", "healthz") {
        Ok(value) => {
            let rtt = started.elapsed();
            checks.push(json!({
                "id": "healthz",
                "ok": true,
                "severity": "info",
                "detail": format!("HTTP 200 in {:.0} ms", rtt.as_secs_f64() * 1000.0),
                "hint": Value::Null,
            }));
            Some(value)
        }
        Err(failure) => {
            checks.push(json!({
                "id": "healthz",
                "ok": false,
                "severity": "error",
                "detail": failure.message,
                "hint": failure.hint,
            }));
            None
        }
    };

    // 版本兼容
    if let Some(health) = &health {
        let server = render::string_of(health, "protocol_version").unwrap_or("—");
        let local = crate::rvb::contract_version();
        // wire 准入要求 protocol_version 精确相等（worker 注册严格拒绝其它版本），
        // 只比 major 会把不兼容的对端误判成 ok。
        let same_version = server == local;
        checks.push(json!({
            "id": "protocol_version",
            "ok": same_version,
            "severity": if same_version { "info" } else { "error" },
            "detail": format!("client {local} / server {server}"),
            "hint": if same_version { Value::Null } else { json!("升级 worker 或 client 到同一 protocol_version") },
        }));
    }

    // capabilities + runtime ready
    let mut capabilities: Option<Value> = None;
    match http.get_stage("/capabilities", "capabilities") {
        Ok(value) => {
            let runtimes = value
                .get("runtimes")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let not_ready: Vec<String> = runtimes
                .iter()
                .filter(|entry| !entry.get("ready").and_then(Value::as_bool).unwrap_or(false))
                .map(|entry| {
                    format!(
                        "{}@{}",
                        render::string_of(entry, "id").unwrap_or("?"),
                        render::string_of(entry, "version").unwrap_or("?")
                    )
                })
                .collect();
            checks.push(json!({
                "id": "capabilities",
                "ok": true,
                "severity": "info",
                "detail": format!("{} runtime(s)", runtimes.len()),
                "hint": Value::Null,
            }));
            checks.push(json!({
                "id": "runtimes_ready",
                "ok": not_ready.is_empty(),
                "severity": if not_ready.is_empty() { "info" } else { "warning" },
                "detail": if not_ready.is_empty() {
                    "所有 runtime ready".to_string()
                } else {
                    format!("未就绪：{}", not_ready.join(", "))
                },
                "hint": if not_ready.is_empty() { Value::Null } else { json!("`rvb caps` 看 source_kinds 与 ready 原因；必要时重跑 env register") },
            }));
            capabilities = Some(value);
        }
        Err(failure) => {
            checks.push(json!({
                "id": "capabilities",
                "ok": false,
                "severity": if http.mode() == Mode::Manager { "warning" } else { "error" },
                "detail": failure.message,
                "hint": failure.hint,
            }));
        }
    }

    // flags（仅 worker 有；manager 不视为失败）
    if http.mode() == Mode::Worker {
        match http.get_stage("/flags", "flags") {
            Ok(value) => {
                let count = value
                    .get("flags")
                    .and_then(Value::as_array)
                    .map(Vec::len)
                    .unwrap_or(0);
                let remote_write = value
                    .get("flags")
                    .and_then(Value::as_array)
                    .and_then(|flags| {
                        flags.iter().find(|flag| {
                            render::string_of(flag, "key") == Some("flags.allow_remote")
                        })
                    })
                    .and_then(|flag| flag.get("value"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                checks.push(json!({
                    "id": "flags",
                    "ok": true,
                    "severity": if remote_write { "warning" } else { "info" },
                    "detail": format!("{count} 个 flag；allow_remote={remote_write}"),
                    "hint": if remote_write { json!("远程可写 /flags：确认这是有意为之") } else { Value::Null },
                }));
            }
            Err(failure) => checks.push(json!({
                "id": "flags",
                "ok": false,
                "severity": "warning",
                "detail": failure.message,
                "hint": failure.hint,
            })),
        }
    }

    // context
    let context_check = match &http.target().context_name {
        Some(name) => json!({
            "id": "context",
            "ok": true,
            "severity": "info",
            "detail": format!("{name} → {}（mode 来源 {}）", http.base(), http.target().mode_source),
            "hint": Value::Null,
        }),
        None => json!({
            "id": "context",
            "ok": true,
            "severity": "info",
            "detail": format!("未使用 context；目标 {}（mode 来源 {}）", http.base(), http.target().mode_source),
            "hint": json!("`rvb context add k3 --base http://<board>:18802` 可以省掉 --base"),
        }),
    };
    checks.push(context_check);

    let errors = checks
        .iter()
        .filter(|check| check.get("severity").and_then(Value::as_str) == Some("error"))
        .count();
    let warnings = checks
        .iter()
        .filter(|check| check.get("severity").and_then(Value::as_str) == Some("warning"))
        .count();
    let payload = json!({
        "ok": errors == 0,
        "base": http.base(),
        "mode": http.target().mode.as_str(),
        "capabilities": capabilities,
        "checks": checks,
        "errors": errors,
        "warnings": warnings,
    });
    let code = if check_healthz_failed(&payload) {
        EXIT_RUNTIME
    } else if errors > 0 {
        EXIT_USAGE
    } else {
        EXIT_OK
    };
    emit(fmt, &payload, || {
        let rows = checks
            .iter()
            .map(|check| {
                let ok = check.get("ok").and_then(Value::as_bool).unwrap_or(false);
                let severity = render::string_of(check, "severity").unwrap_or("info");
                let mark = if ok {
                    "ok"
                } else if severity == "warning" {
                    "warn"
                } else {
                    "FAIL"
                };
                vec![
                    mark.to_string(),
                    render::string_of(check, "id").unwrap_or("?").to_string(),
                    render::string_of(check, "detail").unwrap_or("").to_string(),
                ]
            })
            .collect::<Vec<_>>();
        format!(
            "{}\n\n{} 项检查：{} 个错误，{} 个警告\n目标 {} ({})",
            render::table(&["", "CHECK", "DETAIL"], &rows),
            checks.len(),
            errors,
            warnings,
            http.base(),
            http.target().mode.as_str()
        )
    })?;
    Ok(code)
}

fn check_healthz_failed(payload: &Value) -> bool {
    payload
        .get("checks")
        .and_then(Value::as_array)
        .map(|checks| {
            checks.iter().any(|check| {
                render::string_of(check, "id") == Some("healthz")
                    && !check.get("ok").and_then(Value::as_bool).unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// 请求构造与预检
// ---------------------------------------------------------------------------

fn read_source(path: &Path) -> Outcome<String> {
    let text = std::fs::read_to_string(path).map_err(|error| {
        Failure::usage(
            "SOURCE_READ",
            format!("读取源码 {} 失败：{error}", path.display()),
        )
    })?;
    if text.len() > 1_048_576 {
        return Err(Failure::usage(
            "SOURCE_TOO_LARGE",
            format!("源码 {} 字节，超过契约上限 1048576", text.len()),
        ));
    }
    Ok(text)
}

/// 按扩展名推断 `source_kind`：`.c/.h` → c，`.py` → 交给 runtime 决定，`.mlir` → mlir。
fn infer_source_kind(path: &Path, runtime: &str) -> &'static str {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "c" | "h" | "cpp" | "cc" | "cxx" => "c",
        "mlir" => "mlir",
        "py" => {
            if runtime.split('@').next().unwrap_or("") == "triton" {
                "triton"
            } else {
                "python"
            }
        }
        _ => "c",
    }
}

fn parse_shape(raw: &str) -> Outcome<Vec<u64>> {
    let mut shape = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let value: u64 = trimmed.parse().map_err(|_| {
            Failure::usage(
                "SHAPE_INVALID",
                format!("shape 分量 `{trimmed}` 不是正整数"),
            )
        })?;
        if value == 0 {
            return Err(Failure::usage("SHAPE_INVALID", "shape 分量必须 ≥ 1"));
        }
        shape.push(value);
    }
    if shape.is_empty() || shape.len() > 6 {
        return Err(Failure::usage(
            "SHAPE_INVALID",
            "shape 需要 1–6 维，例如 `1048576` 或 `15,160,1024`",
        ));
    }
    Ok(shape)
}

fn parse_attrs(pairs: &[String]) -> Outcome<Map<String, Value>> {
    let mut map = Map::new();
    for pair in pairs {
        let (key, value) = pair
            .split_once('=')
            .ok_or_else(|| Failure::usage("ATTR_INVALID", format!("`{pair}` 不是 k=v 形式")))?;
        let key = key.trim();
        if key.is_empty() {
            return Err(Failure::usage("ATTR_INVALID", "属性键不能为空"));
        }
        map.insert(key.to_string(), json!(value.trim()));
    }
    Ok(map)
}

fn apply_common(spec: &JobSpecArgs, request: &mut Map<String, Value>) -> Outcome<()> {
    if let Some(runtime) = &spec.runtime {
        request.insert("runtime".into(), json!(runtime));
    }
    if let Some(op) = &spec.op {
        request.insert("op".into(), json!(op));
    }
    if let Some(shape) = &spec.shape {
        request.insert("shape".into(), json!(parse_shape(shape)?));
    }
    request.insert("dtype".into(), json!(spec.dtype));
    request.insert("kind".into(), json!(spec.kind));
    request.insert("seed".into(), json!(spec.seed));
    request.insert("warmup".into(), json!(spec.warmup));
    request.insert("repetitions".into(), json!(spec.repetitions));

    let runtime = spec.runtime.clone().unwrap_or_default();
    let timeout = spec.timeout_secs.unwrap_or_else(|| {
        if runtime.split('@').next() == Some("triton") {
            600
        } else {
            180
        }
    });
    request.insert("timeout_secs".into(), json!(timeout));
    request.insert("entry".into(), json!(spec.entry));

    let mut attributes = parse_attrs(&spec.attrs)?;
    if let Some(lane) = &spec.lane {
        attributes.insert("lane".into(), json!(lane));
    }
    if spec.roi_trace {
        attributes.insert("roi_trace".into(), json!(true));
    }
    if !attributes.is_empty() {
        request.insert("attributes".into(), Value::Object(attributes));
    }
    Ok(())
}

/// 组一个 JobRequest。`source` 由调用方给（`run` 读文件，`preflight` 可省）。
fn build_request(spec: &JobSpecArgs, source: Option<(&str, &str)>) -> Outcome<Value> {
    let mut request = Map::new();
    if let Some(backend) = &spec.backend {
        request.insert("backend".into(), json!(backend));
    }
    apply_common(spec, &mut request)?;
    if let Some((text, kind)) = source {
        request.insert("source".into(), json!(text));
        if spec.source_kind.is_none() {
            request.insert("source_kind".into(), json!(kind));
        }
    }
    if let Some(kind) = &spec.source_kind {
        request.insert("source_kind".into(), json!(kind));
    }
    Ok(Value::Object(request))
}

/// 从 `/capabilities` 补 backend，并返回能力快照。
fn fill_backend(http: &Http, request: &mut Value) -> Outcome<Option<Value>> {
    let needs_backend = request.get("backend").is_none();
    let capabilities = match http.get_stage("/capabilities", "capabilities") {
        Ok(value) => Some(value),
        Err(failure) => {
            if needs_backend {
                return Err(failure.with_hint(
                    "无法读到 /capabilities，因此推断不出 backend；显式传 --backend，或确认 --base 指向 worker",
                ));
            }
            None
        }
    };
    if needs_backend {
        let backend = capabilities
            .as_ref()
            .and_then(|value| render::string_of(value, "backend"))
            .ok_or_else(|| {
                Failure::usage(
                    "BACKEND_UNKNOWN",
                    "对端没有报告 backend：manager 多后端环境请显式传 --backend",
                )
            })?;
        request["backend"] = json!(backend);
    }
    Ok(capabilities)
}

/// 预检规则：返回 `(checks, blockers)`。
fn preflight_checks(request: &Value, capabilities: Option<&Value>) -> (Vec<Value>, usize) {
    let mut checks: Vec<Value> = Vec::new();
    let mut blockers = 0usize;

    // 1. 本地契约
    match rvbench_protocol::validate("JobRequest", request) {
        Ok(()) => checks.push(json!({
            "id": "contract",
            "ok": true,
            "severity": "info",
            "detail": format!("符合 {} JobRequest", rvbench_protocol::protocol_version()),
            "hint": Value::Null,
        })),
        Err(error) => {
            blockers += 1;
            checks.push(json!({
                "id": "contract",
                "ok": false,
                "severity": "error",
                "detail": format!("{error:#}"),
                "hint": json!("`rvb schema JobRequest` 看必填字段"),
            }));
        }
    }

    let Some(capabilities) = capabilities else {
        checks.push(json!({
            "id": "capabilities",
            "ok": false,
            "severity": "warning",
            "detail": "没有远端能力快照：跳过 backend / runtime 匹配",
            "hint": json!("确认 --base 指向可达的 worker"),
        }));
        return (checks, blockers);
    };

    // 2. backend 一致
    let server_backend = render::string_of(capabilities, "backend").unwrap_or("");
    let request_backend = render::string_of(request, "backend").unwrap_or("");
    let backend_ok = server_backend == request_backend;
    if !backend_ok {
        blockers += 1;
    }
    checks.push(json!({
        "id": "backend",
        "ok": backend_ok,
        "severity": if backend_ok { "info" } else { "error" },
        "detail": format!("request `{request_backend}` / worker `{server_backend}`"),
        "hint": if backend_ok { Value::Null } else { json!("省略 --backend 让 rvb 自动取") },
    }));

    // 3. runtime 存在且 ready
    let runtime_ref = render::string_of(request, "runtime").unwrap_or("");
    let (runtime_id, runtime_version) = match runtime_ref.split_once('@') {
        Some((id, version)) => (id, Some(version)),
        None => (runtime_ref, None),
    };
    let runtimes = capabilities
        .get("runtimes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let runtime = runtimes.iter().find(|entry| {
        let id = render::string_of(entry, "id").unwrap_or("");
        if id != runtime_id {
            return false;
        }
        match runtime_version {
            Some(version) => {
                let actual = render::string_of(entry, "version").unwrap_or("");
                actual == version
                    || actual
                        .strip_prefix(version)
                        .is_some_and(|rest| rest.starts_with('.'))
            }
            None => true,
        }
    });
    match runtime {
        Some(runtime) => {
            let ready = runtime
                .get("ready")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !ready {
                blockers += 1;
            }
            checks.push(json!({
                "id": "runtime",
                "ok": ready,
                "severity": if ready { "info" } else { "error" },
                "detail": format!(
                    "{}@{} ready={ready}",
                    render::string_of(runtime, "id").unwrap_or("?"),
                    render::string_of(runtime, "version").unwrap_or("?"),
                ),
                "hint": if ready { Value::Null } else { json!("`rvb doctor` 列出未就绪原因；必要时重新 env register") },
            }));

            // 4. op / dtype / kind / source_kind / shape rank
            let op = render::string_of(request, "op").unwrap_or("");
            let ops = runtime
                .get("ops")
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(Value::as_str).collect::<Vec<_>>())
                .unwrap_or_default();
            let op_ok = ops.contains(&op);
            if !op_ok {
                blockers += 1;
            }
            checks.push(json!({
                "id": "op",
                "ok": op_ok,
                "severity": if op_ok { "info" } else { "error" },
                "detail": if op_ok {
                    format!("`{op}` 在 {} 个算子内", ops.len())
                } else {
                    format!("`{op}` 不在 runtime 算子表：{}", ops.join(", "))
                },
                "hint": if op_ok { Value::Null } else { json!("换 op，或换声明了该算子的 runtime") },
            }));

            let dtype = render::string_of(request, "dtype").unwrap_or("");
            let dtypes = runtime
                .get("dtypes")
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(Value::as_str).collect::<Vec<_>>())
                .unwrap_or_default();
            let dtype_ok = dtypes.contains(&dtype);
            if !dtype_ok {
                blockers += 1;
            }
            checks.push(json!({
                "id": "dtype",
                "ok": dtype_ok,
                "severity": if dtype_ok { "info" } else { "error" },
                "detail": format!("request `{dtype}`；runtime 支持 {}", dtypes.join("/")),
                "hint": if dtype_ok { Value::Null } else { json!("换 --dtype") },
            }));

            let kind = render::string_of(request, "kind").unwrap_or("");
            let kinds = runtime
                .get("kinds")
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(Value::as_str).collect::<Vec<_>>())
                .unwrap_or_default();
            let kind_ok = kinds.is_empty() || kinds.contains(&kind);
            if !kind_ok {
                blockers += 1;
            }
            checks.push(json!({
                "id": "kind",
                "ok": kind_ok,
                "severity": if kind_ok { "info" } else { "error" },
                "detail": format!("request `{kind}`；runtime 支持 {}", kinds.join("/")),
                "hint": if kind_ok { Value::Null } else { json!("换 --kind") },
            }));

            if let Some(source_kind) = render::string_of(request, "source_kind") {
                let supported = runtime
                    .get("source_kinds")
                    .and_then(Value::as_array)
                    .map(|items| items.iter().filter_map(Value::as_str).collect::<Vec<_>>())
                    .unwrap_or_default();
                let ok = supported.contains(&source_kind);
                if !ok {
                    blockers += 1;
                }
                checks.push(json!({
                    "id": "source_kind",
                    "ok": ok,
                    "severity": if ok { "info" } else { "error" },
                    "detail": format!("request `{source_kind}`；runtime 接受 {}", supported.join("/")),
                    "hint": if ok { Value::Null } else { json!("`--source-kind` 改成 runtime 接受的方言") },
                }));
            }

            // mm 的 rank：1.5.0 起 rank 2 [M,K] 与 rank 3 [M,K,N] 都合法，mv 只要 rank 2
            let shape_len = request
                .get("shape")
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0);
            let rank_ok = match op {
                "mm" => matches!(shape_len, 2 | 3),
                "mv" => shape_len == 2,
                _ => (1..=6).contains(&shape_len),
            };
            if !rank_ok {
                blockers += 1;
            }
            checks.push(json!({
                "id": "shape_rank",
                "ok": rank_ok,
                "severity": if rank_ok { "info" } else { "error" },
                "detail": format!("{op} 的 shape rank = {shape_len}"),
                "hint": if rank_ok { Value::Null } else { json!("mm 用 [M,K] 或 [M,K,N]；mv 用 rank 2") },
            }));
        }
        None => {
            blockers += 1;
            let available = runtimes
                .iter()
                .map(|entry| {
                    format!(
                        "{}@{}",
                        render::string_of(entry, "id").unwrap_or("?"),
                        render::string_of(entry, "version").unwrap_or("?")
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            checks.push(json!({
                "id": "runtime",
                "ok": false,
                "severity": "error",
                "detail": format!("worker 没有声明 runtime `{runtime_ref}`；可用：{available}"),
                "hint": json!("`rvb caps` 看实际声明；当前契约没有隐式默认 runtime"),
            }));
        }
    }

    // 5. 经验护栏（不阻塞）
    let kind = render::string_of(request, "kind").unwrap_or("");
    let timeout = request
        .get("timeout_secs")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if runtime_id == "triton" && kind != "func" && timeout < 300 {
        checks.push(json!({
            "id": "guard.triton_timeout",
            "ok": true,
            "severity": "warning",
            "detail": format!("triton 首次 JIT 建议 timeout_secs ≥ 300，当前 {timeout}"),
            "hint": json!("加 --timeout-secs 300，或先跑一次 kind=func 把 JIT 缓存热起来"),
        }));
    }
    if let Some(lane) = request
        .get("attributes")
        .and_then(|attrs| attrs.get("lane"))
        .and_then(Value::as_str)
    {
        let contexts = capabilities
            .get("contexts")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|entry| render::string_of(entry, "id"))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let known = contexts.contains(&lane);
        checks.push(json!({
            "id": "guard.lane",
            "ok": true,
            "severity": if known { "info" } else { "warning" },
            "detail": if known {
                format!("lane `{lane}` 在 worker 的执行上下文里")
            } else {
                format!("lane `{lane}` 不在 worker 的执行上下文 {:?}：可能被忽略", contexts)
            },
            "hint": if known { Value::Null } else { json!("lane 走 attributes 透传；集群侧是否需要它是调度策略问题") },
        }));
    }
    if request
        .get("attributes")
        .and_then(|attrs| attrs.get("roi_trace"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        checks.push(json!({
            "id": "guard.roi_trace",
            "ok": true,
            "severity": "warning",
            "detail": "显式开启 ROI trace：需要 worker 侧策略允许，且 trace 只留 worker 本地",
            "hint": json!("常规作业请关掉；trace 不会进 manager，也不会出现在 rvb report 里"),
        }));
    }

    (checks, blockers)
}

/// 预检的输入既可以是现成的 `JobRequest` JSON，也可以是候选源码
/// （与 `rvb run` 同一套参数）。按扩展名区分：源码文件走 run 的构造路径。
fn is_source_file(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
        "c" | "h" | "cpp" | "cc" | "cxx" | "py" | "mlir"
    )
}

fn preflight(args: &PreflightArgs, http: &Http, fmt: Fmt) -> Outcome<i32> {
    let mut request = match &args.file {
        Some(file) if is_source_file(file) => {
            let runtime = args.job.runtime.clone().unwrap_or_default();
            let text = read_source(file)?;
            let inferred = infer_source_kind(file, &runtime);
            build_request(&args.job, Some((&text, inferred)))?
        }
        Some(file) => {
            let value = crate::load_json(file).map_err(|error| {
                Failure::usage("JOB_READ", format!("读取 {} 失败：{error}", file.display()))
            })?;
            match value.get("request") {
                Some(inner) => inner.clone(),
                None => value,
            }
        }
        None => build_request(&args.job, None)?,
    };
    let capabilities = fill_backend(http, &mut request)?;
    let (checks, blockers) = preflight_checks(&request, capabilities.as_ref());
    let payload = json!({
        "ok": blockers == 0,
        "base": http.base(),
        "mode": http.target().mode.as_str(),
        "blockers": blockers,
        "checks": checks,
        "request": request,
    });
    let code = if blockers > 0 { EXIT_USAGE } else { EXIT_OK };
    emit(fmt, &payload, || {
        let rows = checks
            .iter()
            .map(|check| {
                let ok = check.get("ok").and_then(Value::as_bool).unwrap_or(false);
                let severity = render::string_of(check, "severity").unwrap_or("info");
                let mark = if ok {
                    if severity == "warning" { "warn" } else { "ok" }
                } else {
                    "FAIL"
                };
                vec![
                    mark.to_string(),
                    render::string_of(check, "id").unwrap_or("?").to_string(),
                    render::string_of(check, "detail").unwrap_or("").to_string(),
                ]
            })
            .collect::<Vec<_>>();
        format!(
            "{}\n{} 个阻塞项；预检通过后可直接 `rvb run`/`rvb submit`",
            render::table(&["", "CHECK", "DETAIL"], &rows),
            blockers
        )
    })?;
    Ok(code)
}

// ---------------------------------------------------------------------------
// 提交与等待
// ---------------------------------------------------------------------------

fn envelope(http: &Http, request: &Value) -> Value {
    match http.mode() {
        Mode::Worker => json!({"request": request}),
        Mode::Manager => request.clone(),
    }
}

fn submit_request(http: &Http, request: &Value, fmt: Fmt) -> Outcome<Value> {
    let _ = fmt;
    let body = envelope(http, request);
    http.post_stage("/jobs", &body, "submit")
        .map_err(|failure| {
            if failure.exit == EXIT_USAGE {
                let hint = failure.hint.clone().unwrap_or_else(|| {
                    "`rvb preflight` 可以在提交前把契约与能力问题全部暴露出来".into()
                });
                failure.with_hint(hint)
            } else {
                failure
            }
        })
}

/// 等终态。进度写 stderr，stdout 只留最后一屏。
fn wait_job(http: &Http, value: Value) -> Outcome<Value> {
    let mut value = value;
    let started = Instant::now();
    let job_id = render::string_of(&value, "job_id")
        .ok_or_else(|| {
            Failure::new(
                "JOB_ID_MISSING",
                "submit",
                "响应里没有 job_id",
                EXIT_RUNTIME,
            )
        })?
        .to_string();
    let mut last_report = Instant::now();
    loop {
        let state = render::string_of(&value, "state")
            .unwrap_or("queued")
            .to_string();
        if is_terminal(&state) {
            return Ok(value);
        }
        if started.elapsed() > WAIT_BUDGET {
            return Err(Failure::new(
                "WAIT_BUDGET_EXCEEDED",
                "wait",
                format!("本地等待超过 1 小时，作业仍在 {state}；它仍可查询：{job_id}"),
                EXIT_TIMEOUT,
            ));
        }
        if last_report.elapsed() >= Duration::from_secs(5) {
            eprintln!("[{}s] {state}", started.elapsed().as_secs());
            last_report = Instant::now();
            let _ = std::io::stderr().flush();
        }
        value = http.get_stage(&format!("/jobs/{job_id}?wait=25"), "wait")?;
    }
}

fn is_terminal(state: &str) -> bool {
    matches!(state, "done" | "failed" | "timeout" | "canceled")
}

fn correctness(record: &Value) -> Option<bool> {
    record
        .get("evaluation")
        .and_then(|phase| phase.get("details"))
        .and_then(|details| details.get("correct"))
        .and_then(Value::as_bool)
}

fn finish_record(record: Value, fmt: Fmt) -> Outcome<i32> {
    let state = render::string_of(&record, "state")
        .unwrap_or("?")
        .to_string();
    let correct = correctness(&record);
    let code = crate::rvb::http::exit_for_job(&state, correct);
    let payload = json!({
        "ok": code == EXIT_OK,
        "job_id": render::string_of(&record, "job_id"),
        "state": state,
        "correct": correct,
        "job": record,
    });
    emit(fmt, &payload, || render::job_summary(&record))?;
    Ok(code)
}

fn run(args: &RunArgs, http: &Http, fmt: Fmt) -> Outcome<i32> {
    let text = read_source(&args.file)?;
    let runtime = args.job.runtime.clone().unwrap_or_default();
    let inferred = infer_source_kind(&args.file, &runtime);
    let mut request = build_request(&args.job, Some((&text, inferred)))?;
    fill_backend(http, &mut request)?;

    if let Some(path) = &args.save_job {
        write_job(path, &request)?;
    }
    if args.dry_run {
        let payload = json!({
            "ok": true,
            "dry_run": true,
            "base": http.base(),
            "mode": http.target().mode.as_str(),
            "envelope": envelope(http, &request),
        });
        return emit(fmt, &payload, || {
            let mut text =
                serde_json::to_string_pretty(&envelope(http, &request)).unwrap_or_default();
            if let Some(path) = &args.save_job {
                text.push_str(&format!("\n\n已写入 {}", path.display()));
            }
            text
        });
    }

    let value = submit_request(http, &request, fmt)?;
    let value = if args.wait {
        wait_job(http, value)?
    } else {
        value
    };
    finish_record(value, fmt)
}

fn write_job(path: &PathBuf, request: &Value) -> Outcome<()> {
    let text = serde_json::to_string_pretty(request)
        .map_err(|error| Failure::usage("JOB_WRITE", error.to_string()))?;
    std::fs::write(path, format!("{text}\n")).map_err(|error| {
        Failure::usage(
            "JOB_WRITE",
            format!("写入 {} 失败：{error}", path.display()),
        )
    })
}

fn submit(args: &SubmitArgs, http: &Http, fmt: Fmt) -> Outcome<i32> {
    let value = crate::load_json(&args.file).map_err(|error| {
        Failure::usage(
            "JOB_READ",
            format!("读取 {} 失败：{error}", args.file.display()),
        )
    })?;
    let request = match value.get("request") {
        Some(inner) => inner.clone(),
        None => value.clone(),
    };
    rvbench_protocol::validate("JobRequest", &request)
        .map_err(|error| Failure::usage("CONTRACT_INVALID", format!("{error:#}")))?;
    if args.dry_run {
        let payload = json!({
            "ok": true,
            "dry_run": true,
            "envelope": envelope(http, &request),
        });
        return emit(fmt, &payload, || {
            serde_json::to_string_pretty(&envelope(http, &request)).unwrap_or_default()
        });
    }
    let value = submit_request(http, &request, fmt)?;
    let value = if args.wait {
        wait_job(http, value)?
    } else {
        value
    };
    finish_record(value, fmt)
}

// ---------------------------------------------------------------------------
// 列表与详情
// ---------------------------------------------------------------------------

fn jobs(args: &JobsArgs, http: &Http, fmt: Fmt) -> Outcome<i32> {
    let value = http.get_stage("/jobs", "jobs")?;
    let mut records = value.as_array().cloned().unwrap_or_default();
    if let Some(state) = &args.state {
        records.retain(|record| render::string_of(record, "state") == Some(state.as_str()));
    }
    if let Some(op) = &args.op {
        records.retain(|record| {
            record
                .get("request")
                .and_then(|request| render::string_of(request, "op"))
                == Some(op.as_str())
        });
    }
    if let Some(runtime) = &args.runtime {
        records.retain(|record| {
            record
                .get("request")
                .and_then(|request| render::string_of(request, "runtime"))
                .map(|value| value.starts_with(runtime.as_str()))
                .unwrap_or(false)
        });
    }
    records.truncate(args.limit.max(1));
    let payload = json!({
        "ok": true,
        "count": records.len(),
        "jobs": records,
    });
    emit(fmt, &payload, || {
        if records.is_empty() {
            return "（没有匹配的任务）".to_string();
        }
        let rows = records
            .iter()
            .map(|record| {
                let request = record.get("request").cloned().unwrap_or(Value::Null);
                let shape = request
                    .get("shape")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .map(render::number)
                            .collect::<Vec<_>>()
                            .join("×")
                    })
                    .unwrap_or_else(|| "—".into());
                vec![
                    short_id(record),
                    render::state_text(record),
                    render::string_of(&request, "op").unwrap_or("—").to_string(),
                    render::string_of(&request, "dtype")
                        .unwrap_or("—")
                        .to_string(),
                    shape,
                    render::string_of(&request, "runtime")
                        .unwrap_or("—")
                        .to_string(),
                    render::string_of(record, "submitted_at")
                        .map(|value| value.chars().take(19).collect())
                        .unwrap_or_else(|| "—".into()),
                ]
            })
            .collect::<Vec<_>>();
        render::table(
            &[
                "JOB",
                "STATE",
                "OP",
                "DTYPE",
                "SHAPE",
                "RUNTIME",
                "SUBMITTED",
            ],
            &rows,
        )
    })
}

fn get(args: &GetArgs, http: &Http, fmt: Fmt) -> Outcome<i32> {
    let mut value = http.get_stage(&format!("/jobs/{}", args.job_id), "get")?;
    if args.wait {
        value = wait_job(http, value)?;
    }
    finish_record(value, fmt)
}

fn cancel(job_id: &str, http: &Http, fmt: Fmt) -> Outcome<i32> {
    let value = http.delete(&format!("/jobs/{job_id}"))?;
    let payload = json!({"ok": true, "job": value});
    emit(fmt, &payload, || {
        format!("已请求取消 {} → {}", job_id, render::state_text(&value))
    })
}

fn encode_query(params: &[(&str, String)]) -> String {
    let mut url = reqwest::Url::parse("http://placeholder.invalid").expect("static URL");
    {
        let mut pairs = url.query_pairs_mut();
        for (k, v) in params {
            pairs.append_pair(k, v);
        }
    }
    url.query().unwrap_or_default().to_string()
}

fn short_str(text: &str) -> String {
    text.chars().take(8).collect()
}

fn results(args: &FilterArgs, http: &Http, fmt: Fmt) -> Outcome<i32> {
    let mut params = vec![("limit", args.limit.max(1).to_string())];
    if let Some(op) = &args.op {
        params.push(("op", op.clone()));
    }
    if let Some(runtime) = &args.runtime {
        params.push(("runtime", runtime.clone()));
    }
    if let Some(kind) = &args.kind {
        params.push(("kind", kind.clone()));
    }
    let value = http.get_stage(&format!("/results?{}", encode_query(&params)), "results")?;
    let entries = value
        .get("items")
        .or_else(|| value.get("entries"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let payload = json!({"ok": true, "page": value});
    emit(fmt, &payload, || {
        if entries.is_empty() {
            return "（没有结果）".to_string();
        }
        let rows = entries
            .iter()
            .map(|entry| {
                let speedup = entry.get("speedup").and_then(Value::as_f64).or_else(|| {
                    match (
                        entry.get("reference_median_ms").and_then(Value::as_f64),
                        entry.get("median_ms").and_then(Value::as_f64),
                    ) {
                        (Some(r), Some(c)) if r > 0.0 && c > 0.0 => Some(r / c),
                        _ => None,
                    }
                });
                let correct_or_eligible = entry
                    .get("leaderboard_eligible")
                    .and_then(Value::as_bool)
                    .or_else(|| entry.get("correct").and_then(Value::as_bool))
                    .map(|ok| if ok { "yes" } else { "no" }.to_string())
                    .unwrap_or_else(|| "—".into());
                vec![
                    render::string_of(entry, "job_id")
                        .map(short_str)
                        .unwrap_or_else(|| "?".into()),
                    render::string_of(entry, "state").unwrap_or("—").to_string(),
                    entry
                        .get("median_ms")
                        .map(render::number)
                        .unwrap_or_else(|| "—".into()),
                    speedup
                        .map(|v| format!("{v:.2}x"))
                        .unwrap_or_else(|| "—".into()),
                    correct_or_eligible,
                ]
            })
            .collect::<Vec<_>>();
        render::table(&["JOB", "STATE", "MEDIAN_MS", "SPEEDUP", "PASS"], &rows)
    })
}

fn leaderboard(args: &FilterArgs, http: &Http, fmt: Fmt) -> Outcome<i32> {
    let mut params = vec![("limit", args.limit.max(1).to_string())];
    if let Some(op) = &args.op {
        params.push(("op", op.clone()));
    }
    if let Some(runtime) = &args.runtime {
        params.push(("runtime", runtime.clone()));
    }
    if let Some(metric) = &args.metric {
        params.push(("metric", metric.clone()));
    }
    if let Some(group_by) = &args.group_by {
        params.push(("group_by", group_by.clone()));
    }
    let value = http.get_stage(
        &format!("/leaderboard?{}", encode_query(&params)),
        "leaderboard",
    )?;
    let groups = value
        .get("groups")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let payload = json!({"ok": true, "page": value});
    emit(fmt, &payload, || {
        if groups.is_empty() {
            return "（榜单为空）".to_string();
        }
        let mut out = String::new();
        for group in groups {
            let key = group
                .get("group_id")
                .or_else(|| group.get("key"))
                .map(compact)
                .unwrap_or_else(|| "(group)".into());
            out.push_str(&format!("组 {key}\n"));
            let ranks = group
                .get("entries")
                .or_else(|| group.get("ranks"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let rows = ranks
                .iter()
                .map(|rank| {
                    let job = rank.get("job").unwrap_or(rank);
                    vec![
                        rank.get("rank")
                            .map(render::number)
                            .unwrap_or_else(|| "—".into()),
                        render::string_of(job, "job_id")
                            .map(short_str)
                            .unwrap_or_else(|| "—".into()),
                        job.get("median_ms")
                            .map(render::number)
                            .unwrap_or_else(|| "—".into()),
                        rank.get("speedup")
                            .or_else(|| job.get("speedup"))
                            .map(render::number)
                            .unwrap_or_else(|| "—".into()),
                        render::string_of(job, "worker_id")
                            .unwrap_or("—")
                            .to_string(),
                    ]
                })
                .collect::<Vec<_>>();
            out.push_str(&render::table(
                &["#", "JOB", "MEDIAN_MS", "SPEEDUP", "WORKER"],
                &rows,
            ));
            out.push('\n');
        }
        out.trim_end().to_string()
    })
}

fn hw(job_id: &str, http: &Http, fmt: Fmt) -> Outcome<i32> {
    let record = http.get_stage(&format!("/jobs/{job_id}"), "hw")?;
    let lines = render::hardware_lines(&record);
    let payload = json!({
        "ok": true,
        "job_id": job_id,
        "hardware": record
            .get("evaluation")
            .and_then(|phase| phase.get("hardware"))
            .cloned()
            .unwrap_or(Value::Null),
        "lines": lines,
    });
    emit(fmt, &payload, || lines.join("\n"))
}

// ---------------------------------------------------------------------------
// flags
// ---------------------------------------------------------------------------

/// 把命令行字符串解析成 JSON 值：能当 JSON 读就读，否则当字符串。
fn flag_value(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or_else(|_| json!(raw))
}

fn flags(action: &FlagsAction, http: &Http, fmt: Fmt) -> Outcome<i32> {
    match action {
        FlagsAction::List => {
            let value = http.get_stage("/flags", "flags")?;
            let flags = value
                .get("flags")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let payload = json!({"ok": true, "flags": value});
            emit(fmt, &payload, || {
                let rows = flags
                    .iter()
                    .map(|flag| {
                        vec![
                            render::string_of(flag, "key").unwrap_or("?").to_string(),
                            flag.get("value").map(compact).unwrap_or_else(|| "—".into()),
                            render::string_of(flag, "source").unwrap_or("—").to_string(),
                            render::string_of(flag, "settable")
                                .unwrap_or("—")
                                .to_string(),
                            flag.get("default")
                                .map(compact)
                                .unwrap_or_else(|| "—".into()),
                            flag.get("bounds")
                                .map(compact)
                                .unwrap_or_else(|| "—".into()),
                        ]
                    })
                    .collect::<Vec<_>>();
                format!(
                    "{}\n{} 个 flag（服务端动态闭集；settable=runtime 才能热改）",
                    render::table(
                        &["KEY", "VALUE", "SOURCE", "SETTABLE", "DEFAULT", "BOUNDS"],
                        &rows
                    ),
                    flags.len()
                )
            })
        }
        FlagsAction::Get { key } => {
            let value = http.get_stage(&format!("/flags/{key}"), "flags")?;
            let payload = json!({"ok": true, "flag": value});
            emit(fmt, &payload, || compact(&value))
        }
        FlagsAction::Set { key, value } => {
            let body = json!({"value": flag_value(value)});
            let response = http.post_stage(&format!("/flags/{key}"), &body, "flags")?;
            let payload = json!({"ok": true, "flag": response});
            emit(fmt, &payload, || {
                format!(
                    "已设置 {key} = {}（{}）",
                    response.get("value").map(compact).unwrap_or_default(),
                    render::string_of(&response, "source").unwrap_or("?")
                )
            })
        }
        FlagsAction::Unset { key } => {
            let response = http.delete(&format!("/flags/{key}"))?;
            let payload = json!({"ok": true, "flag": response});
            emit(fmt, &payload, || {
                format!(
                    "已重置 {key} → {}（{}）",
                    response.get("value").map(compact).unwrap_or_default(),
                    render::string_of(&response, "source").unwrap_or("?")
                )
            })
        }
        FlagsAction::Audit { limit } => {
            let value = http.get_stage(&format!("/flags/audit?limit={limit}"), "flags")?;
            let entries = value
                .get("entries")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let payload = json!({"ok": true, "audit": value});
            emit(fmt, &payload, || {
                if entries.is_empty() {
                    return "（没有审计记录）".to_string();
                }
                let rows = entries
                    .iter()
                    .map(|entry| {
                        let change = match (entry.get("old"), entry.get("new")) {
                            (Some(old), Some(new)) => {
                                format!("{} → {}", compact(old), compact(new))
                            }
                            _ => entry
                                .get("value")
                                .map(compact)
                                .unwrap_or_else(|| "—".into()),
                        };
                        vec![
                            render::string_of(entry, "at").unwrap_or("—").to_string(),
                            render::string_of(entry, "key").unwrap_or("—").to_string(),
                            change,
                            render::string_of(entry, "action")
                                .unwrap_or("—")
                                .to_string(),
                            render::string_of(entry, "remote")
                                .unwrap_or("—")
                                .to_string(),
                        ]
                    })
                    .collect::<Vec<_>>();
                render::table(&["AT", "KEY", "CHANGE", "ACTION", "REMOTE"], &rows)
            })
        }
    }
}

// ---------------------------------------------------------------------------
// Phase 4（2.0 反馈契约）
// ---------------------------------------------------------------------------

/// 端点已上线，404 只有两种真实含义：**作业不存在**，或**该作业还没有这一层产物**。
///
/// 端点上线前的 `FEEDBACK_CONTRACT_PENDING` 会把这两者都伪装成"契约还没做"，
/// 让调用方去等一个永远不会来的东西。
fn not_yet(what: &str, job_id: &str, layer: &str) -> Failure {
    Failure::new(
        "FEEDBACK_ARTIFACT_MISSING",
        "feedback",
        format!("{what}: 作业 {job_id} 没有 {layer}"),
        EXIT_RUNTIME,
    )
    .with_hint(format!(
        "作业不存在时会返回 404；已存在但缺 {layer} 说明采集还没完成（worker 终态落盘后 \
         manager 才拉取），稍后重试即可。隐藏用例的原始日志一律不可读，改用 `rvb report`"
    ))
    .retryable(true)
}

/// L1：只读不可变存证。人类视图只挑"存证要点"，完整结构走 `--json`。
fn result(job_id: &str, http: &Http, fmt: Fmt) -> Outcome<i32> {
    match http.get_stage(&format!("/jobs/{job_id}/result"), "result") {
        Ok(value) => {
            let payload = json!({"ok": true, "job_id": job_id, "result": value});
            emit(fmt, &payload, || {
                let verdict = value.get("verdict").cloned().unwrap_or(Value::Null);
                let metrics = value.get("metrics").cloned().unwrap_or(Value::Null);
                let fingerprint = value
                    .get("environment_fingerprint")
                    .cloned()
                    .unwrap_or(Value::Null);
                let candidate = metrics.get("candidate_ms").cloned().unwrap_or(Value::Null);
                let mut lines = Vec::new();
                lines.push(format!(
                    "verdict      {}{}",
                    render::string_of(&verdict, "state").unwrap_or("—"),
                    match verdict.get("leaderboard_eligible").and_then(Value::as_bool) {
                        Some(true) => " · leaderboard eligible",
                        Some(false) => " · NOT eligible",
                        None => "",
                    }
                ));
                if let Some(median) = candidate.get("median").and_then(Value::as_f64) {
                    lines.push(format!(
                        "candidate    median {median:.3} ms ({} samples, cv {})",
                        candidate
                            .get("samples")
                            .and_then(Value::as_array)
                            .map(Vec::len)
                            .unwrap_or(0),
                        render::number(candidate.get("cv").unwrap_or(&Value::Null))
                    ));
                }
                if let Some(reference) = metrics.get("reference_ms").filter(|v| !v.is_null()) {
                    lines.push(format!(
                        "reference    {} median {} ms",
                        render::string_of(reference, "reference").unwrap_or("—"),
                        render::number(reference.get("median").unwrap_or(&Value::Null))
                    ));
                }
                if let Some(speedup) = metrics.get("speedup").and_then(Value::as_f64) {
                    lines.push(format!("speedup      {speedup:.2}x"));
                }
                lines.push(format!(
                    "target       {} · {}@{} · {}",
                    render::string_of(&fingerprint, "board_id").unwrap_or("—"),
                    fingerprint
                        .get("runtime")
                        .and_then(|runtime| runtime.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or("—"),
                    fingerprint
                        .get("runtime")
                        .and_then(|runtime| runtime.get("version"))
                        .and_then(Value::as_str)
                        .unwrap_or("—"),
                    render::string_of(&fingerprint, "env_id").unwrap_or("—")
                ));
                let hw = metrics.get("hw_summary").cloned().unwrap_or(Value::Null);
                lines.extend(render::hardware_lines_value(&hw));
                lines.join("\n")
            })
        }
        Err(failure) if failure.is_not_found() => Err(not_yet("rvb result", job_id, "L1 result")),
        Err(failure) => Err(failure),
    }
}

fn report(job_id: &str, http: &Http, fmt: Fmt) -> Outcome<i32> {
    match http.get_stage(&format!("/jobs/{job_id}/report"), "report") {
        Ok(value) => {
            let payload = json!({"ok": true, "job_id": job_id, "report": value});
            emit(fmt, &payload, || {
                let mut out = String::new();
                if let Some(summary) = render::string_of(&value, "summary") {
                    out.push_str(&format!("summary      {summary}\n"));
                }
                for (label, key) in [("stage", "stage"), ("outcome", "outcome")] {
                    if let Some(field) = render::string_of(&value, key) {
                        out.push_str(&format!("{label:<12} {field}\n"));
                    }
                }
                if let Some(error) = value.get("error").filter(|value| !value.is_null()) {
                    out.push_str(&format!(
                        "error        {} — {}\n",
                        render::string_of(error, "code").unwrap_or("?"),
                        render::string_of(error, "message").unwrap_or("")
                    ));
                    if let Some(hint) = render::string_of(error, "hint") {
                        out.push_str(&format!("hint         {hint}\n"));
                    }
                }
                if let Some(hints) = value
                    .get("performance")
                    .and_then(|performance| performance.get("bottleneck_hints"))
                    .and_then(Value::as_array)
                {
                    for hint in hints {
                        out.push_str(&format!(
                            "hint         {}\n",
                            render::string_of(hint, "message")
                                .or_else(|| hint.as_str())
                                .unwrap_or("")
                        ));
                    }
                }
                out.trim_end().to_string()
            })
        }
        Err(failure) if failure.is_not_found() => Err(not_yet("rvb report", job_id, "L2 report")),
        Err(failure) => Err(failure),
    }
}

fn logs(args: &LogsArgs, http: &Http, fmt: Fmt) -> Outcome<i32> {
    let mut params: Vec<(&str, String)> = Vec::new();
    if let Some(stage) = &args.stage {
        params.push(("stage", stage.clone()));
    }
    if let Some(stream) = &args.stream {
        params.push(("stream", stream.clone()));
    }
    params.push(("offset", args.offset.to_string()));
    params.push(("limit", args.limit.to_string()));
    let path = format!("/jobs/{}/logs?{}", args.job_id, encode_query(&params));
    match http.get_stage(&path, "logs") {
        Ok(value) => {
            if args.raw {
                if let Some(text) = value.as_str() {
                    print!("{text}");
                } else if let Some(text) = value.get("content").and_then(Value::as_str) {
                    print!("{text}");
                } else {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&value).unwrap_or_default()
                    );
                }
                return Ok(EXIT_OK);
            }
            let payload = json!({"ok": true, "job_id": args.job_id, "logs": value});
            emit(fmt, &payload, || {
                if let Some(text) = value.get("content").and_then(Value::as_str) {
                    return text.to_string();
                }
                serde_json::to_string_pretty(&value).unwrap_or_default()
            })
        }
        Err(failure) if failure.is_not_found() => {
            Err(not_yet("rvb logs", &args.job_id, "该阶段的 L3 日志"))
        }
        Err(failure) => Err(failure),
    }
}

fn replay(args: &ReplayArgs, http: &Http, fmt: Fmt) -> Outcome<i32> {
    let mut body = json!({"mode": args.replay_mode});
    if let Some(backend) = &args.backend {
        body["backend"] = json!(backend);
    }
    let path = format!("/jobs/{}/replay", args.job_id);
    match http.post_stage(&path, &body, "replay") {
        Ok(value) => {
            let value = if args.wait {
                wait_job(http, value)?
            } else {
                value
            };
            let payload = json!({"ok": true, "replay": value});
            emit(fmt, &payload, || {
                format!(
                    "已回放 → {}（{}）",
                    value.get("job_id").and_then(Value::as_str).unwrap_or("?"),
                    render::string_of(&value, "state").unwrap_or("queued")
                )
            })
        }
        Err(failure) if failure.is_not_found() => {
            Err(not_yet("rvb replay", &args.job_id, "可回放的作业记录"))
        }
        Err(failure) => Err(failure),
    }
}

fn compare(base_job: &str, target_job: &str, http: &Http, fmt: Fmt) -> Outcome<i32> {
    let query = encode_query(&[
        ("base", base_job.to_string()),
        ("target", target_job.to_string()),
    ]);
    let path = format!("/compare?{query}");
    match http.get_stage(&path, "compare") {
        Ok(value) => {
            let payload = json!({"ok": true, "compare": value});
            emit(fmt, &payload, || {
                let comparable = value
                    .get("comparable")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let mut out = format!("comparable   {comparable}\n");
                if let Some(diffs) = value.get("differences").and_then(Value::as_array) {
                    for diff in diffs {
                        out.push_str(&format!(
                            "difference   {}\n",
                            diff.as_str()
                                .map(str::to_owned)
                                .unwrap_or_else(|| compact(diff))
                        ));
                    }
                }
                // 口径原样打出：comparable=false 时 delta 仍然给，
                // 读的人必须能自己判断这些数值不值得采信。
                if let Some(context) = value.get("context") {
                    for side in ["base", "target"] {
                        if let Some(entry) = context.get(side) {
                            out.push_str(&format!(
                                "{side:<12} board {} · runtime {} · cluster {} · spec {} · priv {} · roi_gated {}\n",
                                render::string_of(entry, "board_id").unwrap_or("—"),
                                entry
                                    .get("runtime")
                                    .and_then(|r| render::string_of(r, "id"))
                                    .unwrap_or("—"),
                                render::string_of(entry, "cluster").unwrap_or("—"),
                                render::string_of(entry, "hw_spec").unwrap_or("—"),
                                render::string_of(entry, "hw_privilege").unwrap_or("—"),
                                entry
                                    .get("hw_roi_gated")
                                    .map(|v| v.to_string())
                                    .unwrap_or_else(|| "—".into()),
                            ));
                        }
                    }
                }
                if let Some(delta) = value.get("median_delta_ms") {
                    out.push_str(&format!("median_delta {}\n", render::number(delta)));
                }
                if let Some(ratio) = value.get("speedup_ratio") {
                    out.push_str(&format!("speedup_ratio {}\n", render::number(ratio)));
                }
                out.trim_end().to_string()
            })
        }
        Err(failure) if failure.is_not_found() => Err(Failure::new(
            "COMPARE_JOB_NOT_FOUND",
            "feedback",
            format!("对比失败：作业 {base_job} 或 {target_job} 不存在（或不属于你）"),
            EXIT_RUNTIME,
        )
        .with_hint("两个 job_id 都必须存在且当前身份可见；用 `rvb jobs` 核对")
        .retryable(false)),
        Err(failure) => Err(failure),
    }
}
