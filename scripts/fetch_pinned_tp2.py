#!/usr/bin/env python3
"""Fetch only the .tp2 files of each catalog mod's pinned archive.

Output layout (input for `catalog-validator tp2-ids`):

    <out>/<catalog mod id>/<path inside the archive>.tp2

zip / iemod archives are read through HTTP range requests (central directory plus
the tp2 members), so a 240 MB archive costs a few hundred KB. Servers without
range support fall back to a full download when the pinned size is at most
--max-full-mb, and that download is checked against the pinned SHA-256. tar.gz
archives are always downloaded in full under the same limit. Other archive types
(sfx_exe, 7z) are listed as skipped.

Usage:
  python3 scripts/fetch_pinned_tp2.py --out /tmp/tp2 [--mods ui_ex,c4monk] [--jobs 8]
  cargo run -p catalog-validator -- tp2-ids --tp2-dir /tmp/tp2 --report catalog/TP2-COMPONENT-MISMATCH.md
"""

from __future__ import annotations

import argparse
import concurrent.futures
import hashlib
import io
import json
import sys
import tarfile
import urllib.request
import zipfile
from pathlib import Path

USER_AGENT = "infinity-installer-tp2-fetch/1"
ZIP_TYPES = {"zip", "iemod"}
TAR_TYPES = {"tar_gz"}


class HttpRangeFile(io.RawIOBase):
    """Read-only seekable file over HTTP range requests."""

    def __init__(self, url: str, timeout: int = 60):
        self.url = url
        self.timeout = timeout
        self.pos = 0
        self.size = self._probe()

    def _open(self, headers: dict[str, str]):
        req = urllib.request.Request(self.url, headers={"User-Agent": USER_AGENT, **headers})
        return urllib.request.urlopen(req, timeout=self.timeout)

    def _probe(self) -> int:
        with self._open({"Range": "bytes=0-0"}) as resp:
            if resp.status != 206:
                raise OSError("server ignored the Range header")
            total = resp.headers.get("Content-Range", "").rsplit("/", 1)[-1]
            if not total.isdigit():
                raise OSError("no total size in Content-Range")
            return int(total)

    def seekable(self) -> bool:
        return True

    def readable(self) -> bool:
        return True

    def tell(self) -> int:
        return self.pos

    def seek(self, offset: int, whence: int = 0) -> int:
        if whence == 0:
            self.pos = offset
        elif whence == 1:
            self.pos += offset
        else:
            self.pos = self.size + offset
        self.pos = max(0, min(self.pos, self.size))
        return self.pos

    def read(self, n: int = -1) -> bytes:
        if n is None or n < 0:
            n = self.size - self.pos
        n = min(n, self.size - self.pos)
        if n <= 0:
            return b""
        with self._open({"Range": f"bytes={self.pos}-{self.pos + n - 1}"}) as resp:
            data = resp.read()
        self.pos += len(data)
        return data

    def readinto(self, buf) -> int:
        data = self.read(len(buf))
        buf[: len(data)] = data
        return len(data)


def is_tp2(name: str) -> bool:
    return name.lower().endswith(".tp2")


def safe_dest(root: Path, member: str) -> Path | None:
    parts = [p for p in member.replace("\\", "/").split("/") if p not in ("", ".")]
    if not parts or ".." in parts:
        return None
    return root.joinpath(*parts)


def extract_zip_tp2(zf: zipfile.ZipFile, dest: Path) -> int:
    count = 0
    for info in zf.infolist():
        if info.is_dir() or not is_tp2(info.filename):
            continue
        target = safe_dest(dest, info.filename)
        if target is None:
            continue
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(zf.read(info))
        count += 1
    return count


def download_full(url: str, expected_sha: str | None, limit_bytes: int) -> bytes:
    req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    with urllib.request.urlopen(req, timeout=120) as resp:
        data = resp.read(limit_bytes + 1)
    if len(data) > limit_bytes:
        raise OSError(f"larger than {limit_bytes // (1024 * 1024)} MB")
    if expected_sha and hashlib.sha256(data).hexdigest() != expected_sha.lower():
        raise OSError("SHA-256 does not match the catalog pin")
    return data


def pick_source(mod: dict) -> dict | None:
    for src in mod.get("sources", []):
        platforms = src.get("platform_filter")
        if platforms and "linux" not in platforms and "windows" not in platforms:
            continue
        return src
    return None


def fetch_mod(mod: dict, out: Path, max_full: int) -> tuple[str, str, str]:
    mod_id = mod["id"]
    src = pick_source(mod)
    if src is None:
        return mod_id, "skipped", "no linux/windows source"
    kind = src.get("archive_type")
    url = src.get("url", "")
    size = int(src.get("size_bytes") or 0)
    dest = out / mod_id
    try:
        if kind in ZIP_TYPES:
            try:
                zf = zipfile.ZipFile(HttpRangeFile(url))
                n = extract_zip_tp2(zf, dest)
                return mod_id, "ok", f"{n} tp2 via range requests"
            except (OSError, zipfile.BadZipFile) as e:
                if size and size > max_full:
                    return mod_id, "skipped", f"no range support and {size // (1024 * 1024)} MB: {e}"
            data = download_full(url, src.get("sha256"), max_full)
            n = extract_zip_tp2(zipfile.ZipFile(io.BytesIO(data)), dest)
            return mod_id, "ok", f"{n} tp2 via full download"
        if kind in TAR_TYPES:
            if size and size > max_full:
                return mod_id, "skipped", f"tar archive of {size // (1024 * 1024)} MB"
            data = download_full(url, src.get("sha256"), max_full)
            n = 0
            with tarfile.open(fileobj=io.BytesIO(data), mode="r:*") as tf:
                for m in tf.getmembers():
                    if not m.isfile() or not is_tp2(m.name):
                        continue
                    target = safe_dest(dest, m.name)
                    if target is None:
                        continue
                    target.parent.mkdir(parents=True, exist_ok=True)
                    f = tf.extractfile(m)
                    if f is not None:
                        target.write_bytes(f.read())
                        n += 1
            return mod_id, "ok", f"{n} tp2 via full download"
        return mod_id, "skipped", f"archive type {kind}"
    except Exception as e:  # noqa: BLE001 - report every failure per mod
        return mod_id, "error", str(e)


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawTextHelpFormatter)
    ap.add_argument("--catalog", default="catalog/mods", type=Path)
    ap.add_argument("--out", required=True, type=Path)
    ap.add_argument("--mods", help="comma separated catalog ids (default: all)")
    ap.add_argument("--jobs", type=int, default=8)
    ap.add_argument("--max-full-mb", type=int, default=60)
    args = ap.parse_args()

    wanted = set(args.mods.split(",")) if args.mods else None
    mods = []
    for path in sorted(args.catalog.glob("*/*.json")):
        data = json.loads(path.read_text(encoding="utf-8"))
        if wanted is None or data["id"] in wanted:
            mods.append(data)
    args.out.mkdir(parents=True, exist_ok=True)

    results = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=args.jobs) as pool:
        futures = [pool.submit(fetch_mod, m, args.out, args.max_full_mb * 1024 * 1024) for m in mods]
        for fut in concurrent.futures.as_completed(futures):
            mod_id, status, note = fut.result()
            results.append((mod_id, status, note))
            print(f"{status:7} {mod_id}: {note}", file=sys.stderr)

    ok = sum(1 for _, s, _ in results if s == "ok")
    print(f"{ok}/{len(results)} mods fetched into {args.out}", file=sys.stderr)
    (args.out / "_fetch-results.json").write_text(
        json.dumps(sorted(results), indent=1), encoding="utf-8"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
