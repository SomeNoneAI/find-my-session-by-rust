# `find-my-session-by-rust` 详尽实现文档

> 本文档面向独立仓库 **`find-my-session-by-rust`**，完整承接原 Python 实现（`find-my-session` v0.2.3）除 Web UI（`fms_ui`）之外的全部能力，包括 `fms` CLI（命令行工具）、`fms mcp` / `find-my-session` MCP（Model Context Protocol，模型上下文协议）服务、全部 23 个已上线 Harness（编程 Agent 工具）适配器、只读实时态 API（`fms_core::live` + `fms_core::cache`，规范见 `docs/live-status.md`），以及面向 Agent 的 Skill 对接能力。

## 已确认的关键架构决策

1. **Zstd 实现**：采用**纯 Rust 的 `ruzstd`**，零 C 依赖交叉编译友好，无需宿主机安装 `zstd` 命令行。
2. **`doctor --json` 环境字段**：采用**更贴合 Rust 的原生字段**（`runtime`、`platform`、`zstd: { available: true, native: true, backend: "ruzstd", hint: "" }`），不再伪造 `python` / `python_compression` 字段。
3. **两处原 Python 边界行为在 Rust 版直接修正**：
   - `fms resume`：**禁止同时传入 `--json` 和 `--exec`**（返回退出码 `2` 并给出明确提示），避免输出假 `"executed": true` 或让交互式子进程破坏 JSON stdout。
   - `fms latest <query>`：当带关键词查询最新会话时，**先对全部符合条件的会话做匹配，再按 `updated` 降序排序并截取 `--limit`**，避免先按相关性 Top-K 截断导致遗漏更新的匹配会话。

---

## 1. 项目定位、移植范围与核心不变量

### 1.1 移植范围界定

| 模块 | 是否纳入 Rust 仓库 | 原 Python 参考蓝本 | 说明 |
| --- | --- | --- | --- |
| 核心数据模型与常量 | **包含** | `core/fms_lib/models.py`, `limits.py` | 单一默认值来源，CLI 与 MCP 共享 |
| 核心查询/解析/渲染/诊断引擎 | **包含** | `service.py`, `search.py`, `render.py`, `diagnostics.py`, `fingerprint.py`, `util.py` | 格式无关，不混入特定工具逻辑 |
| CLI（9 个子命令） | **包含** | `core/fms_lib/cli.py` | `harnesses` / `search` / `latest` / `show` / `prompts` / `stats` / `resume` / `doctor` / `mcp` |
| MCP Stdio Server（7 个工具） | **包含** | `core/fms_lib/mcp.py` | JSON-RPC 2.0 换行分帧，双入口 `fms mcp` 与 `find-my-session` |
| 23 个已上线 + 1 个计划中 Harness | **包含** | `registry.py`, `harnesses/*.py` | 全部适配逻辑下沉到各 adapter 模块（含 `kiro`） |
| 只读实时态与 WAL 感知缓存 | **包含** | `docs/live-status.md` | `fms_core::live` 与 `fms_core::cache`，供上层桌面/Web UI 复用 |
| Agent Skill 包装层 | **包含** | `SKILL.md`, `references/*.md` | 纯文本参考文档 + 调用 Rust 二进制 |
| 本地 Web 面板（`fms_ui`） | **明确排除** | `fms_ui/*` | 本项目不包含 HTTP 服务与前端 |

### 1.2 六条核心不变量

1. **绝对只读（Read-Only）**：绝不修改、删除、重命名、锁定或修复用户会话目录或应用数据库；绝不在用户存储目录中产生缓存文件、SQLite `-wal`/`-shm` 或 `-journal`。
2. **零网络外发（Offline-Only）**：不引入任何 HTTP/网络客户端依赖；不监听任何网络端口；仅限本地磁盘只读与标准输入输出。
3. **有界内存与有界 I/O**：`summarize` 只读头尾切片或索引；`load` 与 `iter_prompts` 单遍流式扫描并使用有界缓冲区。
4. **隐私安全边界**：测试夹具 100% 合成；`doctor` 与 `--fingerprint` 绝不泄露正文、真实非 HOME 路径、会话 ID、时间戳或 token。
5. **契约兼容优先**：除已明确决策的 Rust 侧 `doctor` 环境字段与两处边界修复外，`--json` 字段、TSV/Markdown 格式、退出码和 `FMS_*` 环境变量与原版对齐，支持自动化差分测试验收。
6. **原生自包含**：内置 SQLite（`rusqlite` bundled）与纯 Rust zstd（`ruzstd`），macOS / Linux / Windows 三端开箱即用。

---

## 2. 总体架构与 Cargo Workspace 目录规划

