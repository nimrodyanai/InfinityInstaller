# Infinity Installer (GUI)

Portable Tauri v2 + React shell for clone-first BG:EE / BG2:EE / EET installs.
(Internal package/binary ids may still say `bg-mod-manager` / `bgmm`.)

See the [root README](../../README.md) for the first-run **Games & copies** workflow (originals → Active copies → Catalog → Install).

## Layout

- Single app binary (`bg-mod-manager`) + sibling `bgmm-data/` created on first run
- Never writes into original Steam/GOG (or custom) game folders
- Empty original paths auto-fill from default Steam/GOG folders when those installs exist; **Browse…** overrides
- Catalog-reviewed mods only; Submit-for-review writes a local queue and opens a prefilled GitHub Issue form (not an install path; the user submits)
- **Active copies** (BGEE/BG2EE clone paths) auto-scan `WeiDU.log` — no separate “open profile” flow; Catalog filters by Active copy

## Develop

```bash
# from repo root
cargo test -p bgmm-core
cargo run -p bgmm-core --bin bgmm-cli -- catalog --publisher g3 --limit 10

cd apps/bgmm
npm install
npm run tauri dev
```

## Release binary (embeds UI — do not use bare `cargo build` alone)

```bash
cd apps/bgmm
npm run build
# Prefer the Tauri CLI (sets production mode correctly):
npx tauri build --no-bundle
# Or: cargo build --release -p bg-mod-manager
# (requires the default `custom-protocol` feature so the WebView loads
# dist/ instead of http://localhost:1420)
```

Open only:

`target/release/bg-mod-manager.exe`

(from the repo root). Window title: **Infinity Installer**.

## Headless smoke (no GUI)

```bash
# fake game folders for CI / agents without real installs
ROOT=/tmp/bgmm-smoke
mkdir -p "$ROOT/app" "$ROOT/orig-bgee/lang/en_US" "$ROOT/orig-bg2/lang/en_US" \
  "$ROOT/copy-bgee" "$ROOT/copy-bg2"
printf 'k' > "$ROOT/orig-bgee/chitin.key"; printf 'e' > "$ROOT/orig-bgee/engine.lua"; printf 't' > "$ROOT/orig-bgee/lang/en_US/dialog.tlk"
printf 'k' > "$ROOT/orig-bg2/chitin.key"; printf 'e' > "$ROOT/orig-bg2/engine.lua"; printf 't' > "$ROOT/orig-bg2/lang/en_US/dialog.tlk"

cargo run -p bgmm-core --bin bgmm-cli -- --root "$ROOT/app" clone \
  --bgee-original "$ROOT/orig-bgee" --bg2ee-original "$ROOT/orig-bg2" \
  --bgee-clone "$ROOT/copy-bgee" --bg2ee-clone "$ROOT/copy-bg2"

cargo run -p bgmm-core --bin bgmm-cli -- --root "$ROOT/app" weidu-smoke \
  --clone-game-dir "$ROOT/copy-bg2" \
  --bgee-original "$ROOT/orig-bgee" \
  --bg2ee-original "$ROOT/orig-bg2" \
  --mods dlcmerger,eefixpack,eet

# simulate installed components on the destination, then scan + plan changes (no wipe)
printf '%s\n' '// Log' '~DLCMERGER/DLCMERGER.TP2~ #0 #0 // DLC Merger' \
  '~EEFIXPACK/EEFIXPACK.TP2~ #0 #0 // EE Fixpack' > "$ROOT/copy-bg2/weidu.log"
cargo run -p bgmm-core --bin bgmm-cli -- --root "$ROOT/app" scan-dest \
  --bgee-original "$ROOT/orig-bgee" --bg2ee-original "$ROOT/orig-bg2" \
  --bgee-clone "$ROOT/copy-bgee" --bg2ee-clone "$ROOT/copy-bg2"
cargo run -p bgmm-core --bin bgmm-cli -- --root "$ROOT/app" plan-changes \
  --clone-game-dir "$ROOT/copy-bg2" --game BG2EE \
  --bgee-original "$ROOT/orig-bgee" --bg2ee-original "$ROOT/orig-bg2" \
  --uninstall-mods eefixpack --add-mods eet
```

## Real-machine testing still needed (Nimrod-PC)

- Browse custom BGEE + BG2EE **original** folders (not Steam defaults)
- Pick BGEE/BG2EE **copy destination** folders; confirm WeiDU.log auto-loads when the copy already has mods
- Full multi-GB clone timing / free-space behavior on NTFS
- Launching BGEE/BG2EE from the cloned folders
- Live WeiDU after placing pinned `weidu` under `bgmm-data/tools/weidu/` and extracting smoke-set archives into the clone
- Uninstall a component and add a catalog mod on an existing copy without wipe; originals untouched
- SoD `sod-dlc.zip` + DLC Merger auto-merge onto BG:EE before EET (live zip-only tree)
- EET two-folder orchestrator end-to-end with reviewed `v15.0` pin
