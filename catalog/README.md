# Infinity Installer catalog

Public catalog for GitHub user **nimrodyanai**. Metadata in this tree is MIT-licensed. Linked mods are not.

Rules:

1. Link-only. Never commit or mirror `.iemod` / `.zip` / `.exe` mod archives.
2. Official publisher URLs only (G3, SHS, PPG, Artisan, Weasel, author GitHub). EE Mod Setup is not a source.
3. SHA-256 pins on every `github_release` / `direct_url` source. `manual_browser` sources may wait for a hash until a maintainer records the official file.
4. Only `review_status: catalog_reviewed` entries under `mods/` are installable.
5. EET is pinned to the latest reviewed release (currently v15.0). Updating EET is a catalog review, not an automatic app update.
6. Prepare-patches under `prepare-patches/` are reviewed, attributed remediations applied during stage/prepare. They must name a catalog `mod_id`, a reason, and attribution — never silent unmarked author-tree edits.
