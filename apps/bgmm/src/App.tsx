import { useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";

type TabId = "paths" | "catalog" | "review" | "install" | "logs";

interface AppInfo {
  data_dir: string;
  root: string;
  catalog_mod_count: number;
  catalog_owner?: string;
  policy: string;
}

interface SourcePaths {
  bgee_original?: string | null;
  bg2ee_original?: string | null;
  bgee_clone?: string | null;
  bg2ee_clone?: string | null;
}

interface AppConfig {
  schema_version: number;
  sources: SourcePaths;
  target_game: string;
  selected_mod_ids: string[];
  active_clone_game?: string | null;
}

interface GameValidation {
  path: string;
  game: string;
  ok: boolean;
  has_chitin_key: boolean;
  has_engine_lua: boolean;
  has_dialog_tlk: boolean;
  has_sod_dlc: boolean;
  looks_modded: boolean;
  messages: string[];
}

interface DetectedInstall {
  game: string;
  path: string;
  source: string;
}

interface ModSummary {
  id: string;
  name: string;
  publisher_id: string;
  primary_category: string;
  version: string;
  supported_games: string[];
  summary: string;
  review_status?: string;
}

interface Facets {
  publishers: [string, string][];
  categories: [string, string][];
  smoke_set: ModSummary[];
}

interface CloneResult {
  bgee_clone?: string;
  bg2ee_clone?: string;
  files_copied: number;
  bytes_copied: number;
  elapsed_ms: number;
  dry_run: boolean;
  notes: string[];
}

interface InstalledComponent {
  mod_id: string;
  tp2_path: string;
  language_index: number;
  component: number;
  title: string;
  line_index: number;
}

interface CloneScan {
  path: string;
  game: string;
  exists: boolean;
  is_empty_or_missing: boolean;
  weidu_log: {
    path: string;
    components: InstalledComponent[];
    raw_line_count: number;
    notes: string[];
  };
}

interface DestinationScan {
  bgee?: CloneScan | null;
  bg2ee?: CloneScan | null;
}

interface ConflictAction {
  skip_mod_id: string;
  keep_mod_id: string;
  label: string;
}

interface ConflictHit {
  rule_id: string;
  severity: "hard" | "soft";
  left_mod: string;
  right_mod: string;
  reason: string;
  preferred?: string | null;
  actions: ConflictAction[];
}

interface RequireHit {
  rule_id: string;
  subject_mod: string;
  missing_any_of: string[];
  reason: string;
  skip_subject_action: ConflictAction;
}

interface CascadedSkip {
  mod_id: string;
  because_required: string;
  rule_id: string;
  reason: string;
}

interface SelectionAnalysis {
  selected_mod_ids: string[];
  install_order: string[];
  hard_conflicts: ConflictHit[];
  soft_conflicts: ConflictHit[];
  missing_requires: RequireHit[];
  cascaded_skips: CascadedSkip[];
  hard_blocking: boolean;
  can_start_install: boolean;
  cycle?: string[] | null;
  notes: string[];
}

interface ConflictDecision {
  rule_id?: string | null;
  skip_mod_id: string;
}

interface ChangePlan {
  game_dir: string;
  game: string;
  steps: {
    kind: string;
    mod_id: string;
    components: number[];
    command: string;
    notes: string[];
  }[];
  notes: string[];
  analysis?: SelectionAnalysis | null;
  blocked: boolean;
}

interface ReviewSubmission {
  id: string;
  official_download_url: string;
  homepage_url?: string;
  forum_url?: string;
  publisher: string;
  game: string;
  notes?: string;
  status: string;
  submitted_at: string;
}

function App() {
  const [tab, setTab] = useState<TabId>("paths");
  const [info, setInfo] = useState<AppInfo | null>(null);
  const [config, setConfig] = useState<AppConfig | null>(null);
  const [bgeeCheck, setBgeeCheck] = useState<GameValidation | null>(null);
  const [bg2Check, setBg2Check] = useState<GameValidation | null>(null);
  const [detected, setDetected] = useState<DetectedInstall[]>([]);
  const [facets, setFacets] = useState<Facets | null>(null);
  const [mods, setMods] = useState<ModSummary[]>([]);
  const [query, setQuery] = useState("");
  const [publisher, setPublisher] = useState("");
  const [category, setCategory] = useState("");
  const [gameFilter, setGameFilter] = useState("");
  const [status, setStatus] = useState("");
  const [busy, setBusy] = useState(false);
  const [cloneResult, setCloneResult] = useState<CloneResult | null>(null);
  const [destScan, setDestScan] = useState<DestinationScan | null>(null);
  const [uninstallKeys, setUninstallKeys] = useState<Set<string>>(new Set());
  const [changePlan, setChangePlan] = useState<ChangePlan | null>(null);
  const [conflictDecisions, setConflictDecisions] = useState<ConflictDecision[]>(
    [],
  );
  const [analysis, setAnalysis] = useState<SelectionAnalysis | null>(null);
  const [logs, setLogs] = useState("");
  const [queue, setQueue] = useState<ReviewSubmission[]>([]);
  const [reviewForm, setReviewForm] = useState({
    official_download_url: "",
    homepage_url: "",
    forum_url: "",
    publisher: "",
    game: "BG2EE",
    notes: "",
  });

  const selected = useMemo(
    () => new Set(config?.selected_mod_ids ?? []),
    [config],
  );

  const activeGame = config?.active_clone_game ?? "BG2EE";
  const activeScan =
    activeGame === "BGEE" ? destScan?.bgee : destScan?.bg2ee;

  useEffect(() => {
    void bootstrap();
  }, []);

  useEffect(() => {
    if (!config) return;
    void refreshAnalysis(config.selected_mod_ids, conflictDecisions, activeGame);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [config?.selected_mod_ids, conflictDecisions, activeGame]);

  async function refreshAnalysis(
    selectedIds: string[],
    decisions: ConflictDecision[],
    game: string,
  ) {
    if (selectedIds.length === 0) {
      setAnalysis(null);
      return;
    }
    try {
      const next = await invoke<SelectionAnalysis>("analyze_mod_selection", {
        selectedModIds: selectedIds,
        decisions,
        game,
      });
      setAnalysis(next);
      // If requires cascade removed mods, mirror that into the selection checkboxes.
      if (
        config &&
        next.cascaded_skips.length > 0 &&
        (next.selected_mod_ids.length !== selectedIds.length ||
          next.selected_mod_ids.some((id) => !selectedIds.includes(id)))
      ) {
        const same =
          next.selected_mod_ids.length === selectedIds.length &&
          next.selected_mod_ids.every((id) => selectedIds.includes(id));
        if (!same) {
          await persistConfig({
            ...config,
            selected_mod_ids: next.selected_mod_ids,
          });
        }
      }
    } catch (e) {
      setStatus(String(e));
    }
  }

  async function bootstrap() {
    try {
      const [appInfo, cfg, fac, scan] = await Promise.all([
        invoke<AppInfo>("get_app_info"),
        invoke<AppConfig>("get_config"),
        invoke<Facets>("catalog_facets"),
        invoke<DestinationScan>("scan_clone_destinations"),
      ]);
      setInfo(appInfo);
      setConfig(cfg);
      setFacets(fac);
      setDestScan(scan);
      await refreshCatalog("", "", "", "");
      await refreshLogs();
      await refreshQueue();
    } catch (e) {
      setStatus(String(e));
    }
  }

  async function refreshCatalog(
    q: string,
    pub: string,
    cat: string,
    game: string,
  ) {
    const rows = await invoke<ModSummary[]>("list_catalog", {
      query: q || null,
      publisherId: pub || null,
      categoryId: cat || null,
      game: game || null,
    });
    setMods(rows);
  }

  async function refreshLogs() {
    const text = await invoke<string>("read_logs", { maxLines: 160 });
    setLogs(text);
  }

  async function refreshQueue() {
    const rows = await invoke<ReviewSubmission[]>("list_review_queue");
    setQueue(rows);
  }

  async function persistConfig(next: AppConfig) {
    const scan = await invoke<DestinationScan>("save_config", { config: next });
    setConfig(next);
    setDestScan(scan);
    setUninstallKeys(new Set());
    setChangePlan(null);
    return scan;
  }

  async function pickFolder(
    field:
      | "bgee_original"
      | "bg2ee_original"
      | "bgee_clone"
      | "bg2ee_clone",
  ) {
    const titles: Record<typeof field, string> = {
      bgee_original: "Select original BG:EE install (read-only source)",
      bg2ee_original: "Select original BG2:EE install (read-only source)",
      bgee_clone: "Select BG:EE copy destination (clone folder)",
      bg2ee_clone: "Select BG2:EE copy destination (clone folder)",
    };
    const selectedPath = await open({
      directory: true,
      multiple: false,
      title: titles[field],
    });
    if (!selectedPath || Array.isArray(selectedPath) || !config) return;
    const next: AppConfig = {
      ...config,
      sources: { ...config.sources, [field]: selectedPath },
      active_clone_game:
        field === "bgee_clone"
          ? "BGEE"
          : field === "bg2ee_clone"
            ? "BG2EE"
            : config.active_clone_game,
    };
    const scan = await persistConfig(next);
    if (field === "bgee_original") {
      const v = await invoke<GameValidation>("validate_game", {
        path: selectedPath,
        game: "BGEE",
      });
      setBgeeCheck(v);
    }
    if (field === "bg2ee_original") {
      const v = await invoke<GameValidation>("validate_game", {
        path: selectedPath,
        game: "BG2EE",
      });
      setBg2Check(v);
    }
    if (field === "bgee_clone" || field === "bg2ee_clone") {
      const side = field === "bgee_clone" ? scan.bgee : scan.bg2ee;
      const count = side?.weidu_log.components.length ?? 0;
      setStatus(
        count
          ? `${field === "bgee_clone" ? "BGEE" : "BG2EE"} destination loaded — ${count} installed component(s) from WeiDU.log.`
          : `${field === "bgee_clone" ? "BGEE" : "BG2EE"} destination set — no installed mods yet (fresh/empty).`,
      );
    }
  }

  async function runDetect() {
    setBusy(true);
    try {
      const rows = await invoke<DetectedInstall[]>("detect_games");
      setDetected(rows);
      setStatus(
        rows.length
          ? `Found ${rows.length} optional auto-detect hit(s). Apply only as original sources — never as clone destinations.`
          : "No Steam/GOG defaults found — browse your custom original folders.",
      );
    } catch (e) {
      setStatus(String(e));
    } finally {
      setBusy(false);
    }
  }

  async function applyDetected(item: DetectedInstall) {
    if (!config) return;
    const field =
      item.game === "BGEE" ? "bgee_original" : ("bg2ee_original" as const);
    const next: AppConfig = {
      ...config,
      sources: { ...config.sources, [field]: item.path },
    };
    await persistConfig(next);
    const v = await invoke<GameValidation>("validate_game", {
      path: item.path,
      game: item.game,
    });
    if (item.game === "BGEE") setBgeeCheck(v);
    else setBg2Check(v);
  }

  async function runClone(dryRun: boolean) {
    if (!config) return;
    setBusy(true);
    setStatus(dryRun ? "Planning clone…" : "Cloning into destinations…");
    try {
      const [result, scan] = await invoke<[CloneResult, DestinationScan]>(
        "clone_profile",
        {
          sources: config.sources,
          cloneBgee: Boolean(
            config.sources.bgee_original && config.sources.bgee_clone,
          ),
          cloneBg2ee: Boolean(
            config.sources.bg2ee_original && config.sources.bg2ee_clone,
          ),
          dryRun,
        },
      );
      setCloneResult(result);
      setDestScan(scan);
      setStatus(
        dryRun
          ? `Dry-run OK (${result.notes.length} notes). Originals were not written.`
          : `Clone finished: ${result.files_copied} files. Destinations re-scanned.`,
      );
      await refreshLogs();
    } catch (e) {
      setStatus(String(e));
    } finally {
      setBusy(false);
    }
  }

  function toggleMod(id: string) {
    if (!config) return;
    const set = new Set(config.selected_mod_ids);
    if (set.has(id)) set.delete(id);
    else set.add(id);
    // Selection change re-evaluates the whole plan (conflicts + requires).
    setConflictDecisions([]);
    setChangePlan(null);
    void persistConfig({ ...config, selected_mod_ids: Array.from(set) });
  }

  async function applySkip(skipModId: string, ruleId?: string | null) {
    if (!config) return;
    setBusy(true);
    try {
      // One-sided resolve: skip this mod (keep the other). Then re-evaluate everything.
      const [, next] = await invoke<[ConflictDecision[], SelectionAnalysis]>(
        "apply_conflict_skip",
        {
          selectedModIds: config.selected_mod_ids,
          priorDecisions: conflictDecisions,
          ruleId: ruleId ?? null,
          skipModId,
          game: activeGame,
        },
      );
      setAnalysis(next);
      setConflictDecisions([]);
      setChangePlan(null);
      await persistConfig({
        ...config,
        selected_mod_ids: next.selected_mod_ids,
      });
      const cascade = next.cascaded_skips.length
        ? ` Cascaded ${next.cascaded_skips.length} dependent skip(s).`
        : "";
      setStatus(
        next.hard_blocking
          ? `Kept opposing mod · skipped ${skipModId}.${cascade} ${next.hard_conflicts.length} hard conflict(s) remain.`
          : `Kept opposing mod · skipped ${skipModId}.${cascade} Install order ready.`,
      );
    } catch (e) {
      setStatus(String(e));
    } finally {
      setBusy(false);
    }
  }

  function componentKey(c: InstalledComponent) {
    return `${c.mod_id}#${c.component}@${c.line_index}`;
  }

  function toggleUninstall(c: InstalledComponent) {
    const key = componentKey(c);
    const next = new Set(uninstallKeys);
    if (next.has(key)) next.delete(key);
    else next.add(key);
    setUninstallKeys(next);
  }

  async function buildChangePlan() {
    if (!config || !activeScan) return;
    setBusy(true);
    try {
      const uninstall = activeScan.weidu_log.components.filter((c) =>
        uninstallKeys.has(componentKey(c)),
      );
      const plan = await invoke<ChangePlan>("plan_clone_changes", {
        game: activeGame,
        uninstall,
        addModIds: config.selected_mod_ids,
        conflictDecisions,
      });
      setChangePlan(plan);
      if (plan.analysis) setAnalysis(plan.analysis);
      setStatus(
        plan.blocked
          ? `Plan blocked: resolve hard conflicts / requires first (${plan.steps.length} uninstall step(s) still listed).`
          : `Change plan ready: ${plan.steps.length} step(s) on ${activeGame} destination. No wipe.`,
      );
    } catch (e) {
      setStatus(String(e));
    } finally {
      setBusy(false);
    }
  }

  async function submitReview() {
    setBusy(true);
    try {
      await invoke("submit_for_review", {
        officialDownloadUrl: reviewForm.official_download_url,
        homepageUrl: reviewForm.homepage_url || null,
        forumUrl: reviewForm.forum_url || null,
        publisher: reviewForm.publisher,
        game: reviewForm.game,
        notes: reviewForm.notes || null,
      });
      setStatus(
        "Queued for maintainer review. This does NOT install the mod.",
      );
      setReviewForm({
        official_download_url: "",
        homepage_url: "",
        forum_url: "",
        publisher: "",
        game: "BG2EE",
        notes: "",
      });
      await refreshQueue();
      await refreshLogs();
    } catch (e) {
      setStatus(String(e));
    } finally {
      setBusy(false);
    }
  }

  async function runWeiduSmoke(dryRun: boolean) {
    if (!config) return;
    const cloneDir =
      (activeGame === "BGEE"
        ? config.sources.bgee_clone
        : config.sources.bg2ee_clone) ||
      config.sources.bg2ee_clone ||
      config.sources.bgee_clone;
    if (!cloneDir) {
      setStatus("Set a BGEE or BG2EE copy destination first.");
      return;
    }
    setBusy(true);
    try {
      await invoke("weidu_smoke", {
        cloneGameDir: cloneDir,
        modIds: config.selected_mod_ids,
        dryRun,
      });
      setStatus(
        dryRun
          ? "WeiDU smoke plan ready (dry-run)."
          : "WeiDU smoke run finished (skipped if tools/tp2 missing).",
      );
      await refreshLogs();
      setTab("logs");
    } catch (e) {
      setStatus(String(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="shell">
      <header className="top">
        <div>
          <p className="eyebrow">Infinity Installer · portable</p>
          <h1>BG Mod Manager</h1>
          <p className="lede">
            Browse original installs (clone sources only), pick BGEE/BG2EE{" "}
            <strong>copy destinations</strong>, and install or change{" "}
            <strong>catalog-reviewed</strong> mods there. Destinations with a
            WeiDU.log load automatically — no separate “open profile” step.
          </p>
        </div>
        <div className="meta">
          <div>{info?.catalog_mod_count ?? "…"} reviewed mods</div>
          <div className="muted">{info?.policy}</div>
          <div className="muted small">data: {info?.data_dir}</div>
        </div>
      </header>

      <nav className="tabs" aria-label="Sections">
        {(
          [
            ["paths", "Games & copies"],
            ["catalog", "Catalog"],
            ["review", "Submit for review"],
            ["install", "Install / WeiDU"],
            ["logs", "Logs"],
          ] as const
        ).map(([id, label]) => (
          <button
            key={id}
            className={tab === id ? "tab active" : "tab"}
            onClick={() => setTab(id)}
            type="button"
          >
            {label}
          </button>
        ))}
      </nav>

      {status && <div className="status">{status}</div>}

      {tab === "paths" && config && (
        <section className="panel">
          <h2>Original install folders</h2>
          <p className="hint">
            Read-only sources for cloning. Optional Steam/GOG auto-detect is a
            helper only — custom paths are first-class.
          </p>

          <PathRow
            label="BG:EE original"
            value={config.sources.bgee_original}
            onBrowse={() => void pickFolder("bgee_original")}
            check={bgeeCheck}
          />
          <PathRow
            label="BG2:EE original"
            value={config.sources.bg2ee_original}
            onBrowse={() => void pickFolder("bg2ee_original")}
            check={bg2Check}
          />

          <h2>Copy destinations</h2>
          <p className="hint">
            Where the app creates or updates modded clones. Selecting a folder
            auto-scans <code>WeiDU.log</code>. Fresh/empty destinations show an
            empty installed list; existing modded copies show uninstall/add.
          </p>
          <PathRow
            label="BG:EE copy"
            value={config.sources.bgee_clone}
            onBrowse={() => void pickFolder("bgee_clone")}
          />
          <PathRow
            label="BG2:EE copy"
            value={config.sources.bg2ee_clone}
            onBrowse={() => void pickFolder("bg2ee_clone")}
          />

          <div className="row">
            <button type="button" disabled={busy} onClick={() => void runDetect()}>
              Optional: auto-detect Steam/GOG originals
            </button>
            <button
              type="button"
              className="secondary"
              disabled={busy}
              onClick={() => void runClone(true)}
            >
              Dry-run clone plan
            </button>
            <button
              type="button"
              className="primary"
              disabled={busy}
              onClick={() => void runClone(false)}
            >
              Create / refresh clones
            </button>
          </div>

          {detected.length > 0 && (
            <div className="detect-list">
              {detected.map((d) => (
                <button
                  key={`${d.game}-${d.path}`}
                  type="button"
                  className="detect-item"
                  onClick={() => void applyDetected(d)}
                >
                  <strong>{d.game}</strong> · {d.source}
                  <span>{d.path}</span>
                </button>
              ))}
            </div>
          )}

          <h3>Installed on destination</h3>
          <label className="field">
            <span>Active copy for uninstall / add</span>
            <select
              value={activeGame}
              onChange={(e) => {
                void persistConfig({
                  ...config,
                  active_clone_game: e.target.value,
                });
              }}
            >
              <option value="BG2EE">BG2:EE copy</option>
              <option value="BGEE">BG:EE copy</option>
            </select>
          </label>

          {!activeScan && (
            <p className="hint">Set the corresponding copy destination above.</p>
          )}
          {activeScan && (
            <>
              <div className="muted small">
                {activeScan.path}
                {activeScan.is_empty_or_missing
                  ? " · fresh/empty"
                  : ` · ${activeScan.weidu_log.components.length} component(s)`}
              </div>
              {activeScan.weidu_log.notes.map((n) => (
                <div key={n} className="hint">
                  {n}
                </div>
              ))}
              {activeScan.weidu_log.components.length === 0 ? (
                <p className="hint">No installed mods yet.</p>
              ) : (
                <div className="mod-list">
                  {activeScan.weidu_log.components.map((c) => (
                    <label key={componentKey(c)} className="mod-row">
                      <input
                        type="checkbox"
                        checked={uninstallKeys.has(componentKey(c))}
                        onChange={() => toggleUninstall(c)}
                      />
                      <div>
                        <div className="mod-title">
                          {c.mod_id} #{c.component}{" "}
                          <span className="pill muted">uninstall?</span>
                        </div>
                        <div className="small">{c.title || c.tp2_path}</div>
                      </div>
                    </label>
                  ))}
                </div>
              )}
              <p className="hint">
                Additions use Catalog selection (
                {config.selected_mod_ids.join(", ") || "none"}).
              </p>
              <div className="row">
                <button
                  type="button"
                  className="primary"
                  disabled={busy}
                  onClick={() => void buildChangePlan()}
                >
                  Plan uninstalls + additions
                </button>
              </div>
              {changePlan && (
                <pre className="code">{JSON.stringify(changePlan, null, 2)}</pre>
              )}
            </>
          )}

          {cloneResult && (
            <pre className="code">{JSON.stringify(cloneResult, null, 2)}</pre>
          )}
        </section>
      )}

      {tab === "catalog" && (
        <section className="panel">
          <h2>Catalog-reviewed mods</h2>
          <p className="hint">
            Install path is reviewed entries only ({info?.catalog_mod_count} in
            bundle). Missing mods go through Submit for review.
          </p>
          <div className="filters">
            <input
              placeholder="Search name / id"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
            />
            <select
              value={publisher}
              onChange={(e) => setPublisher(e.target.value)}
            >
              <option value="">All publishers</option>
              {(facets?.publishers ?? []).map(([id, name]) => (
                <option key={id} value={id}>
                  {name}
                </option>
              ))}
            </select>
            <select
              value={category}
              onChange={(e) => setCategory(e.target.value)}
            >
              <option value="">All types</option>
              {(facets?.categories ?? []).map(([id, name]) => (
                <option key={id} value={id}>
                  {name}
                </option>
              ))}
            </select>
            <select
              value={gameFilter}
              onChange={(e) => setGameFilter(e.target.value)}
            >
              <option value="">All games</option>
              <option value="BGEE">BGEE</option>
              <option value="BG2EE">BG2EE</option>
              <option value="EET">EET</option>
              <option value="SOD">SOD</option>
            </select>
            <button
              type="button"
              onClick={() =>
                void refreshCatalog(query, publisher, category, gameFilter)
              }
            >
              Filter
            </button>
          </div>
          <div className="mod-list">
            {mods.slice(0, 200).map((m) => (
              <label key={m.id} className="mod-row">
                <input
                  type="checkbox"
                  checked={selected.has(m.id)}
                  onChange={() => toggleMod(m.id)}
                />
                <div>
                  <div className="mod-title">
                    {m.name}{" "}
                    <span className="pill">{m.publisher_id}</span>{" "}
                    <span className="pill muted">{m.primary_category}</span>
                  </div>
                  <div className="muted small">
                    {m.id} · {m.version} · {m.supported_games.join(", ")}
                  </div>
                  <div className="small">{m.summary}</div>
                </div>
              </label>
            ))}
          </div>

          <ConflictPanel
            analysis={analysis}
            busy={busy}
            onSkip={(skipId, ruleId) => void applySkip(skipId, ruleId)}
          />
        </section>
      )}

      {tab === "review" && (
        <section className="panel">
          <h2>Submit for review</h2>
          <p className="hint">
            Maintainer queue only — submissions never install until they land in
            the signed catalog under nimrodyanai.
          </p>
          <div className="form-grid">
            <label className="field">
              <span>Official download URL *</span>
              <input
                value={reviewForm.official_download_url}
                onChange={(e) =>
                  setReviewForm({
                    ...reviewForm,
                    official_download_url: e.target.value,
                  })
                }
              />
            </label>
            <label className="field">
              <span>Homepage</span>
              <input
                value={reviewForm.homepage_url}
                onChange={(e) =>
                  setReviewForm({ ...reviewForm, homepage_url: e.target.value })
                }
              />
            </label>
            <label className="field">
              <span>Forum</span>
              <input
                value={reviewForm.forum_url}
                onChange={(e) =>
                  setReviewForm({ ...reviewForm, forum_url: e.target.value })
                }
              />
            </label>
            <label className="field">
              <span>Publisher *</span>
              <input
                value={reviewForm.publisher}
                onChange={(e) =>
                  setReviewForm({ ...reviewForm, publisher: e.target.value })
                }
              />
            </label>
            <label className="field">
              <span>Game *</span>
              <select
                value={reviewForm.game}
                onChange={(e) =>
                  setReviewForm({ ...reviewForm, game: e.target.value })
                }
              >
                <option value="BGEE">BGEE</option>
                <option value="BG2EE">BG2EE</option>
                <option value="EET">EET</option>
              </select>
            </label>
            <label className="field">
              <span>Notes</span>
              <textarea
                rows={3}
                value={reviewForm.notes}
                onChange={(e) =>
                  setReviewForm({ ...reviewForm, notes: e.target.value })
                }
              />
            </label>
          </div>
          <button
            type="button"
            className="primary"
            disabled={busy}
            onClick={() => void submitReview()}
          >
            Queue for review (no install)
          </button>
          <h3>Local queue</h3>
          <pre className="code">{JSON.stringify(queue, null, 2)}</pre>
        </section>
      )}

      {tab === "install" && config && (
        <section className="panel">
          <h2>Install order &amp; WeiDU</h2>
          <p className="hint">
            Order is automatic (phases + DAG). Hard conflicts block until you
            keep one mod (skip the other). Soft conflicts warn only. Requires
            stay enforced — skipping a dependency cascades dependents.
          </p>
          <div className="muted small">
            Active destination: {activeGame} ·{" "}
            {activeScan?.path || "(not set)"}
            <br />
            Selected: {config.selected_mod_ids.join(", ") || "(none)"}
          </div>

          <ConflictPanel
            analysis={analysis}
            busy={busy}
            onSkip={(skipId, ruleId) => void applySkip(skipId, ruleId)}
          />

          <div className="row">
            <button
              type="button"
              className="secondary"
              disabled={busy || Boolean(analysis?.hard_blocking)}
              onClick={() => void runWeiduSmoke(true)}
            >
              Dry-run WeiDU plan
            </button>
            <button
              type="button"
              className="primary"
              disabled={busy || Boolean(analysis?.hard_blocking)}
              onClick={() => void runWeiduSmoke(false)}
            >
              Attempt WeiDU smoke
            </button>
          </div>
          {facets?.smoke_set && (
            <ul>
              {facets.smoke_set.map((m) => (
                <li key={m.id}>
                  {m.name} ({m.id} {m.version})
                </li>
              ))}
            </ul>
          )}
        </section>
      )}

      {tab === "logs" && (
        <section className="panel">
          <div className="row">
            <h2>Logs</h2>
            <button type="button" onClick={() => void refreshLogs()}>
              Refresh
            </button>
          </div>
          <pre className="code log">{logs || "(empty)"}</pre>
        </section>
      )}
    </div>
  );
}

function ConflictPanel({
  analysis,
  busy,
  onSkip,
}: {
  analysis: SelectionAnalysis | null;
  busy: boolean;
  onSkip: (skipModId: string, ruleId?: string | null) => void;
}) {
  if (!analysis) return null;
  const openHard = analysis.hard_conflicts;
  // BWP-style: present one hard conflict at a time (first unresolved).
  const current = openHard[0] ?? null;

  return (
    <div className="conflict-panel">
      <h3>Compatibility</h3>
      {analysis.notes.map((n) => (
        <div key={n} className="hint">
          {n}
        </div>
      ))}

      {analysis.cascaded_skips.length > 0 && (
        <div className="conflict-block cascade">
          <strong>Cascaded skips</strong>
          <ul>
            {analysis.cascaded_skips.map((c) => (
              <li key={`${c.rule_id}-${c.mod_id}`}>
                Skipped <code>{c.mod_id}</code> (needed {c.because_required}):{" "}
                {c.reason}
              </li>
            ))}
          </ul>
        </div>
      )}

      {analysis.missing_requires.map((r) => (
        <div key={r.rule_id} className="conflict-block hard">
          <div className="conflict-title">
            Requires · <code>{r.subject_mod}</code> needs{" "}
            {r.missing_any_of.map((m) => (
              <code key={m}>{m}</code>
            ))}
          </div>
          <p className="small">{r.reason}</p>
          <div className="row">
            <button
              type="button"
              disabled={busy}
              onClick={() => onSkip(r.subject_mod, r.rule_id)}
            >
              {r.skip_subject_action.label}
            </button>
          </div>
        </div>
      ))}

      {current && (
        <div className="conflict-block hard">
          <div className="conflict-title">
            Hard conflict {openHard.length > 1 ? `(1 of ${openHard.length})` : ""}{" "}
            · <code>{current.left_mod}</code> vs{" "}
            <code>{current.right_mod}</code>
          </div>
          <p className="small">{current.reason}</p>
          {current.preferred && (
            <p className="hint">
              Catalog preference: keep {current.preferred === "left"
                ? current.left_mod
                : current.right_mod}
            </p>
          )}
          <p className="hint">
            Choose one side to keep — that skips the other and re-checks the
            whole plan.
          </p>
          <div className="row">
            {current.actions.map((a) => (
              <button
                key={a.label}
                type="button"
                className={
                  current.preferred &&
                  ((current.preferred === "left" &&
                    a.keep_mod_id === current.left_mod) ||
                    (current.preferred === "right" &&
                      a.keep_mod_id === current.right_mod))
                    ? "primary"
                    : "secondary"
                }
                disabled={busy}
                onClick={() => onSkip(a.skip_mod_id, current.rule_id)}
              >
                {a.label}
              </button>
            ))}
          </div>
        </div>
      )}

      {analysis.soft_conflicts.map((c) => (
        <div key={c.rule_id} className="conflict-block soft">
          <div className="conflict-title">
            Soft warning · <code>{c.left_mod}</code> vs{" "}
            <code>{c.right_mod}</code>
          </div>
          <p className="small">{c.reason}</p>
          <div className="row">
            {c.actions.map((a) => (
              <button
                key={a.label}
                type="button"
                className="secondary"
                disabled={busy}
                onClick={() => onSkip(a.skip_mod_id, c.rule_id)}
              >
                {a.label}
              </button>
            ))}
          </div>
        </div>
      ))}

      {analysis.install_order.length > 0 && (
        <div className="order-preview">
          <strong>Automatic install order</strong>
          <ol>
            {analysis.install_order.map((id) => (
              <li key={id}>
                <code>{id}</code>
              </li>
            ))}
          </ol>
        </div>
      )}

      {analysis.can_start_install && (
        <div className="check ok">Ready — no hard conflicts blocking install.</div>
      )}
      {analysis.hard_blocking && (
        <div className="check bad">
          Blocked until hard conflicts / unmet requires are resolved.
        </div>
      )}
    </div>
  );
}

function PathRow({
  label,
  value,
  onBrowse,
  check,
}: {
  label: string;
  value?: string | null;
  onBrowse: () => void;
  check?: GameValidation | null;
}) {
  return (
    <div className="path-row">
      <div className="path-label">{label}</div>
      <div className="path-value">{value || "— not set —"}</div>
      <button type="button" onClick={onBrowse}>
        Browse…
      </button>
      {check && (
        <div className={check.ok ? "check ok" : "check bad"}>
          {check.ok ? "OK" : "Invalid"}: {check.messages.join("; ") || "ready"}
          {check.has_sod_dlc ? " · SoD DLC present" : ""}
          {check.looks_modded ? " · looks modded" : ""}
        </div>
      )}
    </div>
  );
}

export default App;
