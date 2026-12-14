#!/usr/bin/env python3
"""Batch 1: import ~200 BIO-indexed mods into InfinityInstaller with SHA-256 pins.

BIO's public default_mod_downloads.toml is a discovery source only (paths, names,
repos). We do not copy BIO code or commit that proprietary-style list blob.
Stable pins come from official GitHub/GitLab release assets or tag zipballs.
"""
from __future__ import annotations

import json
import re
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))

import expand_catalog_batch as ec  # noqa: E402

BIO_TOML = Path("/tmp/bio_default_mod_downloads.toml")
WORK = Path("/tmp/catalog-bio-batch1")
ACCEPTED_LOG = WORK / "accepted.jsonl"
DEFERRED_LOG = WORK / "deferred.jsonl"
TARGET = 200

GAME_TAG = re.compile(r"\b(BGEE|BG2EE|SoD|SOD|EET|BG1|BG2|Tutu|BGT)\b", re.I)
OUT_OF_SCOPE = re.compile(r"\b(PSTEE|PST|IWD2|IWDEE|IWD|NWN)\b", re.I)

ORG_PUBLISHER = {
    "gibberlings3": "g3",
    "spellholdstudios": "shs",
    "spellhold-studios": "shs",
    "pocket-plane-group": "ppg",
    "theartisanbg": "artisan",
}


def parse_bio_mods(text: str) -> list[dict]:
    chunks = re.split(r"\n\[\[mods\]\]\n", text)
    out: list[dict] = []
    for ch in chunks[1:]:
        name_m = re.search(r'^name = "(.*)"', ch, re.M)
        tp2_m = re.search(r'^tp2 = "(.*)"', ch, re.M)
        st = re.search(r'type = "(.*?)"', ch)
        url_m = re.search(r'url = "(.*?)"', ch)
        repo_m = re.search(r'repo = "(.*?)"', ch)
        cats_m = re.search(r"^categories = \[(.*)\]", ch, re.M)
        name = name_m.group(1) if name_m else ""
        tp2 = tp2_m.group(1) if tp2_m else ""
        out.append(
            {
                "name": name,
                "tp2": tp2,
                "sid": ec.safe_id_from_tp2(tp2) if tp2 else "",
                "type": st.group(1) if st else "",
                "url": url_m.group(1) if url_m else "",
                "repo": repo_m.group(1) if repo_m else "",
                "cats": cats_m.group(1) if cats_m else "",
            }
        )
    return out


def load_ii_index() -> tuple[set[str], set[str], set[str]]:
    ids: set[str] = set()
    aliases: set[str] = set()
    repos: set[str] = set()
    names: set[str] = set()
    for p in (ec.CATALOG / "mods").rglob("*.json"):
        d = json.loads(p.read_text())
        mid = (d.get("id") or p.stem).lower()
        ids.add(mid)
        aliases.add(mid)
        names.add((d.get("name") or "").lower())
        for a in d.get("tp2_aliases") or []:
            aliases.add(str(a).lower())
        for s in d.get("sources") or []:
            if s.get("github_repo"):
                repos.add(s["github_repo"].lower())
            m = re.search(r"github\.com/([^/]+/[^/]+)", s.get("url") or "")
            if m:
                repos.add(m.group(1).lower())
            m = re.search(r"gitlab\.com/([^/]+/[^/]+)", s.get("url") or "")
            if m:
                repos.add(m.group(1).lower())
    return ids | aliases, repos, names


def games_from_cats(cats: str, name: str) -> list[str]:
    blob = f"{cats} {name}".lower()
    games: list[str] = []
    if re.search(r"\bbgee\b|\bbg1\b|\btutu\b", blob):
        games.append("BGEE")
    if re.search(r"\bsod\b|dragonspear", blob):
        games.append("SOD")
    if re.search(r"\bbg2ee\b|\bbg2\b|\bbgt\b", blob):
        games.append("BG2EE")
    if re.search(r"\beet\b", blob) or not games:
        games.append("EET")
    # de-dupe preserve order
    seen = set()
    out = []
    for g in games:
        if g not in seen:
            seen.add(g)
            out.append(g)
    if "EET" not in out and ("BGEE" in out or "BG2EE" in out or "SOD" in out):
        out.append("EET")
    return out


