# contracts（副本）

本目录是主仓 [`rvbench`](https://github.com/rvbench/rvbench) `contracts/` 的**只读副本**，随本仓一起编译，保证离线构建与测试不依赖外部检出。

| 子目录 | 来源 | 用途 |
|---|---|---|
| `schemas/*.schema.json` | 主仓 `contracts/schemas/` | `rvbench-cli` 编译期通过 `include_str!` 嵌入，驱动 `validate` 子命令 |
| `api/openapi.json` | 正本 `rvbench-worker-core/crates/worker-contract/openapi.json`（只读镜像，纯 schemas，`paths: {}`） | `tests/contracts.rs` 与 `rvbench-protocol::SPEC` 逐字节比对 |
| `api/worker-openapi.yaml` | 正本 `rvbench-worker-core/crates/worker-contract/worker-openapi.yaml`（只读镜像，14 条 Worker HTTP 路由） | `tests/contracts.rs` 与 `rvbench-protocol::WORKER_HTTP_SPEC` 逐字节比对 |

## 规则

1. **数据格式正本在主仓 `rvbench/contracts/schemas/`，控制面 wire 正本在 `rvbench-worker-core/crates/worker-contract/openapi.json`**。本目录不单独修改：schemas 用主仓 `python tools/sync_cli.py <本仓检出路径>` 同步，`api/openapi.json` 用 `python ../rvbench/tools/sync_contract.py` 从正本单向同步。
2. `tests/contracts.rs` 同时守住两件事：副本与 `rvbench-protocol` 的 `SPEC` 一致；文件为 LF、无 CRLF。
3. 同步后若 `cargo test` 报 `rvbench-protocol::SPEC` 不一致，说明本仓 `Cargo.toml` 的 `rvbench-protocol` 依赖需要对齐到最新的 `rvbench-worker-core`。
