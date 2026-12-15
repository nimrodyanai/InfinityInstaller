#!/usr/bin/env python3
"""Scan local mod archives/extracts vs catalog ids for missing tp2_aliases.

Matches catalog entries to local artifacts by SHA-256 prefix (mods-download)
or staging/extract folder name. Lists .tp2 members from zip/iemod without
full extract. Does not import new mods.

Usage:
  python scripts/scan_tp2_aliases.py \\
    --catalog-root catalog/mods \\
    --library "F:/Baldur's Gate II - Enhanced Edition/mods-download" \\
    --staging "F:/Baldur's Gate II - Enhanced Edition/mods-staging" \\
    --extracted "E:/GOG Games/Baldur's Gate/Mods" \\
    --report path/to/tp2-alias-scan.md \\
    [--apply-safe]   # write missing aliases into catalog JSON (safe only)
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import zipfile
from collections import defaultdict
from dataclasses import dataclass, field
from pathlib import Path
from typing import Iterable

ARCHIVE_EXTS = {".zip", ".iemod", ".7z", ".rar", ".exe", ".tar", ".gz", ".tgz"}
NESTED_SKIP_PARTS = {
    "other",
    "tools",
    "tool",
    "docs",
    "doc",
    "backup",
    "backups",
    "old",
    "lib",
    "weidu_external",
}


@dataclass
class CatalogMod:
    path: Path
    id: str
    aliases: list[str]
    sha16s: list[str]
    asset_names: list[str]


@dataclass
class ArtifactHit:
    source: str  # archive|staging|extracted
    path: str
    tp2_paths: list[str] = field(default_factory=list)
    primary_stems: list[str] = field(default_factory=list)


@dataclass
class ScanRow:
    mod_id: str
    catalog_path: str
    aliases: list[str]
    status: str = "no_artifact"
    artifact: str | None = None
    tp2_paths: list[str] = field(default_factory=list)
    primary_stems: list[str] = field(default_factory=list)
    suggested_aliases: list[str] = field(default_factory=list)
    notes: str = ""


def stem_of_tp2(name: str) -> str:
    base = Path(name).name
    lower = base.lower()
    if not lower.endswith(".tp2"):
        return base
    bare = base[:-4]
    if bare.lower().startswith("setup-"):
        bare = bare[6:]
    return bare


def normalize_rel(path: str) -> str:
    return path.replace("\\", "/").lstrip("./")


def is_nested_tool_tp2(rel: str) -> bool:
    parts = [p.lower() for p in normalize_rel(rel).split("/") if p]
    if len(parts) <= 2:
        return False
    # Skip deep nests under known non-mod folders (e.g. EET/other/...).
    return any(p in NESTED_SKIP_PARTS for p in parts[:-1])


def load_catalog(catalog_root: Path) -> list[CatalogMod]:
    mods: list[CatalogMod] = []
    for path in sorted(catalog_root.rglob("*.json")):
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            continue
        mod_id = data.get("id")
        if not isinstance(mod_id, str) or not mod_id.strip():
            continue
        aliases = [
            a.strip()
            for a in (data.get("tp2_aliases") or [])
            if isinstance(a, str) and a.strip()
        ]
        sha16s: list[str] = []
        asset_names: list[str] = []
        for src in data.get("sources") or []:
            if not isinstance(src, dict):
                continue
            sha = src.get("sha256")
            if isinstance(sha, str) and len(sha) >= 16:
                sha16s.append(sha[:16].lower())
            for key in ("asset_glob", "url"):
                val = src.get(key)
                if isinstance(val, str) and val:
                    name = Path(val.split("?")[0]).name
                    if name:
                        asset_names.append(name.lower())
        mods.append(
            CatalogMod(
                path=path,
                id=mod_id,
                aliases=aliases,
                sha16s=sha16s,
                asset_names=asset_names,
            )
        )
    return mods


def find_7z() -> str | None:
    env = os.environ.get("BGMM_7Z") or os.environ.get("SEVEN_ZIP")
    if env and Path(env).is_file():
        return env
    which = shutil.which("7z") or shutil.which("7z.exe")
    if which:
        return which
    for candidate in (
        Path(r"C:\Program Files\7-Zip\7z.exe"),
        Path(r"C:\Program Files (x86)\7-Zip\7z.exe"),
    ):
        if candidate.is_file():
            return str(candidate)
    return None


def list_tp2_via_7z(archive: Path) -> list[str]:
    seven = find_7z()
    if not seven:
        return []
    try:
        proc = subprocess.run(
            [seven, "l", "-ba", "-slt", str(archive)],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=120,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired):
        return []
    if proc.returncode not in (0, 1):  # 1 = warnings
        return []
    out: list[str] = []
    current: str | None = None
    for line in proc.stdout.splitlines():
        if line.startswith("Path = "):
            current = line[7:].strip()
        elif line.startswith("Attributes = ") and current:
            attrs = line[13:].strip()
            # Skip directories (D in attributes)
            if "D" not in attrs.upper().split() and current.lower().endswith(".tp2"):
                out.append(normalize_rel(current))
            current = None
        elif line == "" and current:
            if current.lower().endswith(".tp2"):
                # Fallback when Attributes missing in -slt block
                out.append(normalize_rel(current))
            current = None
    # Deduplicate preserving order
    seen: set[str] = set()
    uniq: list[str] = []
    for p in out:
        key = p.lower()
        if key in seen:
            continue
        seen.add(key)
        uniq.append(p)
    return uniq


def list_tp2_in_zip(archive: Path) -> list[str]:
    out: list[str] = []
    try:
        with zipfile.ZipFile(archive) as zf:
            for info in zf.infolist():
                if info.is_dir():
                    continue
                name = normalize_rel(info.filename)
                if name.lower().endswith(".tp2"):
                    out.append(name)
    except (OSError, zipfile.BadZipFile):
        return []
    return out


def list_tp2_in_archive(archive: Path) -> list[str]:
    if archive.suffix.lower() in {".zip", ".iemod"} or zipfile.is_zipfile(archive):
        found = list_tp2_in_zip(archive)
        if found:
            return found
    return list_tp2_via_7z(archive)


def list_tp2_in_dir(root: Path, max_depth: int = 6) -> list[str]:
    out: list[str] = []
    root = root.resolve()
    for dirpath, dirnames, filenames in os.walk(root):
        rel_dir = Path(dirpath).resolve().relative_to(root)
        depth = 0 if str(rel_dir) == "." else len(rel_dir.parts)
        if depth >= max_depth:
            dirnames.clear()
            continue
        # Avoid descending into huge unrelated trees
        dirnames[:] = [d for d in dirnames if d.lower() not in {".git", "node_modules"}]
        for fn in filenames:
            if fn.lower().endswith(".tp2"):
                rel = str(Path(rel_dir) / fn) if str(rel_dir) != "." else fn
                out.append(normalize_rel(rel))
    return out


def primary_stems_from_tp2s(tp2_paths: Iterable[str]) -> list[str]:
    """Pick WeiDU stems likely to be the mod's install entrypoint(s)."""
    filtered = [p for p in tp2_paths if not is_nested_tool_tp2(p)]
    if not filtered:
        filtered = list(tp2_paths)
    if not filtered:
        return []
    # Keep only the shallowest depth (e.g. impasylum/setup-impasylum.tp2
    # over nested impasylum/DS/setup-DS.tp2).
    min_depth = min(p.count("/") for p in filtered)
    shallow = [p for p in filtered if p.count("/") == min_depth]
    stems: list[str] = []
    seen: set[str] = set()
    for rel in sorted(shallow, key=lambda p: p.lower()):
        stem = stem_of_tp2(rel)
        key = stem.lower()
        if key in seen:
            continue
        seen.add(key)
        stems.append(stem)
    return stems