def publisher_for(repo: str) -> str:
    org = (repo.split("/", 1)[0] if repo else "").lower()
    return ORG_PUBLISHER.get(org, "indie_github")


def authors_for(repo: str, pub: str) -> list[str]:
    org = (repo.split("/", 1)[0] if repo else "unknown")
    if pub == "g3":
        return ["The Gibberlings Three"]
    if pub == "shs":
        return ["Spellhold Studios"]
    if pub == "ppg":
        return ["Pocket Plane Group"]
    if pub == "artisan":
        return ["The Artisan"]
    return [org]


def defer(fh, row: dict, reason: str) -> None:
    row = dict(row)
    row["defer_reason"] = reason
    fh.write(json.dumps(row, ensure_ascii=False) + "\n")
    fh.flush()


def has_github_stable_pin(repo: str) -> tuple[bool, str | None, list[dict]]:
    rel = ec.latest_release(repo)
    tag = None
    assets: list[dict] = []
    if rel:
        tag = rel.get("tag_name")
        for a in rel.get("assets") or []:
            n = a.get("name") or ""
            if n.lower().endswith((".iemod", ".zip", ".exe", ".7z", ".tar.gz", ".tgz")):
                assets.append(
                    {
                        "name": n,
                        "url": a.get("browser_download_url"),
                        "size": a.get("size") or 0,
                    }
                )
    if not tag:
        tag = ec.latest_tag(repo)
    return bool(tag), tag, assets


def http_json(url: str, timeout: int = 60):
    req = urllib.request.Request(
        url,
        headers={
            "User-Agent": "InfinityInstaller-catalog/0.3 (+https://github.com/nimrodyanai/InfinityInstaller)",
            "Accept": "application/json",
        },
    )
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return json.loads(resp.read().decode())


def has_gitlab_stable_pin(project_path: str) -> tuple[bool, str | None, list[dict], str | None]:
    enc = urllib.parse.quote(project_path, safe="")
    tag = None
    assets: list[dict] = []
    try:
        rels = http_json(f"https://gitlab.com/api/v4/projects/{enc}/releases?per_page=5")
        if isinstance(rels, list) and rels:
            tag = rels[0].get("tag_name") or rels[0].get("name")
            links = ((rels[0].get("assets") or {}).get("links")) or []
            for link in links:
                name = link.get("name") or ""
                url = link.get("direct_asset_url") or link.get("url") or ""
                if url and name.lower().endswith((".iemod", ".zip", ".exe", ".7z", ".tar.gz", ".tgz")):
                    assets.append({"name": name, "url": url, "size": 0})
    except Exception:
        pass
    if not tag:
        try:
            tags = http_json(f"https://gitlab.com/api/v4/projects/{enc}/repository/tags?per_page=5")
            if isinstance(tags, list) and tags:
                tag = tags[0].get("name")
        except Exception:
            return False, None, [], None
    if not tag:
        return False, None, [], None
    zip_url = f"https://gitlab.com/{project_path}/-/archive/{tag}/{project_path.split('/')[-1]}-{tag}.zip"
    return True, tag, assets, zip_url


def build_mod_dict(row: dict, repo: str) -> dict:
    meta = ec.guess_meta(row["name"], row["cats"] + " " + row["tp2"])
    games = games_from_cats(row["cats"], row["name"])
    if games:
        meta["games"] = games
    pub = publisher_for(repo)
    return dict(
        id=row["sid"],
        pub=pub,
        name=row["name"] or row["sid"],
        authors=authors_for(repo, pub),
        cat=meta["cat"],
        tags=meta["tags"] + ["bio_discovery"],
        summary=f"{row['name']} ({row['tp2']}). Discovered via BIO public index; pinned from official host.",
        repo=repo,
        games=meta["games"],
        phase=meta["phase"],
        weight=meta.get("weight", 50) if isinstance(meta.get("weight"), int) else 50,
        homepage=row["url"] or f"https://github.com/{repo}",
        keep_id=True,
        aliases=[row["tp2"].lower()] if row["tp2"] and row["tp2"].lower() != row["sid"] else [],
    )


