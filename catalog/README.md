# Infinity Installer catalog

Public catalog for GitHub user **nimrodyanai**. Metadata in this tree is MIT-licensed. Linked mods are not.

Rules:

1. Link-only. Never commit or mirror `.iemod` / `.zip` / `.exe` mod archives.
2. Official publisher URLs only (G3, SHS, PPG, Artisan, Weasel, author GitHub). EE Mod Setup is not a source.
3. SHA-256 pins on every `github_release` / `direct_url` source. `manual_browser` sources may wait for a hash until a maintainer records the official file. MediaFire makes a new download link on every visit: pin the file page (`https://www.mediafire.com/file/<key>/<name>/file`) as a `direct_url` and the installer reads the link from it.
4. Only `review_status: catalog_reviewed` entries under `mods/` are installable.
5. EET is pinned to the latest reviewed release (currently v15.0). Updating EET is a catalog review, not an automatic app update.
6. Prepare-patches under `prepare-patches/` are reviewed, attributed remediations applied during stage/prepare. They must name a catalog `mod_id`, a reason, and attribution — never silent unmarked author-tree edits.
7. `weapprof_2da` marks mods that edit `WEAPPROF.2DA`. `append_fixed_width_column` mods (old-style kits that append a hard-coded 54 values) are always ordered before `append_rows` mods (`combat_skill_proficiencies`, which adds 3 rows). The resolver and `catalog-validator` both enforce this; do not add a mod to the row group without checking the kit group first.
8. `supported_games` lists only games the mod's own readme or tp2 supports. The app offers mods tagged `BGEE`/`SOD` for a BG:EE copy and `EET` for a BG2:EE copy. Mods for Icewind Dale: Enhanced Edition (`IWDEE`) stay in the catalog but are not offered. Mods that only work on the original, pre-Enhanced Edition engines do not belong in the catalog: pin an Enhanced Edition version, or leave the mod out.
9. Install order is `default_phase`, then `default_order_weight`, then mod id, adjusted by the enforced `order` and `requires` rules in `rules/compatibility.json`. When adding a mod, give it a real phase and weight instead of `05_quests_encounters` / 50, and add an enforced rule for every order statement in its own `<mod>.ini` (`source: mod_ini`) or readme (`source: catalog`). Cross-check the placement against the [EET Compatibility List](https://github.com/K4thos/EET-Compatibility-List) and the Big World Setup order ([original](https://github.com/BiGWorldSetup/BiGWorldSetup), [maintained fork](https://github.com/Selphira/BigWorldSetupFR)).
10. On EET only a few mods may follow `eet_end`; `full_eet_order_...` tests in `bgmm-core` keep the list. `generalized_biffing` is always last.
