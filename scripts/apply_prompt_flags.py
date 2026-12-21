#!/usr/bin/env python3
"""Apply a tp2 prompt scan (`prompt-flags.json`) to the catalog as `reads_input`.

Input shape:
  {"mods": {"<mod id>": {"status": "...", "mod_level_read": bool,
                          "prompting_components": [designated, ...]}}}

For every mod whose status is not `not_scanned`, components listed in
`prompting_components` get `"reads_input": true`; every other component of that
mod has the flag removed (the scan is the source of truth). `not_scanned` mods
are left untouched and listed in the report. Both `catalog/mods/**.json` and the
compiled `catalog/dist/catalog.v1.json` are updated; re-run the validator
afterwards (`--validate` does it) so dist stays byte-identical to a fresh compile
and the "no default-selected component is flagged" check runs.

Prompts the installer already answers on its own are never flagged (see
INSTALLER_HANDLED), otherwise force-defaults would stop installing those mods.

Usage:
  python3 scripts/apply_prompt_flags.py FLAGS.json [--catalog catalog]
         [--report REPORT.md] [--dry-run] [--validate] [--ignore mod:comp ...]
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
from pathlib import Path

# Prompts the installer answers or avoids itself; flagging them would skip the mod.
INSTALLER_HANDLED: dict[str, dict[int, str]] = {
    "eet": {0: "bgee path is passed via --args-list p <path>"},
    "cdtweaks": {
        3176: "Tweaks Anthology Minimum Stats Cheat is auto-answered",
        3183: "Tweaks Anthology Romance Cheats / speed is auto-answered",
        3210: "Tweaks Anthology Romance Cheats is auto-answered",
    },
}


def dump_like(original: str, data, *, trailing_newline: bool, sort_keys: bool = False) -> str:
    """Serialize with the same escaping style as `original` (some files use \\uXXXX)."""
    for ensure_ascii in (False, True):
        out = json.dumps(data, indent=2, ensure_ascii=ensure_ascii, sort_keys=sort_keys)
        if trailing_newline:
            out += "\n"
        if out == original:
            return out
    return json.dumps(data, indent=2, ensure_ascii=False, sort_keys=sort_keys) + (
        "\n" if trailing_newline else ""
    )


def sync_component(comp: dict, flagged: bool, *, sort_keys: bool) -> bool:
    """Set or clear `reads_input`; return True when the component changed."""
    had = comp.get("reads_input")
    if flagged:
        if had is True:
            return False
        comp["reads_input"] = True
    else:
        if "reads_input" not in comp:
            return False
        del comp["reads_input"]
    if sort_keys:
        items = sorted(comp.items())
        comp.clear()
        comp.update(items)
    return True


def apply_to_mod(mod: dict, wanted: set[int], *, sort_keys: bool) -> tuple[int, set[int]]:
    changed = 0
    present: set[int] = set()
    for comp in mod.get("components", []) or []:
        designated = comp.get("designated")
        present.add(designated)
        if sync_component(comp, designated in wanted, sort_keys=sort_keys):
            changed += 1
    return changed, wanted - present


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("flags", type=Path)
    ap.add_argument("--catalog", type=Path, default=Path("catalog"))
    ap.add_argument("--report", type=Path)
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--validate", action="store_true", help="run catalog-validator afterwards")
    ap.add_argument("--ignore", action="append", default=[], metavar="MOD:COMPONENT")
    args = ap.parse_args()

    scan = json.loads(args.flags.read_text(encoding="utf-8"))
    scan_mods: dict[str, dict] = scan.get("mods", {})

    ignore: dict[str, set[int]] = {}
    for mod_id, comps in INSTALLER_HANDLED.items():
        ignore.setdefault(mod_id, set()).update(comps)
    for item in args.ignore:
        mod_id, _, comp = item.partition(":")
        ignore.setdefault(mod_id, set()).add(int(comp))

    mod_files: dict[str, Path] = {}
    for path in sorted((args.catalog / "mods").rglob("*.json")):
        data = json.loads(path.read_text(encoding="utf-8"))
        mod_files[data["id"]] = path

    not_scanned: list[str] = []
    unknown_mods: list[str] = []
    missing_components: dict[str, list[int]] = {}
    mod_level: list[str] = []
    handled: list[str] = []
    wanted_by_mod: dict[str, set[int]] = {}
    for mod_id, info in sorted(scan_mods.items()):
        status = str(info.get("status", "")).lower()
        if mod_id not in mod_files:
            unknown_mods.append(mod_id)
            continue
        if status == "not_scanned":
            not_scanned.append(mod_id)
            continue
        if info.get("mod_level_read"):
            mod_level.append(mod_id)
        wanted = {int(c) for c in info.get("prompting_components", [])}
        for c in sorted(wanted & ignore.get(mod_id, set())):
            handled.append(f"{mod_id}:{c}")
        wanted -= ignore.get(mod_id, set())
        wanted_by_mod[mod_id] = wanted

    changed_components = 0
    changed_files: list[Path] = []
    for mod_id, wanted in wanted_by_mod.items():
        path = mod_files[mod_id]
        original = path.read_text(encoding="utf-8")
        data = json.loads(original)
        n, missing = apply_to_mod(data, wanted, sort_keys=False)
        if missing:
            missing_components[mod_id] = sorted(missing)
        if n:
            changed_components += n
            changed_files.append(path)
            if not args.dry_run:
                path.write_text(
                    dump_like(original, data, trailing_newline=original.endswith("\n")),
                    encoding="utf-8",
                )

    dist_path = args.catalog / "dist" / "catalog.v1.json"
    if dist_path.is_file():
        original = dist_path.read_text(encoding="utf-8")
        dist = json.loads(original)
        dist_changed = 0
        for mod in dist.get("mods", []):
            wanted = wanted_by_mod.get(mod.get("id"))
            if wanted is None:
                continue
            n, _ = apply_to_mod(mod, wanted, sort_keys=True)
            dist_changed += n
        if dist_changed and not args.dry_run:
            dist_path.write_text(
                dump_like(original, dist, trailing_newline=original.endswith("\n")),
                encoding="utf-8",
            )

    lines = [
        "# Prompt flags applied",
        "",
        f"- scanned mods applied: {len(wanted_by_mod)}",
        f"- components changed in catalog/mods: {changed_components} across {len(changed_files)} file(s)",
        f"- mods not_scanned (flags untouched): {len(not_scanned)}",
        f"- mods with a mod-level read (ALWAYS / preamble): {len(mod_level)}",
        f"- prompting components left unflagged because the installer handles them: {len(handled)}",
        f"- scan mod ids not in catalog: {len(unknown_mods)}",
        f"- flagged components missing from catalog components[]: {sum(len(v) for v in missing_components.values())}",
        "",
    ]

    def section(title: str, items: list[str]) -> None:
        lines.append(f"## {title} ({len(items)})")
        lines.append("")
        lines.extend(f"- `{i}`" for i in items) if items else lines.append("none")
        lines.append("")

    section("not_scanned mods", not_scanned)
    section("mod-level reads (cannot be fixed by component flags)", mod_level)
    section("handled by the installer, not flagged", handled)
    section("scan mod ids not in catalog", unknown_mods)
    section(
        "flagged components missing from catalog",
        [f"{m}: {c}" for m, c in sorted(missing_components.items())],
    )
    text = "\n".join(lines)
    print(text)
    if args.report:
        args.report.write_text(text, encoding="utf-8")

    if args.dry_run:
        print("(dry run: nothing written)")
    if args.validate and not args.dry_run:
        return subprocess.call(
            [
                "cargo", "run", "-q", "-p", "catalog-validator", "--", "validate",
                "--catalog", str(args.catalog),
            ]
        )
    return 0


if __name__ == "__main__":
    sys.exit(main())
