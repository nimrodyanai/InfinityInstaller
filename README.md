# Infinity Installer

A portable, catalog-reviewed mod downloader, compatibility/order resolver, and WeiDU installer for *Baldur's Gate: Enhanced Edition*, *Siege of Dragonspear*, *Baldur's Gate II: Enhanced Edition*, and *Enhanced Edition Trilogy* (EET).

This repository is owned by [`nimrodyanai`](https://github.com/nimrodyanai).

## How it works (first run)

Infinity Installer never writes into your Steam/GOG (or other) originals. You point it at clean installs, create **Active copies**, then install catalog-reviewed mods into those copies. Catalog visibility follows the **Active copy** (BG:EE vs BG2:EE) — there is no separate “set up my game” wizard.

1. **Original game folders** — On the **Games & copies** tab, set **BG:EE original** and **BG2:EE original** to the folders where Steam/GOG installed the games. Empty originals are auto-filled from default Steam/GOG paths when those installs exist on disk; use **Browse…** or **Find Steam / GOG installs** to change them. SoD is modeled on the BG:EE tree (DLC zip or merged movie), not as a separate original path.
2. **Active copy locations** — Set **BG:EE copy** and **BG2:EE copy** to parent folders, empty folders, or existing copies where modded games should live.
3. **Create or refresh each copy** — Press **Create copy** next to each copy (or **Preview copy** first). **Next** stays locked until both copies exist as real EE game folders. Once a copy exists its button becomes **Refresh copy**: it asks once, then replaces only that game's copy from the original (mods installed on it are lost). **Keep downloaded mods** (default on) leaves the mods already downloaded into that copy, so a fresh installation can reuse them.
4. **Active copy + optional Mod download library** — Choose which copy is active (BG:EE or BG2:EE). Optionally set a shared **Download library** for mod archives; otherwise downloads go under `mods-download/` inside the Active copy. Every archive is SHA-256 verified.
5. **Catalog** — Pick mods for the Active copy. Checked = keep/install; unchecked installed mods can be removed. Conflict/require tips and presets help resolve the selection. **Exclude mods that require user input** (default off) removes mods that ask questions during installation from the list and the selection; installed ones stay.
6. **Install** — **Preview install** or **Install**. The run downloads in install order (then extracts), shows a live per-mod progress dashboard (including circular prepare/install queue behavior), runs WeiDU, and after a successful install rewrites one Active-copy snapshot. Downloads do not take snapshots. **Force Default Selections** (default on) passes `--force-install-list`: skip deprecated components, honor `install_by_default`, pick one option per exclusive (`at_most_one` / `exactly_one`) group (prefer `install_by_default`, else first live catalog option), and install remaining independent components. When a mod asks a question, the install pauses in a prompt window until you answer. Uncheck **Force Default Selections** to choose every component yourself in **Logs**. Mid-run **Abort** stops further downloads/queue work; on failure you get **Abort installation**, **Skip mod**, **Try again**, **Report** (GitHub), and **Restore snapshot** when available. **Skip errored mods.** (under Force Default Selections) skips those mod failures automatically and continues.
7. **Logs / Submit new mod for review** — **Logs** shows the current run’s app log and WeiDU output in install order, including earlier mods. **Skip errored mods.** on the Install tab auto-skips a failed mod and continues; unchecked keeps the failure dialog. Missing mods go through **Submit new mod for review** (local queue + GitHub Issue) — that is not an install path.

## What you get

- **Clone-first** — originals stay read-only; all installs/uninstalls target Active copies.
- **Catalog-reviewed mods only** — SHA-256 pins. PE/SFX, NSIS, and similar author `.exe` archives are opened as data with the catalog-pinned 7-Zip unpacker; the downloaded `.exe` is never executed.
- **EET / dual-tree** — EET uses the BG2:EE Active copy and feeds the BG:EE(+SoD) path; SoD zip-only trees can auto-run DLC Merger before EET when needed.
- **Download-before-install** — archives are fetched and verified before WeiDU, in resolve install order.
- **Failure handling** — Abort / Skip / Try again / Report to GitHub, plus Active-copy snapshots (never originals).
- **Night mode** — theme toggle in the header (default on).
- **Portable data** — `bgmm-data/` next to the executable (`config/`, `logs/`, downloads/tools caches, review queue, catalog cache).

## License

Infinity Installer **code and catalog metadata** are [MIT](LICENSE). That does **not** relicense third-party mods, WeiDU, archives, or other upstream work. Mod archives remain under their authors' licenses and stay on official publisher hosts (G3, SHS, PPG, Artisan, Weasel, GitHub). This project never re-hosts those files and does not use EE Mod Setup as a source.

## Catalog policy

- **Installable mods:** catalog-reviewed entries only (`catalog/mods/**`).
- **Missing mods:** [Submit new mod for review](catalog/review-queue/README.md) — local queue + GitHub Issue for maintainers; not an install path.
- **Integrity:** SHA-256 only (never SHA-1) for archive pins.
- **EET:** The catalog pins the latest **reviewed** EET by SHA-256. The app will not auto-pull a newer EET.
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
| `apps/bgmm` | Tauri v2 + React portable GUI |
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

## Portable app

```bash
# core tests + headless CLI
cargo test -p bgmm-core
cargo run -p bgmm-core --bin bgmm-cli -- --help

# GUI
cd apps/bgmm
npm install
npm run tauri dev
```

Steam/GOG detection (optional):

```bash
cargo run -p bgmm-core --bin bgmm-cli -- detect
```

On first run the app creates `bgmm-data/` next to the executable (`config/`, `logs/`, `downloads/`, `staging/`, `tools/`, `review-queue/`, `catalog/`).

See [`apps/bgmm/README.md`](apps/bgmm/README.md) for the local smoke script and real-machine test notes.
