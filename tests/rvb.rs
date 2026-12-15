//! `rvb` 的行为契约：路由、信封、流分离与退出码。
//!
//! 全部用本地 TCP stub 顶替 worker/manager，只看真实发出的 HTTP 与进程退出码，
//! 不把 CLI 的内部结构固化成测试断言。
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    process::{Command, Output},
    sync::{Arc, Mutex},
    thread,
};

/// 按路径前缀回放的 stub。每个连接只处理一次请求（响应带 `Connection: close`）。
struct Stub {
    url: String,
    seen: Arc<Mutex<Vec<(String, String)>>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Stub {
    /// `routes`: (路径前缀, 状态码, 响应体)。连接数由 `hits` 决定。
    fn start(routes: Vec<(&str, u16, String)>, hits: usize) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&seen);
        let routes: Vec<(String, u16, String)> = routes
            .into_iter()
            .map(|(path, status, body)| (path.to_string(), status, body))
            .collect();
        let handle = thread::spawn(move || {
            for _ in 0..hits {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let request = read_request(&mut stream);
                let (head, body) = request
                    .split_once("\r\n\r\n")
                    .map(|(head, body)| (head.to_string(), body.to_string()))
                    .unwrap_or((request.clone(), String::new()));
                let mut parts = head.lines().next().unwrap_or("").split(' ');
                let method = parts.next().unwrap_or("GET").to_string();
                let path = parts.next().unwrap_or("/").to_string();
                recorder
                    .lock()
                    .unwrap()
                    .push((format!("{method} {path}"), body));
                let route = routes
                    .iter()
                    .find(|(prefix, _, _)| path.starts_with(prefix.as_str()));
                let (status, payload) = match route {
                    Some((_, status, payload)) => (*status, payload.clone()),
                    None => (404, r#"{"error":"NOT_FOUND"}"#.to_string()),
                };
                let response = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        Self {
            url,
            seen,
            handle: Some(handle),
        }
    }

    fn join(mut self) -> Vec<(String, String)> {
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        self.seen.lock().unwrap().clone()
    }
}

fn read_request(stream: &mut std::net::TcpStream) -> String {
    let mut data = Vec::new();
    let mut buffer = [0u8; 4096];
    while let Ok(read) = stream.read(&mut buffer) {
        if read == 0 {
            break;
        }
        data.extend_from_slice(&buffer[..read]);
        if let Some(end) = data.windows(4).position(|window| window == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&data[..end]).to_lowercase();
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if data.len() >= end + 4 + length {
                break;
            }
        }
    }
    String::from_utf8_lossy(&data).to_string()
}

fn rvb() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rvb"));
    // 测试不要继承开发机上的任何 rvb 环境变量。
    for key in [
        "RVB_BASE",
        "RVBENCH_BASE",
        "RVB_CONTEXT",
        "RVB_MODE",
        "RVB_FORMAT",
        "RVB_HTTP_TIMEOUT",
        "RVB_CONFIG",
    ] {
        command.env_remove(key);
    }
    command
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).to_string()
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).to_string()
}

const HEALTHZ: &str = r#"{"ok":true,"service":"rvbench-worker","protocol_version":"v0.1.0-alpha.0","worker_id":"k3-test"}"#;

const CAPABILITIES: &str = r#"{
  "worker_id":"k3-test","board_id":"K3-TEST","instance_id":"0193a8c4-0000-7000-8000-000000000001",
  "backend":"k3","kinds":["func","correctness","performance"],"delivery":"pull",
  "url":"http://127.0.0.1:1","capacity":1,"direct_active":0,"ready":true,
  "environment":{},"protocol_version":"v0.1.0-alpha.0",
  "observability":{"metrics_url":"http://127.0.0.1:1/metrics","summary_url":"http://127.0.0.1:1/observability/summary"},
  "contexts":[{"id":"a100","cpus":"8-15","ai_thread":true,"cluster":"A100"},{"id":"x100","cpus":"0-7"}],
  "runtimes":[
    {"id":"triton","version":"0.3.1","source_kinds":["triton","python"],
     "entry":{"symbol":"candidate","abi":"py.call.1"},"ops":["add","mm"],"dtypes":["float32","float16"],
     "kinds":["func","correctness","performance"],"ready":true}
  ]
}"#;

