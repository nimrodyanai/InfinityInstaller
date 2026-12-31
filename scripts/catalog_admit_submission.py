#!/usr/bin/env python3
"""Admit a Submit-for-review payload into a SHA-256-pinned catalog draft.

Never weakens pins: refuses to write a source without a verified SHA-256.
Does not mark installable until a human finishes components/categories and
opens a catalog PR. Untagged GitHub / WAF-only hosts without a durable URL
are rejected.

Usage:
  python3 scripts/catalog_admit_submission.py --issue 123
  python3 scripts/catalog_admit_submission.py --from-json submission.json \\
      --mod-id banana --publisher-id indie_github --write
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CATALOG = ROOT / "catalog"
CACHE = CATALOG / ".hash-cache"
DRAFTS = CATALOG / "review-queue" / "drafts"
UA = {
    "User-Agent": "InfinityInstaller-catalog-admit/0.1 (+https://github.com/nimrodyanai/InfinityInstaller)"
}
REPO = "nimrodyanai/InfinityInstaller"

GITHUB_ASSET_RE = re.compile(
    r"^https://github\.com/(?P<owner>[^/]+)/(?P<repo>[^/]+)/releases/download/"
    r"(?P<tag>[^/]+)/(?P<asset>[^/?#]+)$",
    re.I,
)
GITHUB_REPO_RE = re.compile(
    r"^https://github\.com/(?P<owner>[^/]+)/(?P<repo>[^/]+)/?(?:$|[?#])",
    re.I,
)


def die(msg: str, code: int = 1) -> None:
    print(f"error: {msg}", file=sys.stderr)
    raise SystemExit(code)


def sha256_of_url(url: str) -> tuple[str, int]:
    CACHE.mkdir(parents=True, exist_ok=True)
    key = hashlib.sha256(url.encode()).hexdigest()
    cache_file = CACHE / f"{key}.txt"
    if cache_file.exists():
        text = cache_file.read_text().strip().split()
        digest = text[0]
        size = int(text[1]) if len(text) > 1 else 0
        if len(digest) == 64 and all(c in "0123456789abcdef" for c in digest):
            print(f"hash cache hit {digest[:12]}… ({size} bytes)", flush=True)
            return digest, size
    print(f"hashing {url}", flush=True)
    req = urllib.request.Request(url, headers=UA)
    h = hashlib.sha256()
    size = 0
    last = time.time()
    try:
        with urllib.request.urlopen(req, timeout=600) as resp:
            while True:
                chunk = resp.read(1024 * 1024)
                if not chunk:
                    break
                h.update(chunk)
                size += len(chunk)
                now = time.time()
                if now - last > 15:
                    print(f"  … {size // (1024 * 1024)} MiB", flush=True)
                    last = now
    except urllib.error.HTTPError as e:
        die(
            f"download failed HTTP {e.code} for {url} — "
            "refuse pin (WAF/login wall or missing asset). Do not invent a hash."
        )
    except urllib.error.URLError as e:
        die(f"download failed for {url}: {e}")
    digest = h.hexdigest()
    if len(digest) != 64:
        die("internal: SHA-256 digest length invalid")
    cache_file.write_text(f"{digest} {size}\n")
    return digest, size


def archive_type_for(name_or_url: str) -> str:
    lower = name_or_url.lower().split("?", 1)[0]
    if lower.endswith(".iemod"):
        return "iemod"
    if lower.endswith(".7z"):
        return "7z"
    if lower.endswith(".rar"):
        return "rar"
    if lower.endswith(".tar.gz") or lower.endswith(".tgz"):
        return "tar_gz"
    if lower.endswith(".exe"):
        return "sfx_exe"
    return "zip"


def slugify(raw: str) -> str:
    s = re.sub(r"[^a-z0-9]+", "_", raw.lower()).strip("_")
    return s[:64] or "mod"


def extract_json_payload(text: str) -> dict:
    """Prefer fenced ```json blocks; fall back to whole-file JSON."""
    fence = re.search(r"```json\s*(\{.*?\})\s*```", text, re.S | re.I)
    if fence:
        return json.loads(fence.group(1))
    # Issue bodies may include YAML front matter for drafts.
    body = text
    if body.lstrip().startswith("---"):
        parts = body.split("---", 2)
        if len(parts) >= 3:
            body = parts[2]
    fence2 = re.search(r"```json\s*(\{.*?\})\s*```", body, re.S | re.I)
    if fence2:
        return json.loads(fence2.group(1))
    try:
        return json.loads(body)
    except json.JSONDecodeError:
        die("could not find a JSON submission payload in input")


def load_from_issue(number: int) -> dict:
    out = subprocess.run(
        [
            "gh",
            "issue",
            "view",
            str(number),
            "--repo",
            REPO,
            "--json",
            "body,title,url,number",
        ],
        check=False,
        capture_output=True,
        text=True,
    )
    if out.returncode != 0:
        die(f"gh issue view failed: {out.stderr.strip() or out.stdout.strip()}")
    data = json.loads(out.stdout)
    payload = extract_json_payload(data.get("body") or "")
    payload.setdefault("_issue_url", data.get("url"))
    payload.setdefault("_issue_number", data.get("number"))
    payload.setdefault("_issue_title", data.get("title"))
    return payload


def load_from_json(path: Path) -> dict:
    if str(path) == "-":
        return extract_json_payload(sys.stdin.read())
    return extract_json_payload(path.read_text(encoding="utf-8"))


def normalize_submission(raw: dict) -> dict:
    # Allow nested { submission: {...} } from SubmitReviewResult.
    if "submission" in raw and isinstance(raw["submission"], dict):
        raw = {**raw["submission"], **{k: v for k, v in raw.items() if k != "submission"}}
    url = (raw.get("official_download_url") or "").strip()
    if not url:
        die("official_download_url is required")
    publisher = (raw.get("publisher") or "").strip()
    if not publisher:
        die("publisher is required")
    game = (raw.get("game") or "").strip()
    if game not in ("BGEE", "BG2EE", "EET"):
        die("game must be BGEE, BG2EE, or EET")
    return {
        "id": raw.get("id"),
        "official_download_url": url,
        "homepage_url": (raw.get("homepage_url") or None) or None,
        "forum_url": (raw.get("forum_url") or None) or None,
        "publisher": publisher,
        "game": game,
        "notes": raw.get("notes"),
        "github_issue_url": raw.get("github_issue_url") or raw.get("_issue_url"),
        "_issue_number": raw.get("_issue_number"),
    }


def guess_mod_id(sub: dict, explicit: str | None) -> str:
    if explicit:
        return slugify(explicit)
    m = GITHUB_ASSET_RE.match(sub["official_download_url"])
    if m:
        asset = Path(m.group("asset")).stem
        return slugify(asset)
    m = GITHUB_REPO_RE.match(sub.get("homepage_url") or "")
    if m:
        return slugify(m.group("repo"))
    return slugify(Path(sub["official_download_url"].split("?", 1)[0]).stem or sub["publisher"])


def guess_publisher_id(sub: dict, explicit: str | None) -> str:
    if explicit:
        return slugify(explicit)
    known = {
        "gibberlings3": "g3",
        "g3": "g3",
        "spellhold": "shs",
        "shs": "shs",
        "pocket plane": "ppg",
        "ppg": "ppg",
        "artisan": "artisan",
        "weasel": "weasel",
    }
    low = sub["publisher"].lower()
    for key, pid in known.items():
        if key in low:
            return pid
    m = GITHUB_ASSET_RE.match(sub["official_download_url"]) or GITHUB_REPO_RE.match(
        sub.get("homepage_url") or ""
    )
    if m:
        return "indie_github"
    return slugify(sub["publisher"])


def build_source(url: str, sha: str, size: int) -> dict:
    if len(sha) != 64 or any(c not in "0123456789abcdef" for c in sha):
        die("refusing source without a lowercase 64-hex SHA-256 pin")
    if size < 1:
        die("refusing source with size_bytes < 1")
    m = GITHUB_ASSET_RE.match(url)
    if m:
        return {
            "kind": "github_release",
            "url": url,
            "github_repo": f"{m.group('owner')}/{m.group('repo')}",
            "release_tag": m.group("tag"),
            "asset_glob": m.group("asset"),
            "archive_type": archive_type_for(m.group("asset")),
            "sha256": sha,
            "size_bytes": size,
        }
    # Untagged repo root / tree URLs are not durable pins.
    if re.search(r"github\.com/[^/]+/[^/]+(?:$|/(?:tree|blob|releases/?)$)", url, re.I):
        die(
            "URL looks like an untagged GitHub repo/page — "
            "need a releases/download/... asset (or other durable archive). Pins not weakened."
        )
    return {
        "kind": "direct_url",
        "url": url,
        "archive_type": archive_type_for(url),
        "sha256": sha,
        "size_bytes": size,
    }


def draft_entry(sub: dict, mod_id: str, publisher_id: str, source: dict) -> dict:
    games = [sub["game"]]
    if sub["game"] == "EET":
        games = ["BG2EE", "EET"]
    links: dict = {}
    if sub.get("homepage_url"):
        links["homepage"] = sub["homepage_url"]
    if sub.get("forum_url"):
        links["forum"] = sub["forum_url"]
    notes_parts = [
        "Drafted by catalog_admit_submission.py from a Submit-for-review payload.",
        "Fill components (DESIGNATED/LABEL), category, phase, and authors before merge.",
        "Link-only: archives stay on the publisher host.",
    ]
    if sub.get("notes"):
        notes_parts.append(f"Submitter notes: {sub['notes']}")
    if sub.get("github_issue_url"):
        notes_parts.append(f"Review issue: {sub['github_issue_url']}")
    return {
        "schema_version": 1,
        "id": mod_id,
        "name": mod_id.replace("_", " ").title(),
        "publisher_id": publisher_id,
        "authors": [sub["publisher"]],
        "primary_category": "rules_tweaks",
        "tags": ["catalog_review_draft"],
        "summary": f"Pending human review admission for {mod_id}.",
        "version": source.get("release_tag") or "unknown",
        "supported_games": games,
        "supported_platforms": ["windows", "linux", "macos"],
        "languages": [{"code": "en", "weidu_index": 0, "label": "English"}],
        "links": links,
        "sources": [source],
        "label_type": "designated_only",
        "default_phase": "11_rules_tweaks",
        "default_order_weight": 50,
        "components": [],
        "review_status": "catalog_reviewed",
        "tested_eet_version": "v15.0",
        "notes": " ".join(notes_parts),
    }


def publisher_exists(publisher_id: str) -> bool:
    path = CATALOG / "publishers" / f"{publisher_id}.json"
    if path.is_file():
        return True
    # Some trees keep publishers as a single file or folder variants.
    for p in (CATALOG / "publishers").glob("*.json") if (CATALOG / "publishers").is_dir() else []:
        try:
            data = json.loads(p.read_text(encoding="utf-8"))
        except json.JSONDecodeError:
            continue
        if data.get("id") == publisher_id:
            return True
    return (CATALOG / "mods" / publisher_id).is_dir()


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__)
    src = ap.add_mutually_exclusive_group(required=True)
    src.add_argument("--issue", type=int, help="GitHub issue number on InfinityInstaller")
    src.add_argument("--from-json", type=Path, help="Submission JSON file or - for stdin")
    ap.add_argument("--mod-id", help="Catalog mod id (slug)")
    ap.add_argument("--publisher-id", help="Catalog publisher_id folder")
    ap.add_argument(
        "--write",
        action="store_true",
        help="Write draft under catalog/review-queue/drafts/ (never skips SHA)",
    )
    ap.add_argument(
        "--admit",
        action="store_true",
        help="Also write catalog/mods/<publisher>/<id>.json (still requires SHA; components may be empty)",
    )
    args = ap.parse_args()

    raw = load_from_issue(args.issue) if args.issue is not None else load_from_json(args.from_json)
    sub = normalize_submission(raw)
    mod_id = guess_mod_id(sub, args.mod_id)
    publisher_id = guess_publisher_id(sub, args.publisher_id)

    url = sub["official_download_url"]
    sha, size = sha256_of_url(url)
    source = build_source(url, sha, size)
    entry = draft_entry(sub, mod_id, publisher_id, source)

    print(json.dumps(entry, indent=2))
    print(
        f"\n# pin ok sha256={sha} size_bytes={size} mod_id={mod_id} publisher_id={publisher_id}",
        flush=True,
    )
    if not entry["components"]:
        print(
            "# NOTE: components[] is empty — parse the official .tp2 before merge.",
            flush=True,
        )
    if not publisher_exists(publisher_id):
        print(
            f"# NOTE: publisher_id `{publisher_id}` has no existing mods folder — "
            "confirm publishers catalog entry.",
            flush=True,
        )

    if args.write or args.admit:
        DRAFTS.mkdir(parents=True, exist_ok=True)
        draft_path = DRAFTS / f"{publisher_id}__{mod_id}.json"
        draft_path.write_text(json.dumps(entry, indent=2) + "\n", encoding="utf-8")
        print(f"wrote draft {draft_path}", flush=True)

    if args.admit:
        if not entry["sources"] or not entry["sources"][0].get("sha256"):
            die("refusing --admit without SHA-256")
        out_dir = CATALOG / "mods" / publisher_id
        out_dir.mkdir(parents=True, exist_ok=True)
        out_path = out_dir / f"{mod_id}.json"
        if out_path.exists():
            die(f"refusing to overwrite existing catalog entry {out_path}")
        out_path.write_text(json.dumps(entry, indent=2) + "\n", encoding="utf-8")
        print(f"wrote catalog stub {out_path}", flush=True)
        print(
            "Next: fill components/category/phase, run catalog-validator, open PR, "
            "close the review issue.",
            flush=True,
        )


if __name__ == "__main__":
    main()
