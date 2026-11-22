# find-my-session-by-rust

基于 Rust 重构实现的只读、跨 Harness 编程 Agent 会话查找与接力工具（承接 `find-my-session` v0.2.1 的全部非 UI 能力：CLI、MCP Stdio Server、22 个 Harness 适配规格与 Agent Skill 对接）。

## 核心特性与设计决策

- **绝对只读、零网络**：不引入任何网络库，绝不修改用户会话目录或应用数据库（SQLite 统一使用 `mode=ro`，只读目录自动降级 `immutable=1`）。
- **纯 Rust Zstd 解码**：采用纯 Rust `ruzstd` 流式解码，无需宿主机安装 `zstd` CLI。
- **原生 Rust 诊断输出**：`fms doctor --json` 输出 Rust 运行时与原生 `zstd` 信息（`runtime`、`platform`、`zstd.native`）。
- **语义修正**：
  - `fms resume` 禁止 `--json` 与 `--exec` 同时使用，避免误报 `executed: true` 或污染 JSON stdout。
  - `fms latest <query>` 先筛出全部匹配项再按更新时间排序取前 `limit` 条，不会因相关性 Top-K 提前截断较新的匹配会话。

## 仓库结构

- `crates/fms-core/`：核心领域模型、搜索排序、服务编排、渲染、只读 SQLite / `ruzstd`、诊断与指纹、注册表和全部 22 个 Harness 适配器（按单 harness 目录职责拆分）。
- `crates/fms-mcp/`：MCP Stdio JSON-RPC 2.0 协议层与 7 个只读工具。
- `crates/fms-cli/`：`fms` 主命令行二进制与 `find-my-session` MCP 独立入口二进制，以及集成测试与差分测试。
- `skills/find-my-session/`：Agent Skill 入口（`SKILL.md`、调用原生二进制的薄封装 `scripts/fms`，以及指向 `docs/references/` 的参考文档）。
- `tools/export_python_fixtures.py`：从同级 `../find-my-session` 仓库导出全量合成夹具与隔离环境配置，供差分测试使用。
- `tools/package_skill.py`：构建可分发的 Agent Skill 目录与 ZIP 压缩包（支持 `--bundle-binary` 附带原生 `fms` 二进制）并生成 `SHA256SUMS.txt`。
- `docs/implementation-guide.md`：详尽实现文档与分阶段迁移路线图（M0–M5）。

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
# 编译与全部单元测试/集成测试
cargo test --workspace

# 静态检查
cargo clippy --workspace --all-targets

# 命令行试运行
cargo run -p fms-cli --bin fms -- --help
cargo run -p fms-cli --bin fms -- harnesses
cargo run -p fms-cli --bin fms -- doctor

# 运行 Python vs Rust 差分测试（默认查找同级 ../find-my-session 仓库）
FMS_RUN_DIFF=1 cargo test -p fms-cli --test differential -- --nocapture
```
