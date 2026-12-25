//! Track WeiDU's uninstall restack so the UI can show install progress.
//!
//! Uninstalling a mid-stack mod makes WeiDU temporarily remove every later
//! component and reinstall it. Those restack lines land in the `--log` debug
//! file (`Re-Installing [TP2] component N`, and localized equivalents). This
//! module turns them into the same `Installing \`mod\`` / `SUCCESSFULLY
//! INSTALLED` lines the install dashboard already understands. WeiDU's own
//! restack is left unchanged.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use regex::Regex;

use crate::weidulog::{decode_weidu_log_bytes, mod_id_from_tp2, InstalledComponent};

/// Map a tp2 path from WeiDU output onto a comparable key.
pub fn normalize_tp2_key(tp2: &str) -> String {
    tp2.replace('\\', "/").to_ascii_lowercase()
}

/// Later-stack mods WeiDU will restack while `current_mod_id` is uninstalled.
pub fn restack_mod_ids_after(
    components: &[InstalledComponent],
    current_mod_id: &str,
    already_uninstalled: &[String],
) -> Vec<String> {
    let gone: HashSet<String> = already_uninstalled
        .iter()
        .map(|id| id.to_ascii_lowercase())
        .collect();
    let current = current_mod_id.to_ascii_lowercase();
    let mut last_current: Option<usize> = None;
    for (idx, comp) in components.iter().enumerate() {
        if comp.mod_id.eq_ignore_ascii_case(&current) {
            last_current = Some(idx);
        }
    }
    let Some(after) = last_current.map(|i| i + 1) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for comp in components.iter().skip(after) {
        let id = comp.mod_id.to_ascii_lowercase();
        if id == current || gone.contains(&id) {
            continue;
        }
        if seen.insert(id.clone()) {
            out.push(comp.mod_id.clone());
        }
    }
    out
}

fn tp2_mod_map(components: &[InstalledComponent]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for comp in components {
        map.insert(normalize_tp2_key(&comp.tp2_path), comp.mod_id.clone());
        map.entry(mod_id_from_tp2(&comp.tp2_path))
            .or_insert_with(|| comp.mod_id.clone());
    }
    map
}

fn looks_like_unstack_or_uninstall(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.contains("uninstall")
        || lower.contains("uninstalled")
        || lower.contains("removing [")
        || lower.contains("temporarily uninstall")
}

fn tp2_bracket_re() -> Regex {
    Regex::new(r"(?i)\[([^\[\]]+\.tp2)\]").expect("tp2 bracket regex")
}

fn component_re() -> Regex {
    Regex::new(r"(?i)(?:component|组件|コンポーネント|composant|komponente)\s*#?\s*(\d+)")
        .expect("component regex")
}

/// True when a debug/stdout line is WeiDU restacking a later component.
pub fn parse_restack_reinstall(line: &str) -> Option<(String, Option<u32>)> {
    if looks_like_unstack_or_uninstall(line) {
        return None;
    }
    let caps = tp2_bracket_re().captures(line)?;
    let tp2 = caps.get(1)?.as_str().to_string();
    let component = component_re()
        .captures(line)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse().ok());
    // Restack headers always name a tp2. Ignore copy/load noise that happens
    // to mention a tp2 path without looking like a restack step.
    let lower = line.to_ascii_lowercase();
    let restack_verb = lower.contains("re-install")
        || lower.contains("reinstall")
        || line.contains("重新安装")
        || component.is_some();
    if !restack_verb {
        return None;
    }
    Some((tp2, component))
}

/// Turns restack debug lines into install-dashboard progress lines.
pub struct RestackProgress {
    tp2_to_mod: HashMap<String, String>,
    restack_mods: HashSet<String>,
    restack_order: Vec<String>,
    current_mod: Option<String>,
    current_component: Option<u32>,
    started: HashSet<(String, Option<u32>)>,
    finished_mods: HashSet<String>,
}

impl RestackProgress {
    pub fn new(
        components: &[InstalledComponent],
        current_mod_id: &str,
        already_uninstalled: &[String],
    ) -> Self {
        let restack_order = restack_mod_ids_after(components, current_mod_id, already_uninstalled);
        let restack_mods = restack_order
            .iter()
            .map(|id| id.to_ascii_lowercase())
            .collect();
        Self {
            tp2_to_mod: tp2_mod_map(components),
            restack_mods,
            restack_order,
            current_mod: None,
            current_component: None,
            started: HashSet::new(),
            finished_mods: HashSet::new(),
        }
    }

    fn resolve_mod(&self, tp2: &str) -> Option<String> {
        let key = normalize_tp2_key(tp2);
        if let Some(id) = self.tp2_to_mod.get(&key) {
            return Some(id.clone());
        }
        let derived = mod_id_from_tp2(tp2);
        self.tp2_to_mod.get(&derived).cloned().or(Some(derived))
    }

