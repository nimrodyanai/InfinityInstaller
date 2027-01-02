#!/usr/bin/env python3
"""CI guard: Windows catalog pins must not keep a PE/.exe when an extractable sibling exists.

Also lists remaining Windows .exe pins (publisher has no zip/7z/tar.gz on the pinned release).
Those leftovers are unpacked as data by the catalog-pinned 7-Zip tool; this script still warns.
Exit 1 if any Windows .exe pin still has a same-release extractable sibling (repin regression),
or if a mod in NEEDS_WINDOWS_TOOLS is not pinned to its Windows .exe.
"""
from __future__ import annotations

import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MODS = ROOT / "catalog" / "mods"

# These mods run iconv.exe from their own folder on Windows (WeiDU HANDLE_CHARSETS).
# Their lin- archives leave it out, so Windows must use the publisher's .exe.
# Keep in sync with NEEDS_WINDOWS_TOOLS in crates/bgmm-core/src/catalog.rs.
NEEDS_WINDOWS_TOOLS = {"angelo", "c4improvedkits", "haldamir", "npctweak"}


def is_exe(s: dict) -> bool:
    url = (s.get("url") or "").lower()
    glob = (s.get("asset_glob") or "").lower()
    at = (s.get("archive_type") or "").lower()
    return at in ("sfx_exe", "exe") or glob.endswith(".exe") or url.endswith(".exe")


def is_extractable(s: dict) -> bool:
    url = (s.get("url") or "").lower()
    glob = (s.get("asset_glob") or "").lower()
    at = (s.get("archive_type") or "").lower()
    name = glob or url
    if at in ("zip", "tar_gz", "tgz", "seven_zip", "7z"):
        return True
    return name.endswith((".zip", ".tar.gz", ".tgz", ".7z"))


def asset_name(s: dict) -> str:
    return (s.get("asset_glob") or s.get("url") or "").split("/")[-1]


def windows_exe_sources(sources: list[dict]) -> list[dict]:
    with_win = [s for s in sources if "windows" in (s.get("platform_filter") or [])]
    if with_win:
        return [s for s in with_win if is_exe(s)]
    return [s for s in sources if not (s.get("platform_filter") or []) and is_exe(s)]


def extractable_sibling(sources: list[dict], exe: dict) -> dict | None:
    tag = exe.get("release_tag")
    for s in sources:
        if not is_extractable(s):
            continue
        if tag and s.get("release_tag") and s.get("release_tag") != tag:
            continue
        name = asset_name(s).lower()
        if re.search(r"(macos|osx)", name) and "lin-" not in name and "_linux_" not in name:
            pf = [p.lower() for p in (s.get("platform_filter") or [])]
            if pf and set(pf) <= {"macos"}:
                continue
            continue
        return s
    return None


def main() -> int:
    regressions: list[str] = []
    leftovers: list[str] = []
    missing_tools: list[str] = []
    for path in sorted(MODS.rglob("*.json")):
        data = json.loads(path.read_text(encoding="utf-8"))
        sources = data.get("sources") or []
        mid = data.get("id") or path.stem
        if mid in NEEDS_WINDOWS_TOOLS:
            if not windows_exe_sources(sources):
                missing_tools.append(mid)
            continue
        for exe in windows_exe_sources(sources):
            sib = extractable_sibling(sources, exe)
            line = f"{mid}: {asset_name(exe)}"
            if sib is not None:
                regressions.append(f"{line} (sibling {asset_name(sib)})")
            else:
                leftovers.append(line)

    if leftovers:
        print(f"::warning::Remaining Windows PE/.exe pins with no extractable sibling ({len(leftovers)}):")
        for line in leftovers:
            print(f"  - {line}")

    if missing_tools:
        print(
            "::error::Windows must use the publisher .exe, the lin- archive has no iconv.exe: "
            + ", ".join(missing_tools),
            file=sys.stderr,
        )
        return 1

    if regressions:
        print(
            f"::error::{len(regressions)} Windows .exe pin(s) still have an extractable "
            "same-release sibling — re-pin Windows to that archive:",
            file=sys.stderr,
        )
        for line in regressions:
            print(f"  - {line}", file=sys.stderr)
        return 1

    print(
        f"OK: no Windows .exe pins with extractable siblings "
        f"({len(leftovers)} PE-only leftovers documented)."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
