#!/usr/bin/env python3
"""文档死链检查：扫描仓内所有 Markdown，校验相对链接的本地路径与锚点。

只校验本地目标；http(s)/mailto 链接只计数不访问（网络依赖会让门禁抖动，
外链有效性不属阻断门禁）。死链即退出码 1。
"""
from __future__ import annotations

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SKIP_DIRS = {".git", "target", "node_modules", ".venv", ".cargo-docker-cache"}

LINK_RE = re.compile(r"\[[^\]]*\]\(([^)\s]+)(?:\s+\"[^\"]*\")?\)")

HEADING_RE = re.compile(r"^(#{1,6})\s+(.*)$")


def slugify(text: str) -> str:
    """GitHub 风格锚点：去标点、转小写、空白转连字符（保留中日韩字符）。"""
    text = text.strip().lower()
    text = re.sub(r"[^\w\s-]", "", text, flags=re.UNICODE)
    return re.sub(r"\s+", "-", text)


def headings_of(md: Path) -> set[str]:
    slugs: set[str] = set()
    in_code = False
    for line in md.read_text(encoding="utf-8").splitlines():
        if line.lstrip().startswith("```"):
            in_code = not in_code
            continue
        if in_code:
            continue
        m = HEADING_RE.match(line)
        if m:
            slugs.add(slugify(m.group(2)))
    return slugs


def main() -> int:
    broken: list[str] = []
    external = 0
    files = [p for p in ROOT.rglob("*.md") if not any(d in SKIP_DIRS for d in p.relative_to(ROOT).parts)]
    anchors_cache: dict[Path, set[str]] = {}
    for md in files:
        text = md.read_text(encoding="utf-8")
        for target in LINK_RE.findall(text):
            if target.startswith(("http://", "https://", "mailto:")):
                external += 1
                continue
            path_part, _, anchor = target.partition("#")
            if path_part:
                resolved = (md.parent / path_part).resolve()
                if not resolved.exists():
                    broken.append(f"{md.relative_to(ROOT)} -> {target}（路径不存在）")
                    continue
                if anchor and resolved.suffix == ".md":
                    if resolved not in anchors_cache:
                        anchors_cache[resolved] = headings_of(resolved)
                    if anchor and slugify(anchor) not in anchors_cache[resolved]:
                        broken.append(f"{md.relative_to(ROOT)} -> {target}（锚点不存在）")
            elif anchor:
                if md not in anchors_cache:
                    anchors_cache[md] = headings_of(md)
                if slugify(anchor) not in anchors_cache[md]:
                    broken.append(f"{md.relative_to(ROOT)} -> {target}（本文件锚点不存在）")
    print(f"扫描 {len(files)} 个 Markdown 文件；外链 {external} 个（只计数不访问）")
    if broken:
        print(f"死链 {len(broken)} 个：")
        for b in broken:
            print(f"  {b}")
        return 1
    print("死链 0 个")
    return 0


if __name__ == "__main__":
    sys.exit(main())
