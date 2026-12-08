//! `rvb explain` 的静态知识表。
//!
//! 与 manager MCP 的 `explain` 同口径：只解释「契约里已有的枚举」，
//! 不猜运行时细节。新增枚举时在这里补一条，CI 的 `rvb explain --all` 会打印全表。
use serde_json::{Value, json};

/// 一条解释。
pub struct Entry {
    pub key: &'static str,
    pub kind: &'static str,
    pub summary: &'static str,
    pub hint: &'static str,
}

pub const ENTRIES: &[Entry] = &[
    // ---- 失败分类：JobRecord.error / failure.kind ----
    Entry {
        key: "build-failed",
        kind: "failure",
        summary: "编译阶段失败：工具链拒绝了候选源码。",
        hint: "读 build 日志的第一处 error；确认源码方言与 --source-kind 一致、入口符号存在于编译产物里。",
    },
    Entry {
        key: "static-check-failed",
        kind: "failure",
        summary: "静态检查失败：源码能编译，但违反了候选约定（签名、ABI、禁用调用）。",
        hint: "对照 runtimes/<id>/<ver>/runtime.json 的 entry.abi；不要用全局变量或非白名单系统调用。",
    },
    Entry {
        key: "run-failed",
        kind: "failure",
        summary: "进程非零退出：候选在运行期崩溃或抛异常。",
        hint: "看 stderr 尾部；Python 侧先确认 import 是否成功，C 侧先确认没有越界写。",
    },
    Entry {
        key: "measurement-invalid",
        kind: "failure",
        summary: "测速结果不可用：重复采样波动过大或计时窗口异常。",
        hint: "检查是否有后台负载、降频（governor / 温度）或 shape 太小导致噪声占主导。",
    },
    Entry {
        key: "timeout",
        kind: "failure",
        summary: "作业超过 timeout_secs 被终止。",
        hint: "triton 首次 JIT 建议 ≥ 300s；调大 --timeout-secs 或减小 shape/repetitions。",
    },
    Entry {
        key: "correctness_mismatch",
        kind: "failure",
        summary: "数值校验不通过：候选输出与参考实现在容差外不一致。",
        hint: "先看 worst_samples 的坐标与 abs_err；边界 tile、mask、累加顺序是最常见的三处。",
    },
    Entry {
        key: "oom",
        kind: "failure",
        summary: "内存不足：输入/输出/临时缓冲超过板端可用内存。",
        hint: "减小 shape，或在 triton 里避免整块 materialize。",
    },
    Entry {
        key: "grid_limit_exceeded",
        kind: "failure",
        summary: "启动网格超限：grid 乘积超过 runtime 声明的上限。",
        hint: "减小单块尺寸或提高每块处理量；看 runtime.json 的 limits。",
    },
    // ---- runtime 未就绪原因：RuntimeDecl.ready=false 的 reason ----
    Entry {
        key: "env-missing",
        kind: "runtime",
        summary: "runtime 声明的环境没有注册（/capabilities 里 ready=false）。",
        hint: "用 runtime-core 的 `xtask env register` 从 runtime.json 派生 env.json，不要手写。",
    },
    Entry {
        key: "digest-mismatch",
        kind: "runtime",
        summary: "env.json 的 digest_files 与 runtime.json 不一致。",
        hint: "重新用 xtask 从 runtime.json 派生 env.json；顺序也算，不要手改。",
    },
    Entry {
        key: "toolchain-unavailable",
        kind: "runtime",
        summary: "runtime 需要的编译器/解释器不在本机。",
        hint: "在板端确认 gcc / python / triton 的实际路径与版本，再注册 env。",
    },
    Entry {
        key: "backend-mismatch",
        kind: "runtime",
        summary: "请求的 backend 与 worker 的 /capabilities.backend 不一致。",
        hint: "省略 --backend 让 rvb 自动取；或显式传 --backend <capabilities.backend>。",
    },
    Entry {
        key: "runtime-not-installed",
        kind: "runtime",
        summary: "目标 runtime 不在该 worker 的 runtimes[] 里。",
        hint: "`rvb caps` 看实际声明的 runtime id@version；1.5.0 起没有隐式默认 runtime。",
    },
    Entry {
        key: "runtime-not-ready",
        kind: "runtime",
        summary: "runtime 声明了但 ready=false，准入被拒。",
        hint: "`rvb doctor` 会列出每个 runtime 的 ready 原因。",
    },
    // ---- 客户端错误码 ----
    Entry {
        key: "FLAG_LOCAL_ONLY",
        kind: "flag",
        summary: "/flags 写端点默认只允许 loopback。",
        hint: "在板端本机执行，或在配置里设 flags.allow_remote=true 后重启 worker。",
    },
    Entry {
        key: "FLAG_INIT_ONLY",
        kind: "flag",
        summary: "该 flag 是 restart 类，不能热改。",
        hint: "改配置文件对应项后重启 worker；热改只对 settable=runtime 的 flag 生效。",
    },
    Entry {
        key: "FLAG_UNKNOWN",
        kind: "flag",
        summary: "flag key 不在服务端注册表里。",
        hint: "`rvb flags list` 看服务端真实支持的 key（动态闭集，不写死）。",
    },
    Entry {
        key: "HTTP_CONNECT",
        kind: "client",
        summary: "连不上目标地址。",
        hint: "确认端口在听（ss -ltn）、防火墙与 Tailscale；`rvb doctor` 会先报这一项。",
    },
    Entry {
        key: "PREFLIGHT_BACKEND_MISMATCH",
        kind: "client",
        summary: "预检发现请求 backend 与 worker backend 不一致。",
        hint: "省略 --backend 自动探测，或传 --backend <capabilities.backend>。",
    },
];

/// 按键查一条。大小写与 `_`/`-` 归一化，避免 Agent 记错分隔符。
pub fn lookup(key: &str) -> Option<&'static Entry> {
    let needle = normalize(key);
    ENTRIES
        .iter()
        .find(|entry| normalize(entry.key) == needle)
        .or_else(|| {
            if needle.len() < 6 {
                return None;
            }
            ENTRIES
                .iter()
                .find(|entry| normalize(entry.summary).contains(&needle))
        })
}

fn normalize(text: &str) -> String {
    text.trim().to_ascii_lowercase().replace(['-', ' '], "_")
}

pub fn to_json(entry: &Entry) -> Value {
    json!({
        "key": entry.key,
        "kind": entry.kind,
        "summary": entry.summary,
        "hint": entry.hint,
    })
}

pub fn all_json() -> Value {
    json!(ENTRIES.iter().map(to_json).collect::<Vec<_>>())
}
