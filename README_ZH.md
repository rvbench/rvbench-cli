English | [简体中文](README_ZH.md)

# rvbench-cli

rvbench 的控制面客户端与离线合同校验库。Rust 原生、无 Python 包装，`--help` 查看全部子命令。

本仓自 2026-10-19（提交 `31a43fc`）从主仓的 `cli/` 目录拆出，独立发布，并以 git 依赖固定 `rvbench-protocol`。

## 安装

```sh
cargo install --path . --locked     # 同时安装 rvbench 与 rb-cli
cargo build --release --locked      # 或只构建产物
```

`rb-cli` 是 `rvbench` 的命令别名：两个 bin 目标共用同一入口（`src/cli.rs`），参数、退出码与输出完全一致，用法行显示实际被调用的二进制名。

```sh
rvbench --help
rb-cli --help        # 同一套子命令
```

## 子命令

| 命令 | 作用 |
| --- | --- |
| `init` | 生成 hello-world 环境（worker / manager / suite） |
| `control` | manager 的队列与集群接口：`submit` / `get` / `hw` / `jobs` / `workers` / `capabilities` / `cancel` / `drain` |
| `auth` | manager 的 `/auth/*` 接口：`login` / `status` / `logout` |
| `worker` | 直连 worker 的接口：`submit` / `get` / `cancel` / `capabilities` / `metrics` / `manage` |
| `validate` | 离线合同校验：`spec` / `hidden` / `results` / `baseline-results` |
| `digest` | 摘要，可选输出单个 baseline 条目的摘要 |

全局参数只有 `--base`。`--direct` 属于 `control submit`，`--wait` 属于 `control submit` / `control get` / `worker submit` / `worker get`，`--quiet` 属于 `worker submit`。

## 初始化

`rb-cli init` 拉取组件并生成能跑通 hello-world 的本地环境：worker / manager 源码与配置、hello-world suite、合同 schema、可直接提交的 `JobRequest`，以及 Makefile 与记录每个组件来源和内容摘要的 `rvbench.init.json`。

```sh
rb-cli init demo                              # worker + manager + suite
rb-cli init demo --worker --backend k1        # 只要 worker（manager: null，独立模式）
rb-cli init demo --source git                 # 走本机 git 凭据，适合私有仓
rb-cli init demo --source local --local-root ../code_repos   # 离线，复制本地检出
```

| 选项 | 说明 |
| --- | --- |
| `--worker` / `--manager` / `--suite` | 选择组件；都不给时三者全要 |
| `--source github\|git\|local` | `github` 拉 tarball（私有仓需 `GH_TOKEN` / `GITHUB_TOKEN`），`git` 走 `git clone --depth 1`，`local` 复制本地检出 |
| `--ref` | 分支 / 标签 / 提交，默认 `main` |
| `--local-root` | `--source local` 的检出根目录（默认 `RVBENCH_REPO_ROOT`） |
| `--backend k3\|k1` | 写进 worker 配置与示例 `JobRequest`；默认 `k3` |
| `--manager-port` / `--worker-port` / `--bind` | 生成的监听地址，默认 `127.0.0.1`，端口 `18800` / `18801` |
| `--proxy` | GitHub 下载走代理 |
| `--build` | 生成后对拉到的组件跑 `cargo build --release --locked` |
| `--force` | 覆盖已存在的非空目录（否则目标目录必须为空） |
| `--json` | 输出清单而不是人类可读摘要 |

组件分别落在 `manager/`、`worker/` 与 `suites/kernels/hello-world/`；选中 suite 时还会生成 `schemas/`（四份合同 schema）、`jobs/hello-world.json`（可直接提交的 `JobRequest`）以及 `data/manager` 与 `data/worker` 服务数据目录。`Makefile`、`README.md`、`.gitignore` 与 `rvbench.init.json`（schema `rvbench.init/1`：每个组件的来源、ref、commit、文件数与内容 SHA-256）总会写出。

