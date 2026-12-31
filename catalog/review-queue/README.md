# Submit new mod for review

This directory is a **maintainer queue**, not an install path.

## User path (app / CLI)

1. Fill **Submit new mod for review** (or `bgmm-cli submit-review`).
2. The app **always** appends to the portable local file:
   `<app-root>/bgmm-data/review-queue/submissions.json` (`installable: false`).
3. It then opens a **prefilled GitHub new-issue form** on `nimrodyanai/InfinityInstaller` (title and body already filled). The user submits the issue. A pasteable draft is also saved under `bgmm-data/reports/`.

Payload fields:

- official download URL
- optional homepage and forum URLs
- publisher
- target game (`BGEE`, `BG2EE`, or `EET`)
- notes

A submission never becomes installable until a reviewer verifies the official source, reads the `.tp2`, pins **SHA-256**, and admits a catalog entry under `catalog/mods/`.

`installable` in `submissions.json` is always `false`.

## Maintainer path (review → SHA pin → catalog PR)

Prefer maximum automation; **never** omit or weaken SHA-256 pins. Refuse untagged GitHub and WAF/forum-only hosts until a durable pin exists.

```bash
# From a catalog-review issue:
python3 scripts/catalog_admit_submission.py --issue <N>

# Or from the JSON payload in the issue / local queue:
python3 scripts/catalog_admit_submission.py --from-json submission.json \
  --mod-id my_mod --publisher-id indie_github --write
```

The script downloads the official URL, records SHA-256 + size, drafts a mod JSON stub, and refuses to write sources without a hash. Fill components / categories, run the catalog validator, then open a PR.

In-repo `catalog/review-queue/submissions.json` remains optional triage storage for CI; the live intake channel is GitHub Issues opened by the app.