def index_library_archives(library_dirs: list[Path]) -> dict[str, Path]:
    """Map sha16 -> archive path for `{sha16}_{filename}` cache files."""
    by_sha: dict[str, Path] = {}
    for lib in library_dirs:
        if not lib.is_dir():
            continue
        for path in lib.iterdir():
            if not path.is_file():
                continue
            name = path.name
            if "_" not in name:
                # Also accept bare archive names
                continue
            sha16, _, rest = name.partition("_")
            if len(sha16) == 16 and re.fullmatch(r"[0-9a-fA-F]{16}", sha16):
                by_sha[sha16.lower()] = path
            elif path.suffix.lower() in ARCHIVE_EXTS:
                # fallback keyed by lower filename for asset_glob match
                by_sha.setdefault(f"name:{name.lower()}", path)
        # Also index bare archives by filename
        for path in lib.iterdir():
            if path.is_file() and path.suffix.lower() in ARCHIVE_EXTS:
                by_sha.setdefault(f"name:{path.name.lower()}", path)
    return by_sha


def find_artifact_for_mod(
    mod: CatalogMod,
    archives_by_sha: dict[str, Path],
    staging_root: Path | None,
    extracted_roots: list[Path],
) -> ArtifactHit | None:
    # 1) SHA-prefixed download cache
    for sha16 in mod.sha16s:
        path = archives_by_sha.get(sha16)
        if path and path.is_file():
            tp2s = list_tp2_in_archive(path)
            return ArtifactHit(
                source="archive",
                path=str(path),
                tp2_paths=tp2s,
                primary_stems=primary_stems_from_tp2s(tp2s) if tp2s else [],
            )

    # 2) asset filename match in library
    for asset in mod.asset_names:
        path = archives_by_sha.get(f"name:{asset}")
        if path and path.is_file():
            tp2s = list_tp2_in_archive(path)
            return ArtifactHit(
                source="archive",
                path=str(path),
                tp2_paths=tp2s,
                primary_stems=primary_stems_from_tp2s(tp2s) if tp2s else [],
            )

    # 3) staging/{mod_id}/
    if staging_root and staging_root.is_dir():
        # Exact folder name (may include #)
        candidate = staging_root / mod.id
        if candidate.is_dir():
            tp2s = list_tp2_in_dir(candidate)
            return ArtifactHit(
                source="staging",
                path=str(candidate),
                tp2_paths=tp2s,
                primary_stems=primary_stems_from_tp2s(tp2s),
            )
        # Windows-safe filename variants (c-sodrt.json style)
        safe = mod.id.replace("#", "-")
        candidate2 = staging_root / safe
        if candidate2.is_dir():
            tp2s = list_tp2_in_dir(candidate2)
            return ArtifactHit(
                source="staging",
                path=str(candidate2),
                tp2_paths=tp2s,
                primary_stems=primary_stems_from_tp2s(tp2s),
            )

    # 4) extracted libraries — match folder by id / aliases, or by primary tp2 stem
    id_lc = mod.id.lower()
    alias_lc = {a.lower() for a in mod.aliases}
    wanted = {id_lc} | alias_lc
    for root in extracted_roots:
        if not root.is_dir():
            continue
        for child in root.iterdir():
            if not child.is_dir():
                continue
            name_lc = child.name.lower()
            tp2s = list_tp2_in_dir(child)
            stems = primary_stems_from_tp2s(tp2s)
            stems_lc = {s.lower() for s in stems}
            if name_lc in wanted or stems_lc.intersection(wanted):
                return ArtifactHit(
                    source="extracted",
                    path=str(child),
                    tp2_paths=tp2s,
                    primary_stems=stems,
                )
            # Normalize separators: back_to_brynnlaw ≈ Back-to-Brynnlaw
            norm_folder = re.sub(r"[^a-z0-9]+", "", name_lc)
            norm_id = re.sub(r"[^a-z0-9]+", "", id_lc)
            if norm_folder and norm_folder == norm_id:
                return ArtifactHit(
                    source="extracted",
                    path=str(child),
                    tp2_paths=tp2s,
                    primary_stems=stems,
                )
    return None