```mermaid
flowchart TD
    CLI["fms-cli (二进制: fms)"] --> Core["fms-core (核心引擎与领域模型)"]
    MCPBin["fms-cli (二进制: find-my-session)"] --> MCP["fms-mcp (JSON-RPC 2.0 Stdio Server)"]
    CLI --> MCP
    MCP --> Core
    Core --> Reg["registry (适配器注册表)"]
    Reg --> H1["JSONL 家族适配器"]
    Reg --> H2["SQLite 单库/多库适配器"]
    Reg --> H3["JSONL + SQLite 混合适配器"]
    Reg --> H4["Zstd 压缩日志适配器"]
    Reg --> H5["多文件目录/快照适配器"]
    H1 & H2 & H3 & H4 & H5 --> Infra["基础设施层 (util, sqlite_ro, zstd_io, common)"]
    Diff["tools/export_python_fixtures.py + tests/differential.rs"] -.差分验证.-> CLI
```

### 2.1 目录结构

```text
find-my-session-by-rust/
├── Cargo.toml
├── LICENSE
├── README.md
├── docs/
│   ├── implementation-guide.md     # 本文档
│   ├── json-output.md              # JSON 输出契约蓝本
│   ├── mcp.md                      # MCP 协议契约蓝本
│   └── references/                 # 22 个 Harness 的格式参考文档
├── tools/
│   └── export_python_fixtures.py   # 复用原 Python 仓库导出 22 个合成夹具 + env.json
└── crates/
    ├── fms-core/
    │   └── src/
    │       ├── lib.rs
    │       ├── error.rs
    │       ├── limits.rs
    │       ├── models.rs
    │       ├── util.rs
    │       ├── sqlite_ro.rs
    │       ├── zstd_io.rs
    │       ├── search.rs
    │       ├── service.rs
    │       ├── render.rs
    │       ├── diagnostics.rs
    │       ├── fingerprint.rs
    │       ├── registry.rs
    │       └── harnesses/
    │           ├── mod.rs
    │           ├── common.rs
    │           └── <harness>/          # 每个 Harness 独立目录，按职责细分模块
    │               ├── mod.rs          # Adapter 结构体与 HarnessAdapter trait 编排
    │               ├── store.rs        # 环境变量、路径发现、子会话过滤、外部索引/归档读取
    │               ├── parser.rs       # 记录解析、prompt 剥离与过滤、工具/compaction/todos 提取
    │               ├── loader.rs       # summarize / load / iter_prompts / usage_summary
    │               ├── db.rs           # （可选）SQLite 查询模块
    │               └── tests.rs        # 合成数据单元测试
    ├── fms-mcp/
    │   └── src/
    │       ├── lib.rs
    │       ├── protocol.rs
    │       └── tools.rs
    └── fms-cli/
        ├── src/
        │   ├── main.rs             # fms 主二进制
        │   └── bin/
        │       └── find_my_session.rs  # find-my-session MCP 独立入口
        └── tests/
            ├── cli_smoke.rs        # CLI 与退出码冒烟测试
            ├── mcp_stdio.rs        # MCP 协议端到端测试
            ├── readonly_guard.rs   # 只读目录/SQLite 无副作用测试
            └── differential.rs     # Python vs Rust 差分测试脚手架
```

---

## 3. 技术栈选型（Cargo.toml）

| 用途 | Crate | 理由 |
| --- | --- | --- |
| CLI 解析 | `clap`（`derive`） | 声明式定义 9 个子命令、类型校验与帮助文档 |
| JSON 序列化/解析 | `serde` + `serde_json` | 强类型契约输出 + `Value` 灵活解析 22 种弱结构脏日志 |
| SQLite 只读访问 | `rusqlite`（`bundled`，`0.43`） | 内置 SQLite，杜绝宿主机版本差异 |
| Zstd 流式解码 | `ruzstd` | **纯 Rust**，零 C 依赖，交叉编译零摩擦 |
| 并行扫描 | `rayon` | 突破 GIL，真多核并行执行 `summarize()` |
| 时间与时区 | `chrono`（`clock`） | UTC ISO 8601、本地时区格式化、`YYYY-MM-DD` 本地午夜转 UTC |
| Unicode 规范化 | `unicode-normalization` | 对齐 Python `unicodedata.normalize("NFKC", ...)` |
| 正则表达式 | `regex` | 配合 `OnceLock` 零重复编译 |
| 错误建模 | `thiserror` | 清晰区分用户错、解析错、I/O 错与解码器错 |
| 拼写纠错 | `strsim` | 对齐 Python `difflib.get_close_matches` |
| 主目录定位 | `dirs` | 跨平台获取 HOME 并支持 `~` 展开/缩写 |
| Shell 参数转义 | `shlex` | 对齐 `fms resume` 的安全命令行展示 |
| 目录遍历 | `walkdir` | 优雅处理权限不足与深层目录 |

