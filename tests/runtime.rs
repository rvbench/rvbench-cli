//! `control submit` 的 runtime 相关参数：用本地 TCP stub 顶替 manager，只看 wire JSON。
use std::{
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    process::Command,
    sync::{Arc, Mutex},
    thread,
};

struct Stub {
    url: String,
    bodies: Arc<Mutex<Vec<String>>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Stub {
    fn start(responses: Vec<(u16, String)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&bodies);
        let handle = thread::spawn(move || {
            for (status, payload) in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_request(&mut stream);
                if let Some((head, body)) = request.split_once("\r\n\r\n")
                    && head.starts_with("POST ")
                {
                    seen.lock().unwrap().push(body.to_owned());
                }
                let response = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                stream.write_all(response.as_bytes()).unwrap();
                stream.flush().unwrap();
            }
        });
        Self {
            url,
            bodies,
            handle: Some(handle),
        }
    }

    fn join(mut self) -> Vec<String> {
        self.handle.take().unwrap().join().unwrap();
        self.bodies.lock().unwrap().clone()
    }
}

fn read_request(stream: &mut std::net::TcpStream) -> String {
    let mut data = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let read = stream.read(&mut buffer).unwrap();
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

/// control submit 不带 --wait 时只用响应体做输出，一个最小 JSON 即可。
const ACCEPTED: &str = r#"{"job_id":"6f1e4d2a-1c3b-4a59-8d7e-2b0c9f3a5e71","state":"queued"}"#;

/// k3 的 triton 作业（契约 1.5.0 形状：runtime 必填、没有 implementation）。
const JOB: &str = r#"{"runtime":"triton","source_kind":"triton","backend":"k3","kind":"correctness",
"op":"add","shape":[8,8],"dtype":"float32","seed":1,"warmup":1,"repetitions":1,"timeout_secs":60,
"source":"def candidate(a, b):\n    return a + b\n"}"#;

/// 一份残留旧字段的文件必须被就地清理，而不是把 `implementation` 继续发给 1.5.0 服务端。
const LEGACY_JOB: &str = r#"{"implementation":"native-c","backend":"k3","kind":"correctness",
"op":"add","shape":[8,8],"dtype":"float32","seed":1,"warmup":1,"repetitions":1,"timeout_secs":60,
"source":"void candidate(const float*a,const float*b,float*out,int n){}"}"#;

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_rvbench"))
}

fn write_job(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    path
}

#[test]
fn runtime_and_source_kind_replace_the_deprecated_implementation() {
    let temp = tempfile::tempdir().unwrap();
    let job = write_job(temp.path(), "job.json", JOB);
    let stub = Stub::start(vec![(202, ACCEPTED.to_owned())]);
    let output = cli()
        .args(["--base", stub.url.as_str(), "control", "submit"])
        .arg(&job)
        .args([
            "--runtime",
            "spacemit-triton@0.3",
            "--source-kind",
            "python",
            "--entry",
            "candidate_main",
        ])
        .output()
        .unwrap();
    let seen = stub.join();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(seen.len(), 1, "submit must issue exactly one request");
    let posted: serde_json::Value = serde_json::from_str(&seen[0]).unwrap();
    assert_eq!(posted["runtime"], "spacemit-triton@0.3");
    assert_eq!(posted["source_kind"], "python");
    assert_eq!(posted["entry"], "candidate_main");
    assert!(
        posted.get("implementation").is_none(),
        "new-style requests must not carry implementation: {posted}"
    );
}

#[test]
fn legacy_implementation_is_stripped_before_sending() {
    let temp = tempfile::tempdir().unwrap();
    let job = write_job(temp.path(), "job.json", LEGACY_JOB);
    let stub = Stub::start(vec![(202, ACCEPTED.to_owned())]);
    let output = cli()
        .args(["--base", stub.url.as_str(), "control", "submit"])
        .arg(&job)
        .args(["--runtime", "llvm", "--source-kind", "c"])
        .output()
        .unwrap();
    let seen = stub.join();
    assert!(output.status.success(), "{output:?}");
    let posted: serde_json::Value = serde_json::from_str(&seen[0]).unwrap();
    assert!(
        posted.get("implementation").is_none(),
        "1.5.0 拒绝未知属性：implementation 必须被清掉 {posted}"
    );
    assert_eq!(posted["runtime"], "llvm");
    assert_eq!(posted["source_kind"], "c");
}

#[test]
fn malformed_runtime_is_rejected_before_any_request() {
    let temp = tempfile::tempdir().unwrap();
    let job = write_job(temp.path(), "job.json", JOB);
    // 没有 stub：形状校验失败时不允许发出任何请求。
    let output = cli()
        .args(["--base", "http://127.0.0.1:1", "control", "submit"])
        .arg(&job)
        .args(["--runtime", "Spacemit Triton"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("runtime"), "{stderr}");
}