def classify(mod: CatalogMod, hit: ArtifactHit | None, all_ids: set[str]) -> ScanRow:
    row = ScanRow(
        mod_id=mod.id,
        catalog_path=str(mod.path).replace("\\", "/"),
        aliases=list(mod.aliases),
    )
    if hit is None:
        row.status = "no_artifact"
        return row

    row.artifact = f"{hit.source}:{hit.path}"
    row.tp2_paths = hit.tp2_paths
    row.primary_stems = hit.primary_stems

    if not hit.tp2_paths and hit.source == "archive":
        # Non-zip or unlistable — still scanned as present but unresolved
        row.status = "artifact_no_tp2_list"
        row.notes = "archive present but .tp2 listing failed (exe/7z/rar or corrupt)"
        return row

    if not hit.primary_stems:
        row.status = "no_tp2"
        row.notes = "artifact found but no .tp2 inside"
        return row

    stems_lc = [s.lower() for s in hit.primary_stems]
    id_lc = mod.id.lower()
    aliases_lc = {a.lower() for a in mod.aliases}
    covered = id_lc in stems_lc or bool(aliases_lc.intersection(stems_lc))

    # Incorrect aliases: declared aliases that don't appear, and id also doesn't match
    bad_aliases = sorted(a for a in mod.aliases if a.lower() not in stems_lc)
    if mod.aliases and not covered and bad_aliases:
        row.status = "incorrect_alias"
        row.suggested_aliases = [
            s for s in hit.primary_stems if s.lower() != id_lc and s.lower() not in aliases_lc
        ]
        row.notes = f"aliases not found in artifact: {bad_aliases}; stems={hit.primary_stems}"
        return row

    if covered:
        # Extra unused aliases are OK (historical); still matched
        row.status = "matched"
        if bad_aliases:
            row.notes = f"matched via id/other alias; unused aliases={bad_aliases}"
        return row

    # Missing alias — stem(s) differ from id
    suggestions = [s for s in hit.primary_stems if s.lower() != id_lc]
    if len(suggestions) == 0:
        row.status = "matched"  # only id-case variants somehow
        return row

    # Collision check: suggested stem equals another catalog id
    collisions = [s for s in suggestions if s.lower() in all_ids and s.lower() != id_lc]
    if len(suggestions) > 1 or collisions:
        row.status = "ambiguous"
        row.suggested_aliases = suggestions
        if collisions:
            row.notes = f"suggested stem(s) collide with other catalog id(s): {collisions}"
        else:
            row.notes = f"multiple primary stems: {suggestions}"
        return row

    row.status = "missing_alias"
    row.suggested_aliases = suggestions
    row.notes = f"catalog id ≠ tp2 stem `{suggestions[0]}`"
    return row