> 明确不引入 `tokio`（本地同步 I/O + `rayon` 更轻量）及任何 HTTP/网络 crate。

---

## 4. 核心数据模型与常量

- 展示默认值统一收口于 `fms_core::limits`：`SEARCH_LIMIT_DEFAULT = 10`、`LATEST_LIMIT_DEFAULT = 1`、`SHOW_MESSAGES_DEFAULT = 2`、`SHOW_CHARS_DEFAULT = 600`、`SHOW_SUMMARY_CHARS_DEFAULT = 1000`、`PROMPTS_*_DEFAULT = 0`。
- 领域结构统一收口于 `fms_core::models`：`ToolCall`、`Exchange`、`TodoItem`、`EditedFile`、`SessionSummary`（含可选 `ref_id`）、`UserPrompt`、`PromptListing`、`PromptOrder`、`SessionDetail`、`UsageSummary`。
- JSON 输出规则：单行紧凑 JSON（不转义中文）、UTC 秒级 `YYYY-MM-DDTHH:MM:SSZ` 或 `null`、缺失字符串输出 `""` 而非省略键。

---

## 5. CLI 命令接口、退出码与渲染规范

- 退出码：`0`（成功 / 空结果 / `BrokenPipe` / 无子命令打印帮助）、`1`（`harnesses` 非 JSON 模式下无任何就绪适配器）、`2`（参数错 / 用户错 / I/O 错 / `resume --exec` 目标不存在）、或 `resume --exec` 子进程退出码透传。
- 九个子命令：`harnesses`、`search`、`latest`、`show`、`prompts`、`stats`、`resume`、`doctor`、`mcp`，参数名与默认值见 `crates/fms-cli/src/main.rs`。
- `stdout` 仅承载数据；所有错误、警告（`--verbose`）、打分说明（`--explain`）、深搜超时提示（`--timeout`）与启动日志一律写入 `stderr`。

---

## 6. 核心引擎与算法规格

1. **并行扫描**：先检查 `home().is_dir()`，枚举候选路径后用 `rayon` 有界线程池（上限 8）并行 `summarize()`，失败计入线程安全 `ScanReport` 并静默跳过。
2. **打分与 `--explain`**：AND 语义多关键词；单 token 命中最高分：`session_id` 前缀 200 / 包含 100、`cwd` 80、`title` 或 `last_prompt` 60、`first_prompt` 50、其他元字段 10、`--deep` 兜底 1。
3. **`latest` 与 `search` 排序差异**：
   - `search`：按 `(score, updated)` 降序，支持 `BinaryHeap` 有界 Top-K。
   - `latest`：对全部匹配项（含 `--deep`）按 `updated` 降序排序后再截断 `--limit`。
4. **引用解析 `resolve_session`**：按「真实存在文件 → 虚拟 `#` 数据库路径 → `harness:prefix` 显式引用 → ≥4 字符裸前缀查找（多命中时先判全 ID 精确唯一匹配，否则报错列前 8 候选）」顺序解析。
5. **流式 Prompt 分页**：单遍扫描；`--count` 为 $O(1)$ 内存；`oldest` 分页为 $O(\text{limit})$；`newest` 分页用容量 `offset + limit` 的 `VecDeque` 保持原始 1-based `index` 不变。
6. **只读 SQLite**：统一通过 `sqlite_ro::open_readonly` 打开：先尝试 `?mode=ro` 并轻探测，若因只读目录/WAL 锁失败自动降级 `?mode=ro&immutable=1`。
7. **结构指纹 `doctor --fingerprint`**：严格遵守 `HEAD_BYTES = 2MB`、`JSON_DOC_BYTES = 8MB`、`MAX_RECORDS_PER_FILE = 200`、`MAX_FIELDS = 64`、`MAX_TABLES = 32`、`MAX_COLUMNS = 64`；只统计布局类型、键名与值类型名（`null/bool/int/float/str/list/object`），零内容泄露。

---

## 7. MCP Stdio Server（`fms-mcp`）

- 换行分隔 JSON-RPC 2.0，协议版本支持 `2025-06-18` 与 `2024-11-05`。
- 支持方法：`initialize`、`ping`、`tools/list`、`tools/call`；通知（无 `id`）静默忽略。
- 7 个只读工具：`harnesses`、`search_sessions`、`latest_session`（单对象或 `null`）、`show_session`、`session_prompts`、`usage_stats`、`doctor`。
- 业务错误返回 `{ content: [{ type: "text", text: ... }], isError: true }`；协议错误返回标准 `-32700 / -32600 / -32601 / -32602`。

