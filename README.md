# Infinity Installer

A portable, catalog-reviewed mod downloader, compatibility/order resolver, and WeiDU installer for *Baldur's Gate: Enhanced Edition*, *Siege of Dragonspear*, *Baldur's Gate II: Enhanced Edition*, and *Enhanced Edition Trilogy* (EET).

This repository is owned by [`nimrodyanai`](https://github.com/nimrodyanai).

## License

Infinity Installer **code and catalog metadata** are [MIT](LICENSE). That does **not** relicense third-party mods, WeiDU, archives, or other upstream work. Mod archives remain under their authors' licenses and stay on official publisher hosts (G3, SHS, PPG, Artisan, Weasel, GitHub). This project never re-hosts those files and does not use EE Mod Setup as a source.

## Catalog policy

- **Installable mods:** catalog-reviewed entries only (`catalog/mods/**`).
- **Missing mods:** [Submit for review](catalog/review-queue/README.md) — local queue + GitHub Issue for maintainers; not an install path.
- **Integrity:** SHA-256 only (never SHA-1) for archive pins.
- **EET:** Version 1 includes EET. The catalog pins the latest **reviewed** EET (`v15.0`) by SHA-256. The app will not auto-pull a newer EET.
- **Clone-first:** originals (Steam/GOG/custom) are never written; the app copies into a user-chosen destination.

## Layout

| Path | Role |
| --- | --- |
| `schema/` | JSON Schema for mods, publishers, phases, rules, tools, review queue |
| `catalog/mods/` | One JSON file per reviewed mod |
| `catalog/phases.json` | 12-phase install-order buckets |
| `catalog/rules/` | Requires / conflicts / order DAG |
| `catalog/review-queue/` | Maintainer triage notes (`installable: false`); live intake is GitHub Issues |
| `catalog/dist/catalog.v1.json` | Compiled offline catalog bundle (embedded in the app) |
| `crates/catalog-validator` | Rust CLI: schema + DAG + bundle |
| `crates/bgmm-core` | Portable paths, clone-first engine, catalog browse, WeiDU helpers, `bgmm-cli` |
| `apps/bgmm` | Milestone 1 Tauri v2 + React portable GUI |
| `scripts/generate_seed_catalog.py` | Regenerates seed JSON from official GitHub release pins |
| `scripts/expand_catalog_batch.py` | Pins SHA-256 and DESIGNATED/LABEL trees for publisher batches |
| `scripts/catalog_admit_submission.py` | From review issue/JSON → SHA-256 pin + catalog draft (never omits hash) |

## Validate catalog

```bash
cargo run -p catalog-validator -- validate \
  --catalog catalog \
  --schema schema \
  --report catalog/VALIDATION.md \
  --bundle catalog/dist/catalog.v1.json
```

Import Big World Setup `Connections` as **unverified** candidates (do not import BWS archives):

```bash
cargo run -p catalog-validator -- import-bws --file /path/to/Game.ini
```

## Portable app (Milestone 1)

```bash
# core tests + headless CLI
cargo test -p bgmm-core
cargo run -p bgmm-core --bin bgmm-cli -- --help

# GUI
cd apps/bgmm
npm install
npm run tauri dev
```

On first run the app creates `bgmm-data/` next to the executable (`config/`, `logs/`, `downloads/`, `staging/`, `tools/`, `review-queue/`, `catalog/`).

See [`apps/bgmm/README.md`](apps/bgmm/README.md) for the local smoke script and real-machine test notes.