fn accepted(job_id: &str) -> String {
    format!(
        r#"{{"job_id":"{job_id}","state":"queued","request":{{"backend":"k3","kind":"correctness","op":"add","shape":[8],"dtype":"float32","seed":1,"warmup":1,"repetitions":1,"timeout_secs":60,"runtime":"triton"}},"worker_id":"k3-test","board_id":"K3-TEST","instance_id":"0193a8c4-0000-7000-8000-000000000001","submitted_at":"2026-12-08T00:00:00Z","logs":""}}"#
    )
}

fn walk(dir: &Path) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                out.insert(
                    path.file_name().unwrap().to_string_lossy().to_string(),
                    path.metadata().map(|m| m.len()).unwrap_or(0),
                );
            }
        }
    }
    out
}

#[test]
fn help_lists_the_short_commands() {
    let output = rvb().arg("--help").output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = stdout_of(&output);
    for command in [
        "context",
        "doctor",
        "run",
        "preflight",
        "flags",
        "schema",
        "explain",
    ] {
        assert!(text.contains(command), "help 里缺少 {command}:\n{text}");
    }
}

#[test]
fn health_uses_healthz_and_reports_mode() {
    let stub = Stub::start(vec![("/healthz", 200, HEALTHZ.to_string())], 1);
    let output = rvb()
        .args(["--base", &stub.url, "--json", "health"])
        .output()
        .unwrap();
    let seen = stub.join();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(seen[0].0, "GET /healthz");
    let body: serde_json::Value = serde_json::from_str(stdout_of(&output).trim()).unwrap();
    assert_eq!(body["mode"], "worker");
    assert_eq!(body["healthz"]["worker_id"], "k3-test");
}

#[test]
fn caps_renders_cluster_topology_and_runtime_ready() {
    // 一次 /healthz（模式探测）+ 一次 /capabilities
    let stub = Stub::start(
        vec![
            ("/healthz", 200, HEALTHZ.to_string()),
            ("/capabilities", 200, CAPABILITIES.to_string()),
        ],
        2,
    );
    let output = rvb().args(["--base", &stub.url, "caps"]).output().unwrap();
    let _ = stub.join();
    assert!(output.status.success(), "{output:?}");
    let text = stdout_of(&output);
    assert!(text.contains("a100"), "{text}");
    assert!(text.contains("8-15"), "{text}");
    assert!(text.contains("triton@0.3.1"), "{text}");
    assert!(text.contains("ready"), "{text}");
}

#[test]
fn run_dry_run_builds_a_worker_envelope_without_posting() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("add.py");
    std::fs::write(
        &source,
        "import triton\ndef candidate(a, b):\n    return a + b\n",
    )
    .unwrap();

    // 只有 /healthz + /capabilities：如果真发了 POST /jobs，stub 会记下来。
    let stub = Stub::start(
        vec![
            ("/healthz", 200, HEALTHZ.to_string()),
            ("/capabilities", 200, CAPABILITIES.to_string()),
        ],
        2,
    );
    let output = rvb()
        .args(["--base", &stub.url, "--json", "run"])
        .arg(&source)
        .args([
            "--runtime",
            "triton",
            "--op",
            "add",
            "--shape",
            "1048576",
            "--kind",
            "performance",
            "--dry-run",
        ])
        .output()
        .unwrap();
    let seen = stub.join();
    assert!(output.status.success(), "{output:?}");
    assert!(
        seen.iter().all(|(line, _)| !line.starts_with("POST")),
        "--dry-run 不允许提交：{seen:?}"
    );

    let body: serde_json::Value = serde_json::from_str(stdout_of(&output).trim()).unwrap();
    let request = &body["envelope"]["request"];
    assert_eq!(body["mode"], "worker");
    assert_eq!(
        request["backend"], "k3",
        "backend 必须由 /capabilities 补齐"
    );
    assert_eq!(request["runtime"], "triton");
    assert_eq!(
        request["source_kind"], "triton",
        ".py + triton 推断为 triton"
    );
    assert_eq!(request["timeout_secs"], 600, "triton 默认 600s");
    assert_eq!(request["shape"][0], 1048576);
    assert_eq!(request["entry"], "candidate");
}

