# Infinity Installer

A portable, catalog-reviewed mod downloader, compatibility/order resolver, and WeiDU installer for *Baldur's Gate: Enhanced Edition*, *Siege of Dragonspear*, *Baldur's Gate II: Enhanced Edition*, and *Enhanced Edition Trilogy* (EET).

This repository is owned by [`nimrodyanai`](https://github.com/nimrodyanai). Milestone 0 ships the **link-only catalog**, JSON Schema, and a Rust CLI validator. The Tauri GUI is not part of this milestone.

## License

Infinity Installer **code and catalog metadata** are [MIT](LICENSE). That does **not** relicense anyone else's mods. Mod archives stay on official publisher hosts (G3, SHS, PPG, Artisan, Weasel, GitHub). This project never re-hosts those files and does not use EE Mod Setup as a source.

## Catalog policy

- **Installable mods:** catalog-reviewed entries only (`catalog/mods/**`).
- **Missing mods:** [Submit for review](catalog/review-queue/README.md) — a maintainer queue, not an install path.
- **Integrity:** SHA-256 only (never SHA-1) for archive pins.
- **EET:** Version 1 includes EET. The catalog pins the latest **reviewed** EET (`v15.0`) by SHA-256. The app will not auto-pull a newer EET.

## Layout

| Path | Role |
| --- | --- |
| `schema/` | JSON Schema for mods, publishers, phases, rules, tools, review queue |
| `catalog/mods/` | One JSON file per reviewed mod |
| `catalog/phases.json` | 12-phase install-order buckets |
| `catalog/rules/` | Requires / conflicts / order DAG |
| `catalog/review-queue/` | Submit-for-review submissions (`installable: false`) |
| `crates/catalog-validator` | Rust CLI: schema + DAG + bundle |
| `scripts/generate_seed_catalog.py` | Regenerates seed JSON from official GitHub release pins |
| `scripts/expand_catalog_batch.py` | Pins SHA-256 and DESIGNATED/LABEL trees for the G3/SHS/PPG/Artisan/Weasel batch |

## Validate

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
