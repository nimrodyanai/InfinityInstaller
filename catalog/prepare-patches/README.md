# Prepare patches

Reviewed, attributed remediations applied during mod **stage/prepare** (never silent unmarked author-tree edits).

Each `*.json` file is compiled into `catalog/dist/catalog.v1.json` as `prepare_patches`.

Required fields: `id`, `mod_id`, `reason`, `attribution`, `operations`.
Optional: `versions` (default `any`), `source_url`, `applies_when`.

Operations: `insert` (regex `anchor`) and `replace` (regex `pattern` → `with`).
