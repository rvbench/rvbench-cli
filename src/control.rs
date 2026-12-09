use anyhow::{Result, ensure};
use clap::Subcommand;
use rvbench_protocol::{JobRecord, JobRequest, WorkerSubmission, terminal, validate};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
#[derive(Subcommand)]
pub enum Action {
    Submit {
        file: PathBuf,
        #[arg(long)]
        direct: bool,
        #[arg(long)]
        wait: bool,
        /// Runtime id, optionally pinned: `triton` or `triton@0.3.1`.
        #[arg(long, value_name = "ID[@VER]", value_parser = runtime_ref)]
        runtime: Option<String>,
        /// Source dialect of `source`; requires `--runtime`.
        #[arg(
            long,
            value_name = "c|python|triton|mlir",
            value_parser = ["c", "python", "triton", "mlir"],
            requires = "runtime"
        )]
        source_kind: Option<String>,
        /// Candidate entry symbol; requires `--runtime`.
        #[arg(
            long,
            value_name = "SYMBOL",
            value_parser = entry_symbol,
            requires = "runtime"
        )]
        entry: Option<String>,
    },
    Get {
        job_id: String,
        #[arg(long)]
        wait: bool,
    },
    /// 打印一个任务的硬件指标（扁平表，来自 /jobs/{id}/hw-metrics）。
    Hw {
        job_id: String,
    },
    Jobs,
    Workers,
    Capabilities,
    Cancel {
        job_id: String,
    },
    Drain {
        worker_id: String,
    },
}
/// 与合同 `RuntimeRef.pattern` 一致的本地形状校验：非法 id 不进请求。
fn runtime_ref(value: &str) -> Result<String, String> {
    let (id, version) = match value.split_once('@') {
        Some((id, version)) => (id, Some(version)),
        None => (value, None),
    };
    let id_ok = id.len() <= 32
        && id.starts_with(|c: char| c.is_ascii_lowercase())
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    let version_ok = version.is_none_or(|version| {
        let parts: Vec<&str> = version.split('.').collect();
        (2..=3).contains(&parts.len())
            && parts
                .iter()
                .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
    });
    if id_ok && version_ok {
        Ok(value.to_owned())
    } else {
        Err(format!(
            "`{value}` 不是合法的 runtime 引用；期望 ID[@MAJOR.MINOR[.PATCH]]，ID 为 [a-z][a-z0-9-]{{0,31}}"
        ))
    }
}

/// 扁平表：报表和人工核对都读这一份，字段口径与 API 完全一致，不做本地换算。
fn print_hardware(value: &Value) {
    let job = value["job_id"].as_str().unwrap_or("?");
    let Some(hardware) = value["hardware"].as_object() else {
        let reason = value["reason"].as_str().unwrap_or("worker 未启用采集");
        println!("{job}: 未采集硬件指标（{reason}）");
        return;
    };
    let scope = &hardware["scope"];
    println!(
        "{job}  perf {}  kernel {}  采样 {} 轮  主簇 {}",
        hardware["perf_version"].as_str().unwrap_or("—"),
        hardware["kernel"].as_str().unwrap_or("—"),
        scope["samples"].as_i64().unwrap_or(0),
        scope["cluster"].as_str().unwrap_or("—"),
    );
    if hardware["unstable"].as_bool() == Some(true) {
        println!("注意：重复采样变异系数超过 5%，该 run 不参与排行榜。");
    }
    let rows: Vec<[String; 4]> = value["flat"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| {
            [
                row["name"].as_str().unwrap_or("?").to_string(),
                match row["value"].as_f64() {
                    Some(v) if v.fract() == 0.0 && v.abs() < 1e15 => format!("{v:.0}"),
                    Some(v) => format!("{v:.6}"),
                    None => "—".into(),
                },
                row["unit"].as_str().unwrap_or("").to_string(),
                row["cluster"].as_str().unwrap_or("").to_string(),
            ]
        })
        .collect();
    let name_width = rows
        .iter()
        .map(|row| row[0].len())
        .chain(std::iter::once(4))
        .max()
        .unwrap_or(4);
    let value_width = rows
        .iter()
        .map(|row| row[1].len())
        .chain(std::iter::once(5))
        .max()
        .unwrap_or(5);
    println!(
        "{:<name_width$}  {:>value_width$}  {:<10}  CLUSTER",
        "NAME", "VALUE", "UNIT"
    );
    for row in rows {
        println!(
            "{:<name_width$}  {:>value_width$}  {:<10}  {}",
            row[0], row[1], row[2], row[3]
        );
    }
}

