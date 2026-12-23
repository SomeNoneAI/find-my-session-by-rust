#!/usr/bin/env python3
"""Export all 22 synthetic harness fixtures from the sibling Python repo.

Strictly read-only against the source Python repository: imports its synthetic
fixture builders, materializes an isolated fixture tree under ``--output``, and
writes ``env.json`` containing the clean-room environment variables for running
Python ``fms`` and Rust ``fms`` side by side in differential tests.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import sys
from pathlib import Path


def export_fixtures(py_repo: Path, output: Path) -> Path:
    py_repo = py_repo.expanduser().resolve()
    tests_dir = py_repo / "tests"
    core_dir = py_repo / "core"
    fms_script = py_repo / "skills" / "find-my-session" / "scripts" / "fms"
    if not tests_dir.is_dir() or not core_dir.is_dir() or not fms_script.is_file():
        raise SystemExit(f"not a valid find-my-session Python repo: {py_repo}")

    sys.path.insert(0, str(core_dir))
    sys.path.insert(0, str(tests_dir))

    import cli_support  # type: ignore

    output = output.expanduser().resolve()
    if output.exists():
        shutil.rmtree(output)
    output.mkdir(parents=True, exist_ok=True)

    root = output / "stores"
    root.mkdir()

    cn_home = cli_support._copy_fixture_home(cli_support.FIXTURE_HOME, root / "cn-home")
    qoder_home = cli_support._copy_fixture_home(
        cli_support.FIXTURE_QODER_HOME, root / "qoder-home"
    )
    kimi_home = cli_support._copy_fixture_home(
        cli_support.FIXTURE_KIMI_HOME, root / "kimi-home"
    )
    kiro_home = cli_support.build_kiro_home(root / "kiro-home")
    zcode_home = cli_support.build_zcode_home(root / "zcode-home")
    zcode_app_db = zcode_home / "v2" / "tasks-index.sqlite"

    minimax_home = cli_support.build_minimax_code_home(root / "minimax-code-home")
    minimax_db = minimax_home / "sqlite" / "runtime-state.sqlite"

    codearts_home = cli_support.build_codearts_home(root / "codearts-home")
    workbuddy_home = cli_support.build_workbuddy_home(root / "workbuddy-home")
    workbuddy_db = workbuddy_home / "workbuddy.db"
    workbuddy_cn_home = cli_support.build_workbuddy_cn_home(root / "workbuddy-cn-home")
    workbuddy_cn_db = workbuddy_cn_home / "workbuddy.db"

    codex_home = cli_support.build_codex_home(root / "codex-home")
    codex_zstd_home = cli_support.build_codex_zstd_home(root / "codex-zstd-home")
    claude_home = cli_support.build_claude_code_home(root / "claude-home")
    cline_home = cli_support.build_cline_home(root / "cline-home")
    grok_home = cli_support.build_grok_home(root / "grok-home")

    antigravity_home = cli_support.build_antigravity_home(root / "antigravity-home")
    antigravity_ide_home = cli_support.build_antigravity_ide_home(
        root / "antigravity-ide-home"
    )
    antigravity_cli_home = cli_support.build_antigravity_cli_home(
        root / "antigravity-cli-home"
    )

    deepseek_home = cli_support.build_deepseek_home(root / "deepseek-home")
    cursor_home = cli_support.build_cursor_home(root / "cursor-home")
    cursor_db = cursor_home / "User" / "globalStorage" / "conversation-search.db"
    opencode_home = cli_support.build_opencode_home(root / "opencode-home")
    gemini_home = cli_support._copy_fixture_home(
        cli_support.FIXTURE_GEMINI_HOME, root / "gemini-home"
    )
    pi_home = cli_support.build_pi_home(root / "pi-home")
    omp_home = cli_support.build_omp_home(root / "omp-home")
    codebuddy_cn_home = cli_support.build_codebuddy_cn_home(root / "codebuddy-cn-home")
    qwen_home = cli_support._copy_fixture_home(
        cli_support.FIXTURE_QWEN_HOME, root / "qwen-home"
    )
    no_app_db = root / "missing-main.sqlite"

    sentinel_home = str(cn_home)
    env = {
        "PATH": os.environ.get("PATH", ""),
        "HOME": sentinel_home,
        "TEMP": os.environ.get("TEMP", ""),
        "TMP": os.environ.get("TMP", ""),
        "SYSTEMROOT": os.environ.get("SYSTEMROOT", ""),
        "XDG_DATA_HOME": sentinel_home,
        "XDG_CONFIG_HOME": sentinel_home,
        "XDG_CACHE_HOME": sentinel_home,
        "APPDATA": sentinel_home,
        "LOCALAPPDATA": sentinel_home,
        "PI_CODING_AGENT_SESSION_DIR": "",
        "FMS_QODER_CN_HOME": str(cn_home),
        "FMS_QODER_HOME": str(qoder_home),
        "FMS_KIMI_CODE_HOME": str(kimi_home),
        "FMS_KIRO_HOME": str(kiro_home),
        "FMS_ZCODE_HOME": str(zcode_home),
        "FMS_CODEARTS_HOME": str(codearts_home),
        "FMS_WORKBUDDY_HOME": str(workbuddy_home),
        "FMS_WORKBUDDY_CN_HOME": str(workbuddy_cn_home),
        "FMS_CODEX_HOME": str(codex_home),
        "FMS_CLAUDE_HOME": str(claude_home),
        "FMS_CLINE_HOME": str(cline_home),
        "FMS_GROK_HOME": str(grok_home),
        "FMS_ANTIGRAVITY_HOME": str(antigravity_home),
        "FMS_ANTIGRAVITY_IDE_HOME": str(antigravity_ide_home),
        "FMS_ANTIGRAVITY_CLI_HOME": str(antigravity_cli_home),
        "FMS_DEEPSEEK_HOME": str(deepseek_home),
        "FMS_MINIMAX_CODE_HOME": str(minimax_home),
        "FMS_CURSOR_HOME": str(cursor_home),
        "FMS_CURSOR_APP_DB": str(cursor_db),
        "FMS_OPENCODE_HOME": str(opencode_home),
        "FMS_GEMINI_CLI_HOME": str(gemini_home),
        "FMS_QWEN_HOME": str(qwen_home),
        "FMS_PI_HOME": str(pi_home),
        "FMS_OMP_HOME": str(omp_home),
        "FMS_CODEBUDDY_CN_HOME": str(codebuddy_cn_home),
        "FMS_QODER_CN_APP_DB": str(no_app_db),
        "FMS_QODER_APP_DB": str(no_app_db),
        "FMS_ZCODE_APP_DB": str(zcode_app_db),
        "FMS_WORKBUDDY_APP_DB": str(workbuddy_db),
        "FMS_WORKBUDDY_CN_APP_DB": str(workbuddy_cn_db),
        "FMS_MINIMAX_CODE_APP_DB": str(minimax_db),
    }

    (output / "env.json").write_text(
        json.dumps(env, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    meta = {
        "py_repo": str(py_repo),
        "python_executable": sys.executable,
        "python_fms": str(fms_script),
        "codex_zstd_home": str(codex_zstd_home),
    }
    (output / "meta.json").write_text(
        json.dumps(meta, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    return output


def main() -> int:
    default_repo = Path(__file__).resolve().parents[2] / "find-my-session"
    parser = argparse.ArgumentParser(
        description="Export synthetic fixtures from the sibling find-my-session Python repo."
    )
    parser.add_argument(
        "--py-repo",
        type=Path,
        default=default_repo,
        help=f"path to Python find-my-session repo (default: {default_repo})",
    )
    parser.add_argument(
        "--output",
        type=Path,
        required=True,
        help="directory where synthetic stores and env.json will be written",
    )
    args = parser.parse_args()
    out = export_fixtures(args.py_repo, args.output)
    print(out)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