def apply_safe_aliases(rows: list[ScanRow], catalog_root: Path) -> list[tuple[str, str]]:
    """Add single safe suggested aliases. Returns list of (mod_id, alias)."""
    applied: list[tuple[str, str]] = []
    by_id = {r.mod_id: r for r in rows if r.status == "missing_alias"}
    for mod_id, row in by_id.items():
        if len(row.suggested_aliases) != 1:
            continue
        alias = row.suggested_aliases[0]
        path = Path(row.catalog_path)
        if not path.is_file():
            # resolve relative to catalog_root if needed
            cand = catalog_root / Path(*Path(row.catalog_path).parts[-3:])
            path = cand if cand.is_file() else path
        data = json.loads(path.read_text(encoding="utf-8"))
        existing = [
            a for a in (data.get("tp2_aliases") or []) if isinstance(a, str) and a.strip()
        ]
        if any(a.lower() == alias.lower() for a in existing):
            continue
        existing.append(alias)
        data["tp2_aliases"] = existing
        path.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        applied.append((mod_id, alias))
    return applied


def write_report(
    path: Path,
    rows: list[ScanRow],
    library_dirs: list[Path],
    staging: Path | None,
    extracted: list[Path],
    applied: list[tuple[str, str]] | None = None,
) -> None:
    counts = defaultdict(int)
    for r in rows:
        counts[r.status] += 1
    scanned = sum(1 for r in rows if r.status != "no_artifact")
    matched = counts["matched"]
    missing = counts["missing_alias"]
    ambiguous = counts["ambiguous"]
    incorrect = counts["incorrect_alias"]

    lines: list[str] = []
    lines.append("---")
    lines.append("cursor:")
    lines.append('  subagentId: "bc-8d7bc1ae-6984-59b8-a537-659176fca639"')
    lines.append("---")
    lines.append("")
    lines.append("# TP2 alias scan")
    lines.append("")
    lines.append("Agent-consumed findings: catalog id/folder vs real `.tp2` stems in local artifacts.")
    lines.append("")
    lines.append("## Environment")
    lines.append("")
    lines.append("- Machine: Nimrod-PC")
    lines.append("- Repo: `https://github.com/nimrodyanai/InfinityInstaller` @ latest `main`")
    lines.append(
        "- `sources.mod_download_library`: **unset** in portable `bgmm-data/config/config.json` "
        "(overnight install used per-clone `mods-download/`)"
    )
    lines.append("- Library roots scanned:")
    for d in library_dirs:
        lines.append(f"  - `{d}`")
    if staging:
        lines.append(f"- Staging: `{staging}`")
    for d in extracted:
        lines.append(f"- Extracted: `{d}`")
    lines.append("")
    lines.append("## Counts")
    lines.append("")
    lines.append(f"| Metric | Count |")
    lines.append(f"| --- | ---: |")
    lines.append(f"| Catalog mods | {len(rows)} |")
    lines.append(f"| Scanned (local artifact) | {scanned} |")
    lines.append(f"| Matched (id or existing alias) | {matched} |")
    lines.append(f"| Missing alias | {missing} |")
    lines.append(f"| Ambiguous | {ambiguous} |")
    lines.append(f"| Incorrect alias | {incorrect} |")
    lines.append(f"| No artifact | {counts['no_artifact']} |")
    lines.append(f"| Artifact, no tp2 list | {counts['artifact_no_tp2_list']} |")
    lines.append(f"| Artifact, empty tp2 | {counts['no_tp2']} |")
    lines.append("")

    def section(title: str, status: str) -> None:
        subset = [r for r in rows if r.status == status]
        lines.append(f"## {title} ({len(subset)})")
        lines.append("")
        if not subset:
            lines.append("_None._")
            lines.append("")
            return
        for r in subset:
            lines.append(f"### `{r.mod_id}`")
            lines.append("")
            lines.append(f"- Catalog: `{r.catalog_path}`")
            lines.append(f"- Existing aliases: `{r.aliases}`")
            lines.append(f"- Artifact: `{r.artifact}`")
            lines.append(f"- Primary stems: `{r.primary_stems}`")
            if r.suggested_aliases:
                lines.append(f"- Suggested aliases: `{r.suggested_aliases}`")
            if r.notes:
                lines.append(f"- Notes: {r.notes}")
            if r.tp2_paths:
                shown = r.tp2_paths[:12]
                extra = len(r.tp2_paths) - len(shown)
                lines.append("- TP2 paths:")
                for p in shown:
                    lines.append(f"  - `{p}`")
                if extra > 0:
                    lines.append(f"  - … +{extra} more")
            lines.append("")

    section("Missing alias (safe fix candidates)", "missing_alias")
    section("Ambiguous (human review)", "ambiguous")
    section("Incorrect alias", "incorrect_alias")
    section("Artifact present but .tp2 unlistable", "artifact_no_tp2_list")

    lines.append("## Matched sample (first 30)")
    lines.append("")
    matched_rows = [r for r in rows if r.status == "matched"][:30]
    if not matched_rows:
        lines.append("_None._")
    else:
        for r in matched_rows:
            alias_note = f" aliases={r.aliases}" if r.aliases else ""
            lines.append(
                f"- `{r.mod_id}` → `{r.primary_stems}`{alias_note} ({r.artifact})"
            )
    lines.append("")

    if applied is not None:
        lines.append("## Applied safe fixes")
        lines.append("")
        if not applied:
            lines.append("_None applied._")
        else:
            for mid, alias in applied:
                lines.append(f"- `{mid}` ← `{alias}`")
        lines.append("")

    lines.append("## Method")
    lines.append("")
    lines.append("1. Load every `catalog/mods/**/*.json` (`id`, `tp2_aliases`, source `sha256` / asset name).")
    lines.append(
        "2. Index `{sha16}_{filename}` archives under library dirs; also scan staging/`{id}` and extracted trees."
    )
    lines.append("3. List `.tp2` via zip member names (`.zip`/`.iemod`) or directory walk (staging/extracted).")
    lines.append(
        "4. Primary stem = basename after stripping `setup-` / `.tp2`, skipping nested `other`/`tools` paths."
    )
    lines.append(
        "5. **Matched** if catalog id or any alias equals a primary stem (case-insensitive), "
        "mirroring `find_tp2_in` exact/setup rules from #48/#60."
    )
    lines.append(
        "6. **Missing alias** = single non-colliding stem ≠ id with no covering alias. "
        "**Ambiguous** = multiple stems or stem equals another catalog id."
    )
    lines.append("7. Does **not** bulk-import untagged mods.")
    lines.append("")

    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def parse_args() -> argparse.Namespace:
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--catalog-root", type=Path, default=Path("catalog/mods"))
    p.add_argument(
        "--library",
        type=Path,
        action="append",
        default=[],
        help="mods-download / shared library directory (repeatable)",
    )
    p.add_argument("--staging", type=Path, default=None)
    p.add_argument(
        "--extracted",
        type=Path,
        action="append",
        default=[],
        help="Extracted mod tree root (repeatable)",
    )
    p.add_argument("--report", type=Path, required=True)
    p.add_argument(
        "--apply-safe",
        action="store_true",
        help="Write single safe suggested aliases into catalog JSON files",
    )
    p.add_argument(
        "--json-out",
        type=Path,
        default=None,
        help="Optional machine-readable JSON summary",
    )
    return p.parse_args()


