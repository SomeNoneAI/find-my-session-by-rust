#!/usr/bin/env python3
"""Package the Agent Skill directory (and optional native binary) into dist/.

Standard-library only. Emits:
  - dist/find-my-session-skill/      (unpacked skill folder)
  - dist/find-my-session-skill.zip   (portable skill archive)
  - dist/SHA256SUMS.txt              (checksums for generated archives/binaries)
"""

from __future__ import annotations

import argparse
import hashlib
import os
import shutil
import stat
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SKILL_SRC = ROOT / "skills" / "find-my-session"
REFS_SRC = ROOT / "docs" / "references"
DIST_DIR = ROOT / "dist"


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def copy_exec(src: Path, dst: Path) -> None:
    dst.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(src, dst)
    mode = dst.stat().st_mode
    dst.chmod(mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


def build_zip(folder: Path, archive: Path) -> None:
    with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        for path in sorted(folder.rglob("*")):
            if path.is_dir():
                continue
            rel = path.relative_to(folder.parent)
            info = zipfile.ZipInfo(str(rel))
            st = path.stat()
            info.external_attr = (st.st_mode & 0xFFFF) << 16
            info.compress_type = zipfile.ZIP_DEFLATED
            zf.writestr(info, path.read_bytes())


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="Build find-my-session Rust skill package.")
    parser.add_argument(
        "--bundle-binary",
        action="store_true",
        help="Bundle target/release/fms as scripts/fms-bin inside the skill package.",
    )
    parser.add_argument(
        "--binary",
        type=Path,
        default=ROOT / "target" / "release" / ("fms.exe" if os.name == "nt" else "fms"),
        help="Path to the compiled fms binary when --bundle-binary is set.",
    )
    args = parser.parse_args(argv)

    stage = DIST_DIR / "find-my-session-skill"
    if stage.exists():
        shutil.rmtree(stage)
    stage.mkdir(parents=True, exist_ok=True)

    shutil.copy2(SKILL_SRC / "SKILL.md", stage / "SKILL.md")
    copy_exec(SKILL_SRC / "scripts" / "fms", stage / "scripts" / "fms")

    refs_dst = stage / "references"
    refs_dst.mkdir(parents=True, exist_ok=True)
    for ref in sorted(REFS_SRC.glob("*.md")):
        shutil.copy2(ref, refs_dst / ref.name)

    if args.bundle_binary:
        if not args.binary.is_file():
            print(
                f"error: binary not found at {args.binary}; run `cargo build --release` first",
                file=sys.stderr,
            )
            return 2
        bin_name = "fms-bin.exe" if os.name == "nt" else "fms-bin"
        copy_exec(args.binary, stage / "scripts" / bin_name)

    archive_name = (
        "find-my-session-skill-bundled.zip"
        if args.bundle_binary
        else "find-my-session-skill.zip"
    )
    archive = DIST_DIR / archive_name
    if archive.exists():
        archive.unlink()
    build_zip(stage, archive)

    checksums = DIST_DIR / "SHA256SUMS.txt"
    lines = [f"{sha256_file(archive)}  {archive.name}"]
    if args.bundle_binary:
        lines.append(f"{sha256_file(args.binary)}  {args.binary.name}")
    checksums.write_text("\n".join(lines) + "\n", encoding="utf-8")

    print(f"Built skill folder : {stage}")
    print(f"Built skill archive: {archive} ({archive.stat().st_size:,} bytes)")
    print(f"Wrote checksums    : {checksums}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