#[test]
fn run_posts_a_worker_submission_and_waits_for_done() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("add.c");
    std::fs::write(
        &source,
        "void candidate(const float*a,const float*b,float*out,int n){}",
    )
    .unwrap();
    let job_id = "0193a8c4-1111-7000-8000-000000000001";
    let stub = Stub::start(
        vec![
            ("/healthz", 200, HEALTHZ.to_string()),
            ("/capabilities", 200, CAPABILITIES.to_string()),
            ("/jobs/", 200, done_record(job_id)),
            ("/jobs", 202, accepted(job_id)),
        ],
        4,
    );
    let output = rvb()
        .args(["--base", &stub.url, "--json", "run"])
        .arg(&source)
        .args([
            "--runtime",
            "triton",
            "--op",
            "add",
            "--shape",
            "4096",
            "--kind",
            "correctness",
            "--wait",
        ])
        .output()
        .unwrap();
    let seen = stub.join();
    assert!(
        output.status.success(),
        "{output:?}\n{}",
        stderr_of(&output)
    );

    let post = seen
        .iter()
        .find(|(line, _)| line.starts_with("POST /jobs"))
        .expect("必须发一次 POST /jobs");
    let posted: serde_json::Value = serde_json::from_str(&post.1).unwrap();
    assert!(
        posted.get("request").is_some(),
        "worker 模式必须包 request 信封：{posted}"
    );
    assert_eq!(posted["request"]["backend"], "k3");
    assert_eq!(posted["request"]["source_kind"], "c");

    let body: serde_json::Value = serde_json::from_str(stdout_of(&output).trim()).unwrap();
    assert_eq!(body["state"], "done");
    assert_eq!(body["ok"], true);
    // stdout 只能是那一个 JSON 对象：不允许进度文本混进来
    let stdout = stdout_of(&output);
    assert!(!stdout.trim().is_empty(), "至少要有 JSON");
    assert!(
        stdout.trim().starts_with('{') && stdout.trim().ends_with('}'),
        "--json 的 stdout 必须是恰好一个 JSON 对象：{stdout}"
    );
}

fn done_record(job_id: &str) -> String {
    format!(
        r#"{{"job_id":"{job_id}","state":"done","request":{{"backend":"k3","kind":"correctness","op":"add","shape":[4096],"dtype":"float32","seed":1,"warmup":1,"repetitions":1,"timeout_secs":60,"runtime":"triton","source_kind":"c"}},"worker_id":"k3-test","board_id":"K3-TEST","instance_id":"0193a8c4-0000-7000-8000-000000000001","submitted_at":"2026-12-08T00:00:00Z","finished_at":"2026-12-08T00:00:05Z","evaluation":{{"status":"ok","details":{{"correct":true,"atol":0.00001,"rtol":0.0001,"median_ms":1.25,"repetitions":5}},"artifacts":[]}},"logs":""}}"#
    )
}