def build_github_stable(mod: dict, tag: str, assets: list[dict]) -> dict | None:
    """Like ec.build_github_mod but never falls back to floating commit zipballs."""
    repo = mod["repo"]
    sources = []
    version = tag
    if assets and not mod.get("zipball_tag"):
        for asset, plats in ec.pick_sources(assets):
            hashed = ec.hash_asset(asset)
            if not hashed:
                continue
            sha, size = hashed
            sources.append(ec.source_from_asset(repo, tag, asset, plats, sha, size or asset.get("size") or 0))
    if not sources:
        url = ec.zipball_url(repo, tag)
        try:
            sha, size = ec.sha256_of_url(url)
        except Exception as exc:
            print(f"WARN zipball hash failed {url}: {exc}", flush=True)
            return None
        src = {
            "kind": "github_release",
            "url": url,
            "github_repo": repo,
            "release_tag": tag,
            "asset_glob": url.rsplit("/", 1)[-1],
            "archive_type": "zip",
            "sha256": sha,
        }
        if size:
            src["size_bytes"] = size
        sources.append(src)
    comps, label_type, tp2_id = ec.components_from_github(repo, tag)
    entry = ec.base_entry(mod, version, sources, comps, label_type)
    if tp2_id and tp2_id != mod["id"] and tp2_id not in (mod.get("aliases") or []):
        entry.setdefault("tp2_aliases", [])
        if tp2_id not in entry["tp2_aliases"]:
            entry["tp2_aliases"].append(tp2_id)
    return entry


def build_gitlab_stable(mod: dict, tag: str, assets: list[dict], zip_url: str) -> dict | None:
    sources = []
    version = tag
    if assets:
        for asset, plats in ec.pick_sources(assets):
            hashed = ec.hash_asset(asset)
            if not hashed:
                continue
            sha, size = hashed
            src = {
                "kind": "direct_url",
                "url": asset["url"],
                "archive_type": ec.archive_type(asset["name"]),
                "sha256": sha,
                "release_tag": tag,
                "asset_glob": asset["name"],
            }
            if size:
                src["size_bytes"] = size
            if plats != ["windows", "linux", "macos"]:
                src["platform_filter"] = plats
            sources.append(src)
    if not sources:
        try:
            sha, size = ec.sha256_of_url(zip_url)
        except Exception as exc:
            print(f"WARN gitlab zip hash failed {zip_url}: {exc}", flush=True)
            return None
        src = {
            "kind": "direct_url",
            "url": zip_url,
            "archive_type": "zip",
            "sha256": sha,
            "release_tag": tag,
            "asset_glob": zip_url.rsplit("/", 1)[-1],
        }
        if size:
            src["size_bytes"] = size
        sources.append(src)
    comps: list[dict] = []
    label_type = "designated_only"
    # Best-effort: try components from downloaded zip if not huge
    size = sources[0].get("size_bytes") or 0
    if size and size < 90 * 1024 * 1024:
        try:
            comps, label_type = ec.components_from_zip_url(sources[0]["url"])
        except Exception as exc:
            print(f"WARN gitlab components {mod['id']}: {exc}", flush=True)
    entry = ec.base_entry(mod, version, sources, comps, label_type)
    entry["notes"] = (
        "Link-only: archives stay on the publisher host. "
        "Discovered via BIO public index; GitLab tag/release pin."
    )
    return entry


def classify_candidate(row: dict, ii_ids: set[str], ii_repos: set[str], ii_names: set[str]):
    sid = row["sid"]
    repo = row["repo"]
    name = row["name"]
    cats = row["cats"]
    if not sid:
        return "defer", "missing_tp2"
    if sid in ii_ids or name.lower() in ii_names or (repo and repo.lower() in ii_repos):
        return "skip_present", "already_in_ii"
    has_bg = bool(GAME_TAG.search(cats))
    only_other = bool(OUT_OF_SCOPE.search(cats)) and not has_bg
    if only_other:
        return "defer", "out_of_scope_engine"
    if not has_bg:
        return "defer", "no_bg_game_tag"
    if ec.should_skip_repo(repo or "", name, cats + " " + row["tp2"]):
        return "defer", "skip_fragment"
    if repo.lower().startswith("born2bsalty/"):
        return "defer", "bio_owned_mirror"
    t = row["type"]
    url = row["url"]
    if t == "github" and repo:
        return "candidate", "github"
    if t == "gitlab" and (repo or "gitlab.com" in url):
        return "candidate", "gitlab"
    if t == "url" and "github.com" in url and ("/releases/" in url or "/archive/" in url):
        return "candidate", "github_direct"
    if t == "url" and ("wpdmdl" in url or "weaselmods" in url):
        return "candidate", "weasel"
    return "defer", "manual_page_or_unstable"


