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
        /// Runtime id, optionally pinned: `spacemit-triton` or `spacemit-triton@0.3`.
        #[arg(long, value_name = "ID[@VER]", value_parser = runtime_ref)]
        runtime: Option<String>,
        /// Source dialect of `source`; requires `--runtime`.
        #[arg(
            long,
            value_name = "c|python|triton|mlir",
            value_parser = ["c", "python", "triton", "mlir"],
            requires = "runtime",
            conflicts_with = "legacy"
        )]
        source_kind: Option<String>,
        /// Candidate entry symbol; requires `--runtime`.
        #[arg(
            long,
            value_name = "SYMBOL",
            value_parser = entry_symbol,
            requires = "runtime",
            conflicts_with = "legacy"
        )]
        entry: Option<String>,
        /// Write the deprecated `implementation` field instead of the new `runtime`.
        #[arg(long)]
        legacy: bool,
    },
    Get {
        job_id: String,
        #[arg(long)]
        wait: bool,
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

/// 旧字段 `implementation` 只能由两个已知 runtime id 反推，其余一律不猜。
fn legacy_implementation(runtime: &str) -> Option<&'static str> {
    match rvbench_protocol::split_runtime_ref(runtime).0 {
        rvbench_protocol::RUNTIME_EP => Some("native-c"),
        rvbench_protocol::RUNTIME_TRITON => Some("triton"),
        _ => None,
    }
}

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
            legacy,
        } => {
            let mut value: Value = crate::load_json(file)?;
            if let Some(runtime) = runtime {
                if *legacy {
                    let Some(implementation) = legacy_implementation(runtime) else {
                        eprintln!(
                            "--legacy 无法把 runtime `{runtime}` 反推为 implementation；\
                             只有 {} 与 {} 有旧写法",
                            rvbench_protocol::RUNTIME_EP,
                            rvbench_protocol::RUNTIME_TRITON
                        );
                        return Ok(2);
                    };
                    // 旧写法只带 implementation，同一份文件里残留的新字段一并去掉。
                    if let Some(object) = value.as_object_mut() {
                        object.remove("runtime");
                        object.remove("source_kind");
                        object.remove("entry");
                    }
                    value["implementation"] = json!(implementation);
                } else {
                    value["runtime"] = json!(runtime);
                    if let Some(source_kind) = source_kind {
                        value["source_kind"] = json!(source_kind);
                    }
                    if let Some(entry) = entry {
                        value["entry"] = json!(entry);
                    }
                }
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
    let mut value: Value = response.json()?;
    ensure!(status.is_success(), "HTTP {status}: {value}");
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
            value = client
                .get(format!("{base}/jobs/{}?wait=25", record.job_id))
                .send()?
                .error_for_status()?
                .json()?;
            validate("JobRecord", &value)?;
        }
    }
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(0)
}
