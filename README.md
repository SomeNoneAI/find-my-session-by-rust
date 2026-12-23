# find-my-session-by-rust

[English](README.en.md)

基于 Rust 重构实现的只读、跨 Harness 编程 Agent 会话查找、实时态探测与接力核心库（对齐 `find-my-session` v0.2.3 的全部非 UI 能力：CLI、MCP Stdio Server、23 个就绪 + 1 个计划中 Harness 适配器、Agent Skill 对接，以及供桌面守望应用直接复用的只读 `fms_core::live` API）。

## 核心特性与设计决策

- **绝对只读、零网络**：不引入任何网络或 HTTP 库，绝不修改用户会话目录或应用数据库（SQLite 统一使用 `mode=ro`，仅在无非空 `-wal` 时降级 `immutable=1`；绝不读取 `auth.json`、`server.token` 等凭证文件）。
- **23 个就绪 Harness + 实时态 API**：完整覆盖 `qoder-cn`、`qoder`、`codebuddy-cn`、`kimi-code`、`kiro`、`zcode`、`codearts-agent`、`workbuddy`、`workbuddy-cn`、`codex`、`deepseek`、`claude-code`、`cline`、`grok-build`、`antigravity`、`antigravity-cli`、`minimax-code`、`cursor`、`pi`、`omp`、`opencode`、`gemini-cli`、`qwen`（`cline-vscode` 保持 `planned`）。通过 `fms_core::live::scan_live` 与 `fms_core::cache::FileStampCache` 为高频轮询提供 WAL 感知缓存、有界头尾切片及 Tier 1 协议级信号解析（契约见 [docs/live-status.md](docs/live-status.md)）。
- **纯 Rust Zstd 解码**：采用纯 Rust `ruzstd` 流式解码，无需宿主机安装 `zstd` CLI。
- **原生 Rust 诊断输出**：`fms doctor --json` 输出 Rust 运行时与原生 `zstd` 信息（`runtime`、`platform`、`zstd.native`）。
- **语义修正**：
  - `fms resume` 禁止 `--json` 与 `--exec` 同时使用，避免误报 `executed: true` 或污染 JSON stdout。
  - `fms latest <query>` 先筛出全部匹配项再按更新时间排序取前 `limit` 条，不会因相关性 Top-K 提前截断较新的匹配会话。

## 仓库结构

- `crates/fms-core/`：核心领域模型、搜索排序、服务编排、渲染、只读 SQLite / `ruzstd`、WAL 感知缓存（`cache`）、只读实时态引擎（`live`）、诊断与指纹、注册表（含 `HarnessDescriptor` 元信息表）和全部 23 个 Harness 适配器。
- `crates/fms-mcp/`：MCP Stdio JSON-RPC 2.0 协议层与 7 个只读工具。
- `crates/fms-cli/`：`fms` 主命令行二进制与 `find-my-session` MCP 独立入口二进制，以及集成测试与 Python 差分测试。
- `skills/find-my-session/`：Agent Skill 入口（`SKILL.md`、调用原生二进制的薄封装 `scripts/fms`，以及指向 `docs/references/` 的参考文档）。
- `tools/export_python_fixtures.py`：从同级 `../find-my-session` 仓库导出全量合成夹具与隔离环境配置，供差分测试使用。
- `tools/package_skill.py`：构建可分发的 Agent Skill 目录与 ZIP 压缩包（支持 `--bundle-binary` 附带原生 `fms` 二进制）并生成 `SHA256SUMS.txt`。
- `docs/`：[详尽实现文档](docs/implementation-guide.md)、[实时态契约](docs/live-status.md)、[JSON 输出契约](docs/json-output.md)、[MCP 契约](docs/mcp.md) 与各 Harness 格式参考。

## 安装与打包

```bash
# 安装 fms 与 find-my-session 到 ~/.cargo/bin（PATH 中可直接调用）
cargo install --path crates/fms-cli --locked

# 构建 Release 二进制
cargo build --release

# 构建可分发 Agent Skill 包（可选附带当前平台的原生二进制）
python3 tools/package_skill.py --bundle-binary
```

## 常用开发命令

```bash
# 格式检查、静态检查与全量测试（含自动 Python vs Rust 差分测试）
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# 命令行试运行
cargo run -p fms-cli --bin fms -- --help
cargo run -p fms-cli --bin fms -- harnesses
cargo run -p fms-cli --bin fms -- doctor
```