    fn mod_position(&self, mod_id: &str) -> (usize, usize) {
        let total = self.restack_order.len().max(1);
        let pos = self
            .restack_order
            .iter()
            .position(|id| id.eq_ignore_ascii_case(mod_id))
            .map(|i| i + 1)
            .unwrap_or(1);
        (pos, total)
    }

    fn finish_current_component(&mut self, out: &mut Vec<String>) {
        if self.current_mod.is_some() && self.current_component.is_some() {
            out.push("SUCCESSFULLY INSTALLED      restack".into());
            self.current_component = None;
        }
    }

    fn finish_current_mod(&mut self, out: &mut Vec<String>) {
        self.finish_current_component(out);
        if let Some(id) = self.current_mod.take() {
            if self.finished_mods.insert(id.to_ascii_lowercase()) {
                out.push(format!("SUCCESSFULLY INSTALLED `{id}`"));
            }
        }
    }

    /// Apply one WeiDU debug or stdout line. Returns dashboard lines to emit.
    pub fn apply_line(&mut self, line: &str) -> Vec<String> {
        let Some((tp2, component)) = parse_restack_reinstall(line) else {
            return Vec::new();
        };
        let Some(mod_id) = self.resolve_mod(&tp2) else {
            return Vec::new();
        };
        if !self.restack_mods.contains(&mod_id.to_ascii_lowercase()) {
            return Vec::new();
        }
        let start_key = (mod_id.to_ascii_lowercase(), component);
        if !self.started.insert(start_key) {
            return Vec::new();
        }

        let mut out = Vec::new();
        let same_mod = self
            .current_mod
            .as_ref()
            .is_some_and(|cur| cur.eq_ignore_ascii_case(&mod_id));
        if !same_mod {
            self.finish_current_mod(&mut out);
            let (pos, total) = self.mod_position(&mod_id);
            out.push(format!("Installing `{mod_id}` ({pos}/{total})…"));
            self.current_mod = Some(mod_id.clone());
            self.current_component = component;
            if let Some(comp) = component {
                out.push(format!("Installing `{mod_id}` component {comp}"));
            }
            return out;
        }

        self.finish_current_component(&mut out);
        self.current_component = component;
        if let Some(comp) = component {
            out.push(format!("Installing `{mod_id}` component {comp}"));
        }
        out
    }

    /// WeiDU for this uninstall target finished. Close the open restack mod.
    pub fn finish(&mut self, success: bool) -> Vec<String> {
        let mut out = Vec::new();
        if success {
            self.finish_current_mod(&mut out);
            for id in &self.restack_order {
                if self.finished_mods.insert(id.to_ascii_lowercase()) {
                    out.push(format!("SUCCESSFULLY INSTALLED `{id}`"));
                }
            }
        } else if let Some(id) = self.current_mod.take() {
            out.push(format!(
                "WeiDU {id} -> exit=Some(1) stdout_bytes=0 stderr_bytes=0"
            ));
        }
        out
    }
}

/// Follow a growing WeiDU `--log` file and emit restack progress lines.
pub fn follow_restack_debug_log(
    path: &Path,
    stop: &AtomicBool,
    progress: &Mutex<RestackProgress>,
    emit: &(dyn Fn(&str) + Send + Sync),
) {
    let mut offset = 0u64;
    let mut leftover = Vec::new();
    loop {
        drain_debug_log(path, &mut offset, &mut leftover, progress, emit);
        if stop.load(Ordering::SeqCst) {
            drain_debug_log(path, &mut offset, &mut leftover, progress, emit);
            if !leftover.is_empty() {
                let line = decode_weidu_log_bytes(&leftover);
                leftover.clear();
                emit_restack_line(progress, emit, &line);
            }
            break;
        }
        thread::sleep(Duration::from_millis(80));
    }
}

fn drain_debug_log(
    path: &Path,
    offset: &mut u64,
    leftover: &mut Vec<u8>,
    progress: &Mutex<RestackProgress>,
    emit: &(dyn Fn(&str) + Send + Sync),
) {
    let Ok(mut file) = File::open(path) else {
        return;
    };
    if file.seek(SeekFrom::Start(*offset)).is_err() {
        return;
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return;
    }
    *offset = offset.saturating_add(buf.len() as u64);
    leftover.extend_from_slice(&buf);
    while let Some(idx) = leftover.iter().position(|&b| b == b'\n') {
        let mut line_bytes: Vec<u8> = leftover.drain(..=idx).collect();
        if line_bytes.last() == Some(&b'\n') {
            line_bytes.pop();
        }
        if line_bytes.last() == Some(&b'\r') {
            line_bytes.pop();
        }
        let line = decode_weidu_log_bytes(&line_bytes);
        emit_restack_line(progress, emit, &line);
    }
}

