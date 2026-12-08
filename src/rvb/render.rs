//! 终端渲染：只做「值 → 字符串」，不读网络、不做二次推导。
//!
//! 每个数字都能在 L1/L2 契约里找到同一个出处（`median` 不另起 `p50` 别名）；
//! 缺席一律渲染成 `—`/`unsupported` + `reason`，绝不把不可测写成 `0`。
use serde_json::Value;

/// 等宽表格。空 rows 时返回表头 + 一行提示。
pub fn table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (index, cell) in row.iter().enumerate() {
            if index < widths.len() {
                widths[index] = widths[index].max(cell.chars().count());
            }
        }
    }
    let mut out = String::new();
    let header_line = headers
        .iter()
        .enumerate()
        .map(|(index, header)| pad(header, widths[index]))
        .collect::<Vec<_>>()
        .join("  ");
    out.push_str(header_line.trim_end());
    out.push('\n');
    out.push_str(
        &widths
            .iter()
            .map(|width| "-".repeat(*width))
            .collect::<Vec<_>>()
            .join("  "),
    );
    out.push('\n');
    for row in rows {
        let line = row
            .iter()
            .enumerate()
            .map(|(index, cell)| pad(cell, widths.get(index).copied().unwrap_or(0)))
            .collect::<Vec<_>>()
            .join("  ");
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

fn pad(text: &str, width: usize) -> String {
    let len = text.chars().count();
    if len >= width {
        text.to_string()
    } else {
        format!("{text}{}", " ".repeat(width - len))
    }
}

/// 键值块：`label` 左对齐到最长 label。
pub fn kv(rows: &[(&str, String)]) -> String {
    let width = rows
        .iter()
        .map(|(label, _)| label.chars().count())
        .max()
        .unwrap_or(0);
    rows.iter()
        .map(|(label, value)| format!("{}  {}", pad(label, width), value))
        .collect::<Vec<_>>()
        .join("\n")
}

/// JSON 里的数字：整数不带小数点，其余保留 6 位有效。
pub fn number(value: &Value) -> String {
    if let Some(int) = value.as_i64() {
        return int.to_string();
    }
    if let Some(float) = value.as_f64() {
        if float.fract() == 0.0 && float.abs() < 1e15 {
            return format!("{float:.0}");
        }
        return format!("{float:.6}");
    }
    match value {
        Value::Null => "—".to_string(),
        Value::String(text) => text.clone(),
        Value::Bool(flag) => flag.to_string(),
        other => other.to_string(),
    }
}

/// 浮点格式化；`None` → `—`。
pub fn float(value: Option<f64>, digits: usize) -> String {
    match value {
        Some(number) => format!("{number:.digits$}"),
        None => "—".to_string(),
    }
}

pub fn string_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

pub fn truncate(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    if count <= limit {
        return text.to_string();
    }
    let head: String = text.chars().take(limit.saturating_sub(1)).collect();
    format!("{head}…")
}

/// 单行状态徽标：`done` / `failed` / `timeout` / `canceled` / ...
pub fn state_text(value: &Value) -> String {
    string_of(value, "state").unwrap_or("?").to_string()
}

/// L1 摘要卡片（人类默认输出）。
///
/// 只投影已经被 worker 算好的字段：`median`、`speedup`、`correct`、`hardware`。
/// 缺失字段显示 `—`，并在末尾说明缺失原因，避免读者把「没测」当成「测得 0」。
pub fn job_summary(record: &Value) -> String {
    let mut lines: Vec<String> = Vec::new();
    let job_id = string_of(record, "job_id").unwrap_or("?");
    let state = state_text(record);
    let worker = string_of(record, "worker_id").unwrap_or("—");
    let board = string_of(record, "board_id").unwrap_or("—");
    lines.push(format!("job_id       {job_id}"));
    lines.push(format!("state        {state}"));
    lines.push(format!("worker       {worker} · {board}"));

    if let Some(request) = record.get("request") {
        let runtime = string_of(request, "runtime").unwrap_or("—");
        let kind = string_of(request, "kind").unwrap_or("—");
        let op = string_of(request, "op").unwrap_or("—");
        let dtype = string_of(request, "dtype").unwrap_or("—");
        let shape = request
            .get("shape")
            .and_then(Value::as_array)
            .map(|items| items.iter().map(number).collect::<Vec<_>>().join("×"))
            .unwrap_or_else(|| "—".to_string());
        let lane = request
            .get("attributes")
            .and_then(|attrs| attrs.get("lane"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let lane = if lane.is_empty() {
            String::new()
        } else {
            format!(" (lane={lane})")
        };
        lines.push(format!(
            "target       {runtime} · {kind} · {op} {dtype} [{shape}]{lane}"
        ));
    }

    // 正确性
    let details = record
        .get("evaluation")
        .and_then(|phase| phase.get("details"));
    if let Some(details) = details {
        let correct = details.get("correct").and_then(Value::as_bool);
        let atol = details.get("atol").and_then(Value::as_f64);
        let rtol = details.get("rtol").and_then(Value::as_f64);
        let max_abs = details.get("max_abs_error").and_then(Value::as_f64);
        if let Some(correct) = correct {
            let badge = if correct { "PASS" } else { "FAIL" };
            let mut extra = Vec::new();
            if let Some(max_abs) = max_abs {
                extra.push(format!("max_abs_error={max_abs:.3e}"));
            }
            if let Some(atol) = atol {
                extra.push(format!("atol={atol:.0e}"));
            }
            if let Some(rtol) = rtol {
                extra.push(format!("rtol={rtol:.0e}"));
            }
            let suffix = if extra.is_empty() {
                String::new()
            } else {
                format!(" ({})", extra.join(", "))
            };
            lines.push(format!("correct      {badge}{suffix}"));
        }

        // 性能：只读 median / speedup / samples，不在这里重算统计量。
        let median = details.get("median_ms").and_then(Value::as_f64);
        let speedup = details.get("speedup").and_then(Value::as_f64);
        let samples = details
            .get("samples_ms")
            .and_then(Value::as_array)
            .map(Vec::len)
            .or_else(|| {
                details
                    .get("repetitions")
                    .and_then(Value::as_u64)
                    .map(|v| v as usize)
            });
        if let Some(median) = median {
            let mut parts = vec![format!("median {median:.3} ms")];
            if let Some(samples) = samples {
                parts.push(format!("{samples} samples"));
            }
            if let Some(speedup) = speedup {
                parts.push(format!("speedup {speedup:.2}x"));
            }
            lines.push(format!("performance  {}", parts.join(" | ")));
        } else if let Some(samples) = samples {
            // 1.5.0 的 worker 只上报 samples_ms，没有聚合 median。
            // 这里不替它算：聚合只应在权威处（L1）做一次，否则又是第二份真相。
            lines.push(format!(
                "performance  not aggregated (worker 未提供 median_ms；samples={samples})"
            ));
        }
    }

    // 硬件：分簇渲染，未采集时明确说明。
    lines.extend(hardware_lines(record));

    if let Some(error) = string_of(record, "error")
        && !error.is_empty()
    {
        lines.push(format!("error        {}", truncate(error, 400)));
    }
    if let Some(logs) = string_of(record, "logs")
        && !logs.trim().is_empty()
    {
        let tail: Vec<&str> = logs
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect();
        if let Some(last) = tail.last() {
            lines.push(format!("log tail     {}", truncate(last, 200)));
        }
    }
    lines.join("\n")
}

/// L1 `metrics.hw_summary`（2.0 契约形状：`by_cluster` + 字段级 status）。
///
/// 与 [`hardware_lines`] 的区别：那个读 1.5.0 的 `evaluation.hardware`，
/// 这个读 `result.json` 里已经规范化过的分簇结构。
pub fn hardware_lines_value(hw: &Value) -> Vec<String> {
    if !hw.get("captured").and_then(Value::as_bool).unwrap_or(false) {
        let reason = hw
            .get("degradation_reason")
            .and_then(Value::as_str)
            .unwrap_or("trace off");
        return vec![format!("hardware     not captured ({reason})")];
    }
    let mut lines = Vec::new();
    let primary = hw
        .get("primary_cluster")
        .and_then(Value::as_str)
        .unwrap_or("—");
    let roi = match hw.get("roi_gated").and_then(Value::as_bool) {
        Some(true) => "roi_gated=true",
        Some(false) => "roi_gated=false（含非算子开销）",
        None => "roi_gated=—",
    };
    lines.push(format!("hardware     [primary {primary} · {roi}]"));

    let Some(clusters) = hw.get("by_cluster").and_then(Value::as_object) else {
        return lines;
    };
    for (cluster, entry) in clusters {
        let stability = entry
            .get("stability")
            .and_then(Value::as_str)
            .unwrap_or("—");
        let cpus = entry.get("cpus").and_then(Value::as_str).unwrap_or("");
        let markers = entry
            .get("physical_clusters")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.get("id").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("/")
            })
            .unwrap_or_default();
        let suffix = if markers.is_empty() {
            String::new()
        } else {
            format!(" · phys {markers}")
        };
        let metrics = entry.get("metrics").and_then(Value::as_object);
        let mut parts = Vec::new();
        for key in [
            "ipc",
            "l1d_miss_rate",
            "branch_miss_rate",
            "stall_ratio",
            "core_busy",
        ] {
            let Some(metric) = metrics.and_then(|metrics| metrics.get(key)) else {
                continue;
            };
            let status = metric.get("status").and_then(Value::as_str).unwrap_or("ok");
            if status == "ok" {
                let value = metric
                    .get("value")
                    .map(number)
                    .unwrap_or_else(|| "—".to_string());
                match metric.get("quirk").and_then(Value::as_str) {
                    Some(quirk) => parts.push(format!("{key}={value}(quirk:{quirk})")),
                    None => parts.push(format!("{key}={value}")),
                }
            } else {
                let reason = metric
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or(status);
                parts.push(format!("{key}={status}({reason})"));
            }
        }
        let body = if parts.is_empty() {
            "未上报派生指标".to_string()
        } else {
            parts.join(", ")
        };
        lines.push(format!(
            "             [{cluster} · {stability}, {cpus}{suffix}] {body}"
        ));
    }
    lines
}

/// 硬件段落：严格按簇分栏，绝不跨簇混排。
pub fn hardware_lines(record: &Value) -> Vec<String> {
    let Some(hardware) = record
        .get("evaluation")
        .and_then(|phase| phase.get("hardware"))
        .filter(|value| !value.is_null())
    else {
        return vec!["hardware     not captured (trace off / 未启用采集)".to_string()];
    };
    let mut lines = Vec::new();
    let scope = hardware.get("scope");
    let samples = scope
        .and_then(|scope| scope.get("samples"))
        .and_then(Value::as_u64);
    let cluster = scope
        .and_then(|scope| scope.get("cluster"))
        .and_then(Value::as_str)
        .unwrap_or("—");
    let unstable = hardware.get("unstable").and_then(Value::as_bool);
    let mut header = format!("hardware     [cluster {cluster}");
    if let Some(samples) = samples {
        header.push_str(&format!(" · {samples} rounds"));
    }
    match unstable {
        Some(true) => header.push_str(" · unstable"),
        Some(false) => header.push_str(" · stable"),
        None => {}
    }
    header.push(']');
    lines.push(header);

    let per_cluster = hardware
        .get("per_cluster")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for entry in &per_cluster {
        let id = entry
            .get("cluster")
            .and_then(Value::as_str)
            .or_else(|| entry.get("id").and_then(Value::as_str))
            .unwrap_or("?");
        let values = entry.get("derived").unwrap_or(entry);
        let mut parts = Vec::new();
        for key in [
            "ipc",
            "l1d_miss_rate",
            "branch_miss_rate",
            "stall_ratio",
            "core_busy",
        ] {
            let Some(metric) = values.get(key) else {
                continue;
            };
            if metric.is_null() {
                // 1.5.0 的扁平派生块用 null 表示"本簇算不出来"，不要渲染成 0。
                parts.push(format!("{key}=unsupported"));
                continue;
            }
            // 两种形状都支持：新契约的 {status,value,reason} 与 1.5.0 的裸数字。
            match metric {
                Value::Object(_) => {
                    let status = metric.get("status").and_then(Value::as_str).unwrap_or("ok");
                    if status == "ok" {
                        let value = metric
                            .get("value")
                            .map(number)
                            .unwrap_or_else(|| "—".to_string());
                        let quirk = metric.get("quirk").and_then(Value::as_str);
                        match quirk {
                            Some(quirk) => parts.push(format!("{key}={value}(quirk:{quirk})")),
                            None => parts.push(format!("{key}={value}")),
                        }
                    } else {
                        let reason = metric
                            .get("reason")
                            .and_then(Value::as_str)
                            .unwrap_or(status);
                        parts.push(format!("{key}={status}({reason})"));
                    }
                }
                other => parts.push(format!("{key}={}", number(other))),
            }
        }
        if parts.is_empty() {
            lines.push(format!(
                "             [{id}] 未上报派生指标（只有原始计数）"
            ));
        } else {
            lines.push(format!("             [{id}] {}", parts.join(", ")));
        }
    }

    // 全局 derived（老 worker 只有扁平视图）
    if per_cluster.is_empty()
        && let Some(derived) = hardware.get("derived")
    {
        let rows = derived
            .as_object()
            .map(|map| {
                map.iter()
                    .map(|(key, value)| format!("{key}={}", number(value)))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        lines.push(format!("             {rows}"));
        lines.push(
            "             （扁平视图：该 worker 尚未上报分簇，勿据此比较不同簇）".to_string(),
        );
    }

    if let Some(reason) = hardware.get("reason").and_then(Value::as_str) {
        // 1.5.0 把"逐簇绑定说明"塞在 reason 里（`pass_clusters=...`）。
        // 那不是降级原因，是 2.0 契约里要拆出去的 cluster_notes，照实标注。
        if reason.starts_with("pass_clusters=") {
            lines.push(format!(
                "             binding: {}（1.5.0 的 pass_clusters，2.0 应拆成 cluster_notes）",
                reason.trim_start_matches("pass_clusters=")
            ));
        } else {
            lines.push(format!("             degraded: {reason}"));
        }
    }
    lines
}