def main() -> int:
    WORK.mkdir(parents=True, exist_ok=True)
    if not BIO_TOML.is_file():
        print(f"missing discovery file {BIO_TOML}", file=sys.stderr)
        return 2

    ii_ids, ii_repos, ii_names = load_ii_index()
    bio = parse_bio_mods(BIO_TOML.read_text(encoding="utf-8", errors="replace"))
    print(f"BIO mods={len(bio)} II ids={len(ii_ids)}", flush=True)

    accepted = 0
    deferred_n = 0
    seen_ids: set[str] = set()
    seen_repos: set[str] = set()

    # Truncate logs for a fresh run
    af = ACCEPTED_LOG.open("w", encoding="utf-8")
    df = DEFERRED_LOG.open("w", encoding="utf-8")

    defer_counts: Counter[str] = Counter()
    t0 = time.time()

    for row in bio:
        if accepted >= TARGET:
            # Remaining BIO rows that would have been candidates are deferred for later batches
            kind, reason = classify_candidate(row, ii_ids, ii_repos, ii_names)
            if kind == "candidate":
                defer(df, row, "batch_overflow_after_200")
                deferred_n += 1
                defer_counts["batch_overflow_after_200"] += 1
            continue

        kind, reason = classify_candidate(row, ii_ids, ii_repos, ii_names)
        if kind != "candidate":
            if kind == "defer":
                defer(df, row, reason)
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
                defer(df, row, "github_direct_unparseable")
                deferred_n += 1
                defer_counts["github_direct_unparseable"] += 1
                continue
            repo = m.group(1)

        if pin_kind == "weasel":
            defer(df, row, "weasel_deferred_to_later_batch")
            deferred_n += 1
            defer_counts["weasel_deferred_to_later_batch"] += 1
            continue

        sid = row["sid"]
        if sid in seen_ids or (repo and repo.lower() in seen_repos):
            defer(df, row, "duplicate_in_batch")
            deferred_n += 1
            defer_counts["duplicate_in_batch"] += 1
            continue

        print(f"[{accepted+1}/{TARGET}] pin {sid} ({pin_kind}) {repo}", flush=True)
        try:
            if pin_kind in ("github", "github_direct"):
                ok, tag, assets = has_github_stable_pin(repo)
                if not ok or not tag:
                    defer(df, row, "no_github_tag_or_release")
                    deferred_n += 1
                    defer_counts["no_github_tag_or_release"] += 1
                    continue
                mod = build_mod_dict(row, repo)
                # Prefer packaged release assets; allow zipball when only tags exist
                entry = build_github_stable(mod, tag, assets)
            elif pin_kind == "gitlab":
                ok, tag, assets, zip_url = has_gitlab_stable_pin(repo)
                if not ok or not tag or not zip_url:
                    defer(df, row, "no_gitlab_tag_or_release")
                    deferred_n += 1
                    defer_counts["no_gitlab_tag_or_release"] += 1
                    continue
                mod = build_mod_dict(row, repo)
                mod["homepage"] = row["url"] or f"https://gitlab.com/{repo}"
                entry = build_gitlab_stable(mod, tag, assets, zip_url)
            else:
                defer(df, row, f"unsupported_pin_kind_{pin_kind}")
                deferred_n += 1
                defer_counts[f"unsupported_pin_kind_{pin_kind}"] += 1
                continue
        except Exception as exc:
            defer(df, {**row, "error": str(exc)}, "pin_exception")
            deferred_n += 1
            defer_counts["pin_exception"] += 1
            print(f"WARN exception {sid}: {exc}", flush=True)
            continue

        if not entry or not entry.get("sources"):
            defer(df, row, "pin_failed")
            deferred_n += 1
            defer_counts["pin_failed"] += 1
            continue
        # Require SHA-256 on every source
        if any(not s.get("sha256") for s in entry["sources"]):
            defer(df, row, "missing_sha256")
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
        "accepted": accepted,
        "deferred_logged": deferred_n,
        "defer_reasons": dict(defer_counts),
        "elapsed_sec": round(time.time() - t0, 1),
        "target": TARGET,
        "bio_total": len(bio),
    }
    (WORK / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary, indent=2), flush=True)
    return 0 if accepted > 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