fn emit_restack_line(
    progress: &Mutex<RestackProgress>,
    emit: &(dyn Fn(&str) + Send + Sync),
    line: &str,
) {
    let emits = progress
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .apply_line(line);
    for msg in emits {
        emit(&msg);
    }
}

/// Shared handle used while one uninstall WeiDU child is running.
pub struct RestackFollow {
    stop: Arc<AtomicBool>,
    progress: Arc<Mutex<RestackProgress>>,
}

impl RestackFollow {
    pub fn start(
        _debug_log: &Path,
        components: &[InstalledComponent],
        current_mod_id: &str,
        already_uninstalled: &[String],
    ) -> Self {
        Self {
            stop: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(Mutex::new(RestackProgress::new(
                components,
                current_mod_id,
                already_uninstalled,
            ))),
        }
    }

    pub fn stop_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop)
    }

    pub fn progress(&self) -> Arc<Mutex<RestackProgress>> {
        Arc::clone(&self.progress)
    }

    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    pub fn apply_stdout_line(&self, line: &str, emit: &dyn Fn(&str)) {
        let emits = self
            .progress
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .apply_line(line);
        for msg in emits {
            emit(&msg);
        }
    }

    pub fn finish(&self, success: bool, emit: &dyn Fn(&str)) {
        self.request_stop();
        let emits = self
            .progress
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .finish(success);
        for msg in emits {
            emit(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comp(mod_id: &str, tp2: &str, component: u32, line_index: usize) -> InstalledComponent {
        InstalledComponent {
            mod_id: mod_id.into(),
            tp2_path: tp2.into(),
            language_index: 0,
            component,
            title: String::new(),
            line_index,
        }
    }

    fn stack() -> Vec<InstalledComponent> {
        vec![
            comp("early", "early/early.tp2", 0, 0),
            comp("mid", "mid/mid.tp2", 0, 1),
            comp("later", "later/setup-later.tp2", 0, 2),
            comp("later", "later/setup-later.tp2", 1, 3),
            comp("last", "last/last.tp2", 0, 4),
        ]
    }

    #[test]
    fn restack_ids_are_mods_after_the_uninstall_target() {
        let ids = restack_mod_ids_after(&stack(), "mid", &[]);
        assert_eq!(ids, vec!["later".to_string(), "last".to_string()]);
        let none = restack_mod_ids_after(&stack(), "last", &[]);
        assert!(none.is_empty(), "last mod has nothing later to restack");
        let skipped = restack_mod_ids_after(&stack(), "mid", &["later".into()]);
        assert_eq!(skipped, vec!["last".to_string()]);
    }

    #[test]
    fn english_and_chinese_restack_headers_are_recognized() {
        assert_eq!(
            parse_restack_reinstall("Re-Installing [LATER\\SETUP-LATER.TP2] component  0"),
            Some(("LATER\\SETUP-LATER.TP2".into(), Some(0)))
        );
        assert_eq!(
            parse_restack_reinstall("重新安装 [MALTHIS\\SETUP-MALTHIS.TP2] 组件  0"),
            Some(("MALTHIS\\SETUP-MALTHIS.TP2".into(), Some(0)))
        );
        assert!(
            parse_restack_reinstall(
                "Will uninstall  10 files for [TOTEMICCERND\\SETUP-TOTEMICCERND.TP2] component 0."
            )
            .is_none(),
            "temporary unstack is uninstall work, not a restack reinstall"
        );
    }

    #[test]
    fn restack_lines_become_install_progress_lines() {
        let mut progress = RestackProgress::new(&stack(), "mid", &[]);
        let first = progress.apply_line("Re-Installing [later\\setup-later.tp2] component 0");
        assert!(
            first.iter().any(|l| l.contains("Installing `later`")),
            "first restack must start the later mod: {first:?}"
        );
        let tick = progress.apply_line("Re-Installing [later\\setup-later.tp2] component 1");
        assert!(
            tick.iter().any(|l| l.starts_with("SUCCESSFULLY INSTALLED")),
            "next component must tick install progress: {tick:?}"
        );
        let next_mod = progress.apply_line("重新安装 [last\\last.tp2] 组件  0");
        assert!(
            next_mod
                .iter()
                .any(|l| l.contains("SUCCESSFULLY INSTALLED `later`")),
            "finishing a restack mod must use the install success line: {next_mod:?}"
        );
        assert!(
            next_mod.iter().any(|l| l.contains("Installing `last`")),
            "the following restack mod must start installing: {next_mod:?}"
        );
        let done = progress.finish(true);
        assert!(
            done.iter()
                .any(|l| l.contains("SUCCESSFULLY INSTALLED `last`")),
            "WeiDU exit must close the last restack mod: {done:?}"
        );
        let dup = progress.apply_line("Re-Installing [later\\setup-later.tp2] component 0");
        assert!(
            dup.is_empty(),
            "duplicate restack headers must not rewind progress"
        );
    }
}