def main() -> int:
    args = parse_args()
    catalog_root = args.catalog_root
    if not catalog_root.is_dir():
        print(f"catalog root missing: {catalog_root}", file=sys.stderr)
        return 2

    library_dirs = list(args.library or [])
    staging = args.staging
    extracted = list(args.extracted or [])

    mods = load_catalog(catalog_root)
    all_ids = {m.id.lower() for m in mods}
    archives = index_library_archives(library_dirs)

    rows: list[ScanRow] = []
    for mod in mods:
        hit = find_artifact_for_mod(mod, archives, staging, extracted)
        # If archive hit had no tp2 list, try staging as enrichment
        if hit and hit.source == "archive" and not hit.tp2_paths and staging:
            stage_hit = find_artifact_for_mod(
                CatalogMod(mod.path, mod.id, mod.aliases, [], []),
                {},
                staging,
                [],
            )
            if stage_hit and stage_hit.tp2_paths:
                hit.tp2_paths = stage_hit.tp2_paths
                hit.primary_stems = stage_hit.primary_stems
                hit.source = "archive+staging"
                hit.path = f"{hit.path} | {stage_hit.path}"
        rows.append(classify(mod, hit, all_ids))

    applied: list[tuple[str, str]] | None = None
    if args.apply_safe:
        applied = apply_safe_aliases(rows, catalog_root)

    write_report(
        args.report,
        rows,
        library_dirs,
        staging,
        extracted,
        applied=applied,
    )

    if args.json_out:
        payload = {
            "counts": {
                "catalog": len(rows),
                "scanned": sum(1 for r in rows if r.status != "no_artifact"),
                "matched": sum(1 for r in rows if r.status == "matched"),
                "missing_alias": sum(1 for r in rows if r.status == "missing_alias"),
                "ambiguous": sum(1 for r in rows if r.status == "ambiguous"),
                "incorrect_alias": sum(1 for r in rows if r.status == "incorrect_alias"),
            },
            "missing_alias": [
                {
                    "id": r.mod_id,
                    "suggested": r.suggested_aliases,
                    "artifact": r.artifact,
                    "stems": r.primary_stems,
                }
                for r in rows
                if r.status == "missing_alias"
            ],
            "ambiguous": [
                {
                    "id": r.mod_id,
                    "suggested": r.suggested_aliases,
                    "notes": r.notes,
                    "stems": r.primary_stems,
                }
                for r in rows
                if r.status == "ambiguous"
            ],
            "incorrect_alias": [
                {
                    "id": r.mod_id,
                    "aliases": r.aliases,
                    "stems": r.primary_stems,
                    "notes": r.notes,
                }
                for r in rows
                if r.status == "incorrect_alias"
            ],
            "applied": [{"id": i, "alias": a} for i, a in (applied or [])],
        }
        args.json_out.parent.mkdir(parents=True, exist_ok=True)
        args.json_out.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")

    print(
        json.dumps(
            {
                "catalog": len(rows),
                "scanned": sum(1 for r in rows if r.status != "no_artifact"),
                "matched": sum(1 for r in rows if r.status == "matched"),
                "missing_alias": sum(1 for r in rows if r.status == "missing_alias"),
                "ambiguous": sum(1 for r in rows if r.status == "ambiguous"),
                "incorrect_alias": sum(1 for r in rows if r.status == "incorrect_alias"),
                "report": str(args.report),
                "applied": len(applied or []),
            },
            indent=2,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