生成后按目录里的 `README.md` / `Makefile` 走：`make build` → `make manager` / `make worker` → `make validate` → `make submit`。`validate` 与 `submit` 目标只在选了 suite 时才存在。`config.json` 里的 `data_dir` 是相对路径，服务必须从环境根目录启动，整个目录可以原样搬到板端；`--force` 重跑会重拉组件并覆盖配置，`data/` 保留。

## 控制面

`--base` 指向 manager（默认 `http://127.0.0.1:18800`）。

```sh
rvbench control workers                      # 节点
rvbench control capabilities                 # 能力表
rvbench control jobs                         # 作业列表
rvbench control submit job.json --wait       # 提交
rvbench control get JOB_UUID --wait          # 查询
rvbench control hw JOB_UUID                  # 扁平硬件指标表
rvbench control cancel JOB_UUID              # 取消排队或运行中的任务
rvbench control drain WORKER_ID              # 排空节点
```

`control submit` 收裸 `JobRequest`，请求体就是它本身；`--direct` 把同一份作业包成 `WorkerSubmission` 信封，即 worker 收到的形状。`--runtime ID[@VER]`、`--source-kind c|python|triton|mlir`、`--entry SYMBOL` 填写新的 runtime 字段（后两者要求 `--runtime`）；`--legacy` 改写已废弃的 `implementation` 字段，而不是新的 runtime 字段。

## 直连 worker

不经过 manager，直接打 worker 的 `/jobs`。`--base` 省略时默认 `http://127.0.0.1:18801`。

```sh
rvbench --base http://10.18.60.18:18801 worker submit job.json --wait
rvbench --base http://10.18.60.18:18801 worker submit job.json --wait --quiet   # 只回 "<job_id> <state>"
rvbench --base http://10.18.60.18:18801 worker get JOB_UUID
rvbench --base http://10.18.60.18:18801 worker cancel JOB_UUID
rvbench --base http://10.18.60.18:18801 worker capabilities
rvbench --base http://10.18.60.18:18801 worker metrics
```

作业文件两种都收：裸 `JobRequest`，或 `{"request": ...}` 包装；两者都会先按合同校验再发出请求，请求体固定是 `WorkerSubmission`（不带 assignment）。

`--wait` 会轮询到终态（`GET /jobs/{id}?wait=25`，上限一小时）；终态不是 `done` 时退出码为 3。HTTP 失败退出码为 1，直连 worker 这条路径优先显示合同里的 `error` 字段。指向回环地址时不走 `HTTP_PROXY`；控制面客户端仍用系统代理。

## 认证与 worker 记录

`rvbench auth login` 走 GitHub device flow（或用 `--static <login>` 直连本地 static provider），再与 manager 换取会话。会话按 host 分段存在凭据文件里（`%APPDATA%\rvbench\credentials`，否则 `~/.config/rvbench/credentials`），原子写入，POSIX 上收紧为 0600。`auth status` 显示主体、角色与 token 前缀；`auth logout` 撤销服务端会话（`--force` 只删本地段）。

`rvbench worker manage` 管理面向 manager 的 worker 记录：`create`（签发一次性 token，需要已登录用户）、`login`（认领流程：manager 给短码，浏览器确认，token 写入 worker 服务读取的文件）、`status`、`logout`。

## 环境变量

| 变量 | 读取方 | 含义 |
| --- | --- | --- |
| `GH_TOKEN` / `GITHUB_TOKEN` | `init` | 拉私有 GitHub tarball 的 token |
| `RVBENCH_REPO_ROOT` | `init` | `--source local` 的默认检出根目录 |
| `RVBENCH_TOKEN` | `auth`、`control` | Bearer token，优先于凭据文件 |
| `RVBENCH_CLIENT_ID` | `auth login` | 覆盖内置的 GitHub OAuth App client id |
| `RVBENCH_WORKER_TOKEN` | `worker manage status` | worker 服务读取的 token |
| `APPDATA` / `HOME` | `auth`、`worker manage` | 凭据与 worker-token 文件的位置 |

`Cargo.toml` 开了 clap 的 `env` feature，但目前没有任何参数声明环境变量默认值。