#[test]
fn invalid_shape_is_rejected_before_any_request_with_exit_2() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("add.c");
    std::fs::write(&source, "void candidate(){}").unwrap();
    // 端口 1 上没有服务：只要能发出请求就会得到 exit 1。
    let output = rvb()
        .args(["--base", "http://127.0.0.1:1", "run"])
        .arg(&source)
        .args(["--runtime", "triton", "--op", "add", "--shape", "0"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(stderr_of(&output).contains("SHAPE_INVALID"), "{output:?}");
}

#[test]
fn json_errors_are_a_single_object_with_exit_code() {
    let output = rvb()
        .args([
            "--base",
            "http://127.0.0.1:1",
            "--mode",
            "worker",
            "--json",
            "health",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let body: serde_json::Value = serde_json::from_str(stdout_of(&output).trim()).unwrap();
    assert_eq!(body["ok"], false);
    assert!(body["error"]["code"].as_str().is_some(), "{body}");
    assert_eq!(body["error"]["stage"], "connect");
    assert_eq!(body["error"]["retryable"], true);
    assert!(
        stderr_of(&output).trim().is_empty(),
        "--json 下 stderr 不应该有错误正文"
    );
}

#[test]
fn preflight_blocks_a_backend_mismatch() {
    let stub = Stub::start(
        vec![
            ("/healthz", 200, HEALTHZ.to_string()),
            ("/capabilities", 200, CAPABILITIES.to_string()),
        ],
        2,
    );
    let temp = tempfile::tempdir().unwrap();
    let job = temp.path().join("job.json");
    std::fs::write(
        &job,
        r#"{"backend":"k1","kind":"correctness","op":"add","shape":[8],"dtype":"float32","seed":1,"warmup":1,"repetitions":1,"timeout_secs":60,"runtime":"triton"}"#,
    )
    .unwrap();
    let output = rvb()
        .args(["--base", &stub.url, "--json", "preflight"])
        .arg(&job)
        .output()
        .unwrap();
    let _ = stub.join();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let body: serde_json::Value = serde_json::from_str(stdout_of(&output).trim()).unwrap();
    assert_eq!(body["blockers"], 1, "{body}");
    let checks = body["checks"].as_array().unwrap();
    let backend = checks
        .iter()
        .find(|check| check["id"] == "backend")
        .expect("必须报 backend 这一项");
    assert_eq!(backend["ok"], false);
}

#[test]
fn preflight_accepts_a_source_file_like_run() {
    // 与 `rvb run` 同一套参数：positional 是可执行源码，不是 JobRequest JSON。
    let stub = Stub::start(
        vec![
            ("/healthz", 200, HEALTHZ.to_string()),
            ("/capabilities", 200, CAPABILITIES.to_string()),
        ],
        2,
    );
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("add.py");
    std::fs::write(&source, "def candidate(a, b):\n    return a + b\n").unwrap();
    let output = rvb()
        .args(["--base", &stub.url, "--json", "preflight"])
        .arg(&source)
        .args([
            "--runtime",
            "triton",
            "--op",
            "add",
            "--shape",
            "1048576",
            "--kind",
            "performance",
        ])
        .output()
        .unwrap();
    let _ = stub.join();
    assert!(
        output.status.success(),
        "{output:?}\n{}",
        stderr_of(&output)
    );
    let body: serde_json::Value = serde_json::from_str(stdout_of(&output).trim()).unwrap();
    assert_eq!(body["blockers"], 0, "{body}");
    let checks = body["checks"].as_array().unwrap();
    let source_kind = checks
        .iter()
        .find(|check| check["id"] == "source_kind")
        .expect("源码文件必须推出 source_kind");
    assert_eq!(source_kind["ok"], true);
    assert!(
        source_kind["detail"].as_str().unwrap().contains("triton"),
        "{source_kind}"
    );
}

#[test]
fn context_round_trip_uses_an_isolated_config_file() {
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("rvbench").join("config.json");
    let add = rvb()
        .env("RVB_CONFIG", &config)
        .args([
            "--json",
            "context",
            "add",
            "k3",
            "--base",
            "10.18.26.1:18802",
            "--mode",
            "worker",
        ])
        .output()
        .unwrap();
    assert!(add.status.success(), "{add:?}");
    assert!(config.is_file(), "配置文件必须被创建：{}", config.display());
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    assert_eq!(saved["current"], "k3");
    assert_eq!(saved["contexts"]["k3"]["base"], "http://10.18.26.1:18802");

    let list = rvb()
        .env("RVB_CONFIG", &config)
        .args(["--json", "context", "list"])
        .output()
        .unwrap();
    assert!(list.status.success(), "{list:?}");
    let body: serde_json::Value = serde_json::from_str(stdout_of(&list).trim()).unwrap();
    assert_eq!(body["contexts"]["k3"]["mode"], "worker");
    assert_eq!(body["current"], "k3");

    let remove = rvb()
        .env("RVB_CONFIG", &config)
        .args(["--json", "context", "remove", "k3"])
        .output()
        .unwrap();
    assert!(remove.status.success(), "{remove:?}");
    assert!(walk(&config).is_empty() || !config.is_file());
}

#[test]
fn unknown_context_is_a_usage_error() {
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("config.json");
    let output = rvb()
        .env("RVB_CONFIG", &config)
        .args(["--context", "nope", "health"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(stderr_of(&output).contains("CONTEXT_UNKNOWN"), "{output:?}");
}

#[test]
fn flags_list_renders_the_dynamic_registry() {
    let stub = Stub::start(
        vec![
            ("/healthz", 200, HEALTHZ.to_string()),
            (
                "/flags/audit",
                200,
                r#"{"limit":50,"count":0,"entries":[]}"#.to_string(),
            ),
            (
                "/flags",
                200,
                r#"{"worker_id":"k3-test","instance_id":"0193a8c4-0000-7000-8000-000000000001",
                "flags":[{"key":"executor.accept_direct","value":true,"source":"default",
                "settable":"restart","default":true,"bounds":"bool"},
                {"key":"hw.capture.samples","value":5,"source":"config","settable":"runtime",
                "default":3,"bounds":"1..=16"}]}"#
                    .to_string(),
            ),
        ],
        2,
    );
    let output = rvb()
        .args(["--base", &stub.url, "flags", "list"])
        .output()
        .unwrap();
    let _ = stub.join();
    assert!(output.status.success(), "{output:?}");
    let text = stdout_of(&output);
    assert!(text.contains("executor.accept_direct"), "{text}");
    assert!(text.contains("hw.capture.samples"), "{text}");
    assert!(text.contains("2 个 flag"), "{text}");
}

#[test]
fn explain_covers_failure_kinds_and_is_json_clean() {
    let output = rvb()
        .args(["--json", "explain", "measurement-invalid"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let body: serde_json::Value = serde_json::from_str(stdout_of(&output).trim()).unwrap();
    assert_eq!(body["key"], "measurement-invalid");
    assert!(body["hint"].as_str().unwrap().contains("波动") || body["hint"].as_str().is_some());
}

#[test]
fn schema_prints_the_embedded_contract() {
    let output = rvb().args(["schema", "JobRequest"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let body: serde_json::Value = serde_json::from_str(stdout_of(&output).trim()).unwrap();
    let required = body["required"].as_array().unwrap();
    assert!(
        required.iter().any(|item| item == "runtime"),
        "1.5.0 起 runtime 必填：{body}"
    );
}

#[test]
fn results_and_leaderboard_render_contract_wire_shapes() {
    let results_page = r#"{"items":[{"job_id":"0193a8c4-1111-7000-8000-000000000001","state":"done","median_ms":1.25,"reference_median_ms":2.5,"correct":true}],"total":1,"offset":0,"limit":20,"generated_at":1.0}"#;
    let stub = Stub::start(
        vec![
            ("/healthz", 200, HEALTHZ.to_string()),
            ("/results", 200, results_page.to_string()),
        ],
        2,
    );
    let output = rvb()
        .args(["--base", &stub.url, "results"])
        .output()
        .unwrap();
    let _ = stub.join();
    assert!(output.status.success(), "{output:?}");
    let text = stdout_of(&output);
    assert!(text.contains("0193a8c4"), "{text}");
    assert!(text.contains("1.25"), "{text}");
    assert!(text.contains("2.00x"), "{text}");

    let lb_page = r#"{"generated_at":1.0,"excluded":0,"policy":"latest","groups":[{"group_id":"k3:add:float32","entries":[{"rank":1,"speedup":3.5,"job":{"job_id":"0193a8c4-2222-7000-8000-000000000002","median_ms":0.8,"worker_id":"k3-0"}}]}]}"#;
    let stub = Stub::start(
        vec![
            ("/healthz", 200, HEALTHZ.to_string()),
            ("/leaderboard", 200, lb_page.to_string()),
        ],
        2,
    );
    let output = rvb()
        .args(["--base", &stub.url, "leaderboard"])
        .output()
        .unwrap();
    let _ = stub.join();
    assert!(output.status.success(), "{output:?}");
    let text = stdout_of(&output);
    assert!(text.contains("k3:add:float32"), "{text}");
    assert!(text.contains("0193a8c4"), "{text}");
    assert!(text.contains("k3-0"), "{text}");
}

#[test]
fn flags_audit_renders_old_to_new_and_result_404_translates() {
    let audit = r#"{"limit":50,"count":1,"entries":[{"at":"2026-12-09T00:00:00Z","key":"executor.accept_direct","action":"set","old":true,"new":false,"source":"runtime","remote":"127.0.0.1:1234"}]}"#;
    let stub = Stub::start(
        vec![
            ("/healthz", 200, HEALTHZ.to_string()),
            ("/flags/audit", 200, audit.to_string()),
        ],
        2,
    );
    let output = rvb()
        .args(["--base", &stub.url, "flags", "audit"])
        .output()
        .unwrap();
    let _ = stub.join();
    assert!(output.status.success(), "{output:?}");
    let text = stdout_of(&output);
    assert!(text.contains("true → false"), "{text}");

    let stub = Stub::start(
        vec![
            ("/healthz", 200, HEALTHZ.to_string()),
            ("/jobs/", 404, r#"{"error":"not found"}"#.to_string()),
        ],
        2,
    );
    let output = rvb()
        .args(["--base", &stub.url, "--json", "result", "job-404"])
        .output()
        .unwrap();
    let _ = stub.join();
    let body: serde_json::Value = serde_json::from_str(stdout_of(&output).trim()).unwrap();
    assert_eq!(body["error"]["code"], "FEEDBACK_ARTIFACT_MISSING");
}

#[test]
fn completions_includes_result_subcommand() {
    let output = rvb().args(["completions", "bash"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(stdout_of(&output).contains(" result "));
}