---

## 8. 22 个 Harness 全量移植清单（按 5 大存储家族）

> 每个 Harness 的详细存储布局、字段语义与过滤规则见本仓库 `docs/references/<harness>.md`。

| 家族 | Harness 列表（数量） | 关键共性与特殊点 |
| --- | --- | --- |
| **A. 纯 JSONL / JSON** | `claude-code`、`qwen`、`pi`、`omp`、`gemini-cli`、`cline`、`grok-build`（7 个） | `claude-code`/`qwen`/`pi`/`omp` 含 `usage_summary`；`cline` 使用后缀 `ref_id`；`qwen` 兼容 0.x 与 1.0；`gemini-cli` 需重放 `$set` 快照 |
| **B. JSONL + 旁路状态** | `kimi-code`（1 个） | 事件日志 + wire transcript + `state.json.archived` |
| **C. Zstd 压缩日志** | `codex`、`deepseek`（2 个） | 纯 Rust `ruzstd` 流式解压 + `zstd_io` LRU 缓存；`codex` 需 `history_base` 多段拼接；`deepseek` 取最大 `vN` 版本 |
| **D. JSONL + SQLite 元数据** | `qoder-cn`/`qoder`、`workbuddy`/`workbuddy-cn`、`cursor`、`minimax-code`（6 个） | `qoder`/`workbuddy` 各共享家族解析器；`cursor` 需从 `workspaceStorage` 还原 `cwd`；`minimax-code` 以 `runtime-state.sqlite` 为权威 |
| **E. SQLite 主驱动** | `opencode`、`codearts-agent`、`zcode`、`codebuddy-cn`、`antigravity`/`antigravity-cli`（6 个） | 前 4 个使用虚拟 `#` 路径（`opencode`/`zcode` 的 `resume_argv` 用原始 DB ID）；`antigravity` 为每会话一库 + `brain/` 转录 + 旧 IDE 迁移路径 |

另有 1 个 `PLANNED` 保留条目：`cline-vscode`。

---

## 9. Python → Rust 十大语义防坑清单

1. **字符截断用 `.chars().take(...)`**，严禁按 UTF-8 字节下标切片。
2. **脏 UTF-8 文件用原始字节 + `String::from_utf8_lossy`**，严禁遇到非 UTF-8 字节直接中止扫描。
3. **脏 JSON 行静默跳过**，只接受 `Value::Object`。
4. **JSON 数字指纹区分 `int` / `float`**（`is_i64() || is_u64()`）。
5. **SQLite 只读降级**：`?mode=ro` 失败降级 `?mode=ro&immutable=1`。
6. **路径词法规范化不调用 `fs::canonicalize`**，保证历史已删除目录仍可匹配 `--cwd`。
7. **平台路径大小写**：macOS/Windows 折叠小写，Linux 保持敏感。
8. **`parse_since` 纯日期按本地时区午夜转 UTC**，无时区完整时间按 UTC。
9. **`BrokenPipe` 静默返回退出码 `0`**。
10. **文件 URI 构造先剥离 `#<id>` 再做百分号编码**。

---

## 10. 差分测试与分阶段路线图

- **差分测试**：运行 `FMS_RUN_DIFF=1 cargo test -p fms-cli --test differential -- --nocapture`，脚本通过 `tools/export_python_fixtures.py` 调用同级 `../find-my-session` 的合成夹具工厂导出全部 22 个存储到临时目录，并行运行 Python `fms` 与 Rust `fms`，逐条比对退出码与 `--json` 输出（对已声明的 `doctor` Rust 环境字段做结构校验而非强行相等）。
- **里程碑**：
  - **M0（已完成骨架）**：Workspace、`fms-core` 全量共享引擎、`fms-mcp`、`fms-cli` 双二进制、差分测试与只读测试脚手架。
  - **M1**：首批 3 个标杆适配器（`claude-code`、`qoder-cn`、`opencode`）+ 跑通全流程差分比对。
  - **M2**：纯 JSONL 与旁路文件家族（`qoder`、`qwen`、`pi`、`omp`、`gemini-cli`、`cline`、`grok-build`、`kimi-code`）。
  - **M3**：Zstd 压缩家族（`codex`、`deepseek`）。
  - **M4**：混合与 SQLite 家族收官（`workbuddy*`、`cursor`、`minimax-code`、`codearts-agent`、`zcode`、`codebuddy-cn`、`antigravity*`）。
  - **M5**：5 目标交叉编译 CI/Release、Homebrew/Cargo 分发与 Skill 包装。