/// 与合同 `JobRequest.entry` 的 pattern 一致。
fn entry_symbol(value: &str) -> Result<String, String> {
    let mut chars = value.chars();
    let head_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    if head_ok && value.len() <= 64 && chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        Ok(value.to_owned())
    } else {
        Err(format!(
            "`{value}` 不是合法的入口符号；期望 [A-Za-z_][A-Za-z0-9_]{{0,63}}"
        ))
    }
}

/// manager 控制面。契约 1.5.0 起 `implementation` 已从 wire 删除，
/// `--legacy` / `spacemit-ep` 的旧映射一并移除：请求只认 `runtime` + `source_kind` + `entry`。
pub fn run(base: Option<&str>, action: &Action) -> Result<i32> {
    let base = base
        .unwrap_or("http://127.0.0.1:18800")
        .trim_end_matches('/');
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(35))
        .build()?;
    let (method, path, body, wait) = match action {
        Action::Submit {
            file,
            direct,
            wait,
            runtime,
            source_kind,
            entry,
        } => {
            let mut value: Value = crate::load_json(file)?;
            if let Some(runtime) = runtime {
                value["runtime"] = json!(runtime);
                if let Some(source_kind) = source_kind {
                    value["source_kind"] = json!(source_kind);
                }
                if let Some(entry) = entry {
                    value["entry"] = json!(entry);
                }
            }
            // 1.5.0 明确拒绝未知属性：旧文件里残留的 implementation 直接清掉，
            // 避免"升级后同一份 job.json 突然 400"。
            if let Some(object) = value.as_object_mut() {
                object.remove("implementation");
            }
            validate("JobRequest", &value)?;
            let request: JobRequest = serde_json::from_value(value.clone())?;
            (
                reqwest::Method::POST,
                "/jobs".into(),
                Some(if *direct {
                    serde_json::to_value(WorkerSubmission {
                        request,
                        assignment: None,
                    })?
                } else {
                    value
                }),
                *wait,
            )
        }
        Action::Get { job_id, wait } => {
            (reqwest::Method::GET, format!("/jobs/{job_id}"), None, *wait)
        }
        Action::Hw { job_id } => (
            reqwest::Method::GET,
            format!("/jobs/{job_id}/hw-metrics?format=flat"),
            None,
            false,
        ),
        Action::Jobs => (reqwest::Method::GET, "/jobs".into(), None, false),
        Action::Workers => (reqwest::Method::GET, "/cluster/workers".into(), None, false),
        Action::Capabilities => (reqwest::Method::GET, "/capabilities".into(), None, false),
        Action::Cancel { job_id } => (
            reqwest::Method::DELETE,
            format!("/jobs/{job_id}"),
            None,
            false,
        ),
        Action::Drain { worker_id } => (
            reqwest::Method::POST,
            format!("/cluster/workers/{worker_id}/drain"),
            None,
            false,
        ),
    };
    let mut req = client.request(method, format!("{base}{path}"));
    if let Some(header) = crate::auth::bearer_header(base) {
        req = req.header("Authorization", header);
    }
    if let Some(body) = body {
        req = req.json(&body);
    }
    let response = req.send()?;
    let status = response.status();
    let text = response.text()?;
    let mut value: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(_) => anyhow::bail!("HTTP {status} with non-JSON body: {}", text.trim()),
    };
    ensure!(status.is_success(), "HTTP {status}: {value}");
    if matches!(action, Action::Hw { .. }) {
        print_hardware(&value);
        return Ok(0);
    }
    if wait {
        validate("JobRecord", &value)?;
        let until = Instant::now() + Duration::from_secs(3600);
        loop {
            let record: JobRecord = serde_json::from_value(value.clone())?;
            if terminal(&record.state) {
                break;
            }
            ensure!(
                Instant::now() < until,
                "wait exceeded one hour; job remains queryable"
            );
            let mut poll_req = client.get(format!("{base}/jobs/{}?wait=25", record.job_id));
            if let Some(header) = crate::auth::bearer_header(base) {
                poll_req = poll_req.header("Authorization", header);
            }
            let poll_resp = poll_req.send()?;
            let poll_status = poll_resp.status();
            let poll_text = poll_resp.text()?;
            value = match serde_json::from_str(&poll_text) {
                Ok(v) => v,
                Err(_) => {
                    anyhow::bail!(
                        "HTTP {poll_status} with non-JSON body: {}",
                        poll_text.trim()
                    )
                }
            };
            ensure!(poll_status.is_success(), "HTTP {poll_status}: {value}");
            validate("JobRecord", &value)?;
        }
    }
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(0)
}