## 离线校验

不访问网络；合同 schema 在编译期嵌入（对 `contracts/schemas/*.json` 做 `include_str!`），单个二进制即可校验任意文档。

```sh
rvbench validate spec examples/hello-world/spec.json
rvbench validate results examples/hello-world/eval_results.json --spec examples/hello-world/spec.json
rvbench validate baseline-results examples/baseline/baseline-results.json --spec examples/baseline/spec.json
rvbench digest examples/hello-world/spec.json
rvbench digest examples/baseline/spec.json --baseline torch_abs
```

`validate hidden` 针对评测集的隐藏定义，与它指向的公开 `spec.json` 交叉校验（`public_spec.path` 必须是相对路径且以 `spec.json` 结尾）；本仓提供 hidden schema，不提供隐藏用例定义。`validate results` 还可加 `--hidden-spec`，它要求同时给 `--spec`。

`validate spec|hidden` 的 `--require-ready` 在仍有 readiness blocker 时返回 2；合同合法与完成板上验证是两件事。

`digest --baseline <id>` 输出该 baseline 条目的 `implementation_sha256` 与它覆盖的用例摘要；id 必须是 spec 的 `baseline.entries` 之一（例如 `examples/baseline/spec.json` 里的 `torch_abs`）。

## 退出码

| 退出码 | 含义 |
| --- | --- |
| 0 | 成功 |
| 1 | 运行期或合同错误：HTTP 失败、作业文件非法、文档非法、baseline id 未知 |
| 2 | `validate spec\|hidden --require-ready` 仍有 readiness blocker；`control submit --legacy` 的 runtime 没有旧写法映射；clap 用法错误 |
| 3 | `worker submit --wait` 到达了非 `done` 的终态 |

`control submit` / `control get --wait` 同样轮询到终态，但退出码始终是 0。

## 库

`rvbench_cli` 同时是 lib，供工具复用同一套校验与 I/O：

- `spec` / `results` / `baseline` / `hidden`：schema 与语义校验、readiness、摘要
- `files`：原子写入
- `control`：manager 的队列与集群接口
- `worker` / `worker_cmd`：直连单个 worker 的提交、查询、取消与能力读取，以及面向 manager 的 worker 记录
- `auth`：登录、状态、登出与本地凭据文件
- `init`：环境生成器
- `cli`：两个 bin 目标共用的 clap 定义

`json`（严格解析、canonical 序列化、SHA-256）来自 `rvbench-protocol`，与 manager / worker 共用同一实现。

## 目录

```
rvbench-cli/
├── src/                  lib + bin 源码（一个 lib，两个 bin 入口）
├── tests/                合同回归（parity / baseline / commands / contracts / init / runtime / worker）
├── contracts/            主仓合同副本：schemas 编译期嵌入，api/openapi.json 供逐字节比对
├── examples/             hello-world 与 baseline 冒烟样例
└── .github/workflows/    CI：fmt / test / clippy 加合同校验，Linux 与 Windows 各跑一遍
```

`contracts/` 是主仓 `contracts/` 的只读副本：正本在主仓，用主仓的 `python tools/sync_cli.py <本仓检出路径>` 单向同步（该脚本在主仓，不在本仓），不要在本仓直接改。`tests/contracts.rs` 保证副本与 `rvbench-protocol::SPEC` 逐字节一致，且为 LF 换行。

## 版本关系

- `rvbench-protocol` 以 git 依赖固定 rev `5a8d93872938c1b89ad50cb8e431c5918c27062b`（`https://github.com/rvbench/rvbench-core-rust.git`）。改协议须先推协议仓，再更新本仓 `Cargo.toml` 与 `Cargo.lock` 里的 rev。
- `contracts/` 里的合同副本必须与 `rvbench-protocol::SPEC` 逐字节一致（`tests/contracts.rs` 守住）：改合同先在主仓改并同步，再重新生成协议类型，最后升 rev。
- 本仓自身的历史从 2026-10-19 从主仓拆出开始（提交 `31a43fc`）。
