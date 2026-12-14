#!/usr/bin/env python3
"""Batch 2: next ~200 BIO-indexed mods into InfinityInstaller with SHA-256 pins.

Same discovery-only rules as batch 1. Continues after batch 1 merged to main.
Also attempts Weasel wpdmdl direct URLs when present.
"""
from __future__ import annotations

import json
import re
import sys
import time
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))

import catalog_import_bio_batch1 as b1  # noqa: E402
import expand_catalog_batch as ec  # noqa: E402

BIO_TOML = b1.BIO_TOML
WORK = Path("/tmp/catalog-bio-batch2")
ACCEPTED_LOG = WORK / "accepted.jsonl"
DEFERRED_LOG = WORK / "deferred.jsonl"
TARGET = 200
OVERFLOW = "batch_overflow_after_200"


def build_weasel_stable(row: dict) -> dict | None:
    url = row["url"]
    if not url or ("wpdmdl" not in url and "weaselmods" not in url):
        return None
    # Prefer explicit download endpoints; hash whatever stable URL BIO listed.
    mod = b1.build_mod_dict(row, row.get("repo") or "weasel")
    mod["pub"] = "weasel"
    mod["authors"] = ["Weasel Mods"]
    mod["homepage"] = url if url.startswith("http") else "https://weaselmods.net/"
    mod["direct_url"] = url
    # Infer a crude version from URL query if present
    m = re.search(r"wpdmdl=(\d+)", url)
    mod["version"] = f"wpdmdl-{m.group(1)}" if m else "unknown"
    entry = ec.build_weasel(mod)
    if entry:
        entry["publisher_id"] = "weasel"
        entry["notes"] = (
            "Link-only: archives stay on the publisher host. "
            "Discovered via BIO public index; Weasel Download Manager pin."
        )
    return entry


def main() -> int:
    WORK.mkdir(parents=True, exist_ok=True)
    if not BIO_TOML.is_file():
        print(f"missing discovery file {BIO_TOML}", file=sys.stderr)
        return 2

    ii_ids, ii_repos, ii_names = b1.load_ii_index()
    bio = b1.parse_bio_mods(BIO_TOML.read_text(encoding="utf-8", errors="replace"))
    print(f"BIO mods={len(bio)} II ids={len(ii_ids)} (batch 2)", flush=True)

    accepted = 0
    deferred_n = 0
    seen_ids: set[str] = set()
    seen_repos: set[str] = set()
    af = ACCEPTED_LOG.open("w", encoding="utf-8")
    df = DEFERRED_LOG.open("w", encoding="utf-8")
    defer_counts: Counter[str] = Counter()
    t0 = time.time()

    for row in bio:
        if accepted >= TARGET:
            kind, reason = b1.classify_candidate(row, ii_ids, ii_repos, ii_names)
            if kind == "candidate":
                b1.defer(df, row, OVERFLOW)
                deferred_n += 1
                defer_counts[OVERFLOW] += 1
            continue

        kind, reason = b1.classify_candidate(row, ii_ids, ii_repos, ii_names)
        if kind != "candidate":
            if kind == "defer":
                b1.defer(df, row, reason)
                deferred_n += 1
                defer_counts[reason] += 1
            continue

        pin_kind = reason
        repo = row["repo"]
        if pin_kind == "gitlab":
            m = re.search(r"gitlab\.com/([^/]+/[^/?#]+)", row["url"])
            repo = m.group(1) if m else row["repo"]
        if pin_kind == "github_direct":
            m = re.search(r"github\.com/([^/]+/[^/]+)", row["url"])
            if not m:
                b1.defer(df, row, "github_direct_unparseable")
                deferred_n += 1
                defer_counts["github_direct_unparseable"] += 1
                continue
            repo = m.group(1)

        sid = row["sid"]
        if sid in seen_ids or (repo and repo.lower() in seen_repos):
            b1.defer(df, row, "duplicate_in_batch")
            deferred_n += 1
            defer_counts["duplicate_in_batch"] += 1
            continue

        print(f"[{accepted+1}/{TARGET}] pin {sid} ({pin_kind}) {repo or row['url'][:60]}", flush=True)
        entry = None
        try:
            if pin_kind in ("github", "github_direct"):
                ok, tag, assets = b1.has_github_stable_pin(repo)
                if not ok or not tag:
                    b1.defer(df, row, "no_github_tag_or_release")
                    deferred_n += 1
                    defer_counts["no_github_tag_or_release"] += 1
                    continue
                mod = b1.build_mod_dict(row, repo)
                entry = b1.build_github_stable(mod, tag, assets)
            elif pin_kind == "gitlab":
                ok, tag, assets, zip_url = b1.has_gitlab_stable_pin(repo)
                if not ok or not tag or not zip_url:
                    b1.defer(df, row, "no_gitlab_tag_or_release")
                    deferred_n += 1
                    defer_counts["no_gitlab_tag_or_release"] += 1
                    continue
                mod = b1.build_mod_dict(row, repo)
                mod["homepage"] = row["url"] or f"https://gitlab.com/{repo}"
                entry = b1.build_gitlab_stable(mod, tag, assets, zip_url)
            elif pin_kind == "weasel":
                entry = build_weasel_stable(row)
                if not entry:
                    b1.defer(df, row, "weasel_pin_failed")
                    deferred_n += 1
                    defer_counts["weasel_pin_failed"] += 1
                    continue
            else:
                b1.defer(df, row, f"unsupported_pin_kind_{pin_kind}")
                deferred_n += 1
                defer_counts[f"unsupported_pin_kind_{pin_kind}"] += 1
                continue
        except Exception as exc:
            b1.defer(df, {**row, "error": str(exc)}, "pin_exception")
            deferred_n += 1
            defer_counts["pin_exception"] += 1
            print(f"WARN exception {sid}: {exc}", flush=True)
            continue

        if not entry or not entry.get("sources"):
            b1.defer(df, row, "pin_failed")
            deferred_n += 1
            defer_counts["pin_failed"] += 1
            continue
        if any(not s.get("sha256") for s in entry["sources"]):
            b1.defer(df, row, "missing_sha256")
            deferred_n += 1
            defer_counts["missing_sha256"] += 1
            continue

        path = ec.write_entry(entry)
        seen_ids.add(sid)
        if repo:
            seen_repos.add(repo.lower())
        ii_ids.add(sid)
        if repo:
            ii_repos.add(repo.lower())
        accepted += 1
        af.write(
            json.dumps(
                {
                    "id": entry["id"],
                    "repo": repo,
                    "version": entry.get("version"),
                    "publisher_id": entry.get("publisher_id"),
                    "path": str(path.relative_to(ROOT)),
                    "sha256": entry["sources"][0]["sha256"],
                    "size_bytes": entry["sources"][0].get("size_bytes"),
                    "pin_kind": pin_kind,
                },
                ensure_ascii=False,
            )
            + "\n"
        )
        af.flush()
        print(
            f"  OK {entry['id']} v={entry.get('version')} sha={entry['sources'][0]['sha256'][:12]}…",
            flush=True,
        )

    af.close()
    df.close()
    summary = {
        "batch": 2,
        "accepted": accepted,
        "deferred_logged": deferred_n,
        "defer_reasons": dict(defer_counts),
        "elapsed_sec": round(time.time() - t0, 1),
        "target": TARGET,
        "bio_total": len(bio),
        "ii_ids_at_start_approx": len(ii_ids) - accepted,
    }
    (WORK / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary, indent=2), flush=True)
    return 0 if accepted > 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
