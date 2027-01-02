//! Model gate for hook invocations.
//!
//! Resolves the effective [`ModelFilter`] per target directory and caches both directory configs
//! and the active model for the duration of a single hook invocation.
//!
//! - When a directory has no model restriction (`ModelFilter::All`), `allows` returns `true`
//!   without reading the transcript or session-model cache.
//! - When a directory explicitly disables hooks (`models = []`), `allows` returns `false` without
//!   reading the transcript or session-model cache.
//! - Otherwise the active model is resolved lazily once per hook invocation (direct `model` field,
//!   else session-model / transcript fallback) and reused across every file or nested project.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

use hookah_adapters::config::env::{
    Host, TreeFilterScan, has_global_model_filter, has_model_filter_in_trees_until, resolve,
};
use hookah_adapters::store::session_model;
use hookah_application::EditRequest;
use hookah_domain::model::ModelFilter;
use hookah_harness::protocol::{Invocation, ModelHint, canonical_dir};

/// Where a hook's active model identifier came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ModelSource {
    /// Directly reported in the hook payload.
    Payload,
    /// Cached from an earlier session event (`SessionStart`, `PostModelSwitch`, `PreInvocation`).
    SessionCache,
    /// Read from the latest real model entry in the session transcript JSONL file.
    Transcript(PathBuf),
}

/// Cached per-invocation model evaluator.
pub(crate) struct ModelGate<'a> {
    harness: &'a str,
    hint: &'a ModelHint,
    host: Host,
    arrival_ns: u128,
    filters: RefCell<HashMap<PathBuf, (ModelFilter, Vec<String>)>>,
    resolved_model: RefCell<Option<Option<String>>>,
    warned: RefCell<HashSet<String>>,
    any_allowed: Cell<bool>,
    any_restricted: Cell<bool>,
    warn_stderr: bool,
}

impl<'a> ModelGate<'a> {
    /// Builds a gate backed by the current process environment.
    pub(crate) fn new(harness: &'a str, hint: &'a ModelHint) -> Self {
        Self::with_host(harness, hint, Host::from_process(), true)
    }

    /// Builds a gate with an explicit event-arrival timestamp.
    pub(crate) fn with_arrival(harness: &'a str, hint: &'a ModelHint, arrival_ns: u128) -> Self {
        Self {
            arrival_ns,
            ..Self::with_host(harness, hint, Host::from_process(), true)
        }
    }

    fn with_host(harness: &'a str, hint: &'a ModelHint, host: Host, warn_stderr: bool) -> Self {
        Self {
            harness,
            hint,
            host,
            arrival_ns: session_model::now_ns(),
            filters: RefCell::new(HashMap::new()),
            resolved_model: RefCell::new(None),
            warned: RefCell::new(HashSet::new()),
            any_allowed: Cell::new(false),
            any_restricted: Cell::new(false),
            warn_stderr,
        }
    }

    /// True if at least one `allows` check on this gate returned `true`.
    pub(crate) fn any_allowed(&self) -> bool {
        self.any_allowed.get()
    }

    /// Resolves and caches the filter for `dir`, marking this gate restricted when `models` is
    /// restricted without emitting warnings or resolving a transcript.
    pub(crate) fn probe_restricted(&self, dir: &Path) -> bool {
        let (filter, _) = self.filter_for(dir);
        if !filter.is_all() {
            self.any_restricted.set(true);
            true
        } else {
            false
        }
    }

    /// Scans `roots` for an effective model restriction, bounded by an optional `deadline`.
    pub(crate) fn workspaces_have_filter_until(
        &self,
        roots: &[PathBuf],
        deadline: Option<Instant>,
    ) -> TreeFilterScan {
        if self.any_restricted.get() {
            TreeFilterScan::Found
        } else {
            has_model_filter_in_trees_until(roots, &self.host, deadline)
        }
    }

    /// True if at least one `allows` check on this gate encountered a restricted model filter.
    pub(crate) fn any_restricted(&self) -> bool {
        self.any_restricted.get()
    }

    /// True when global configuration (`HOOKAH_MODELS` or user config) defines a model restriction.
    pub(crate) fn has_global_filter(&self) -> bool {
        self.any_restricted.get() || has_global_model_filter(&self.host)
    }

    /// Whether a hook event targeting `dir` should run for the active model.
    pub(crate) fn allows(&self, dir: &Path) -> bool {
        let (filter, warnings) = self.filter_for(dir);
        if filter.is_all() {
            self.any_allowed.set(true);
            return true;
        }
        self.any_restricted.set(true);
        if filter.is_empty() {
            self.emit_warnings(&warnings);
            return false;
        }
        let model = self.active_model();
        let allowed = filter.allows(model.as_deref());
        if allowed {
            self.any_allowed.set(true);
        } else {
            self.emit_warnings(&warnings);
        }
        allowed
    }

    fn filter_for(&self, dir: &Path) -> (ModelFilter, Vec<String>) {
        if let Some(cached) = self.filters.borrow().get(dir) {
            return cached.clone();
        }
        let found = resolve(dir, &self.host);
        let entry = (found.models.filter, found.warnings);
        self.filters
            .borrow_mut()
            .insert(dir.to_path_buf(), entry.clone());
        entry
    }

    fn active_model(&self) -> Option<String> {
        if let Some(cached) = self.resolved_model.borrow().as_ref() {
            return cached.clone();
        }
        let model = resolve_model_with_source(self.harness, self.hint).map(|(model, _)| model);
        *self.resolved_model.borrow_mut() = Some(model.clone());
        model
    }

    fn emit_warnings(&self, warnings: &[String]) {
        if !self.warn_stderr {
            return;
        }
        let mut seen = self.warned.borrow_mut();
        for w in warnings {
            if seen.insert(w.clone()) {
                let _ = writeln!(std::io::stderr(), "hookah: warning: config: {w}");
            }
        }
    }
}

/// Persists the session's active model when a main-session `SessionStart` or `PostModelSwitch`
/// event carries one and a model filter is currently active, and refreshes any already-cached
/// session record whenever any main-session event reports a direct model (including mid-session
/// edits whose checks were skipped and temporary `HOOKAH_MODELS="*"` overrides).
///
/// Creates no session cache file when `models` is unset (or overridden to `"*"`) across every
/// mounted workspace root.
pub(crate) fn record_session_model(
    harness: &str,
    invocation: &Invocation,
    hint: &ModelHint,
    gate: &ModelGate<'_>,
) {
    if hint.is_subagent {
        return;
    }
    let Some(model) = hint.model.as_deref() else {
        return;
    };
    let Some(session) = hint.session.as_deref() else {
        return;
    };
    let is_start = matches!(invocation, Invocation::Start(_));
    let should_update_existing = session_model::exists(harness, session);
    let should_record = if should_update_existing {
        true
    } else if !is_start && !hint.model_switch {
        false
    } else {
        let dirs = session_dirs(invocation, hint);
        if dirs.is_empty() {
            gate.has_global_filter()
        } else {
            matches!(
                gate.workspaces_have_filter_until(&dirs, None),
                TreeFilterScan::Found
            )
        }
    };
    if should_record {
        let from_switch = hint.model_switch || (!is_start && should_update_existing);
        session_model::record_at(
            harness,
            session,
            model,
            gate.arrival_ns,
            from_switch,
            hint.transcript.as_deref(),
        );
    }
}

fn session_dirs(invocation: &Invocation, hint: &ModelHint) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push_dir = |dir: &Path| {
        let canonical = canonical_dir(dir);
        if !dirs.contains(&canonical) {
            dirs.push(canonical);
        }
    };
    if let Invocation::Start(req) = invocation {
        push_dir(&req.cwd);
    }
    if let Some(cwd) = hint.cwd.as_deref() {
        push_dir(cwd);
    }
    for root in &hint.roots {
        push_dir(root);
    }
    dirs
}

/// Refreshes an already-cached Antigravity session model when an edit event carries a direct
/// `modelName`, without scanning the workspace or creating a new cache file.
pub(crate) fn refresh_antigravity_model(hint: &ModelHint, arrival_ns: u128) {
    let Some(model) = hint.model.as_deref() else {
        return;
    };
    let Some(session) = hint.session.as_deref() else {
        return;
    };
    if session_model::exists("antigravity", session) {
        session_model::record_at(
            "antigravity",
            session,
            model,
            arrival_ns,
            true,
            hint.transcript.as_deref(),
        );
    }
}

/// Records Antigravity's reported `modelName` only if no session-model file exists yet and
/// `gate` observed a restricted scope during this invocation, so a slower event can never
/// overwrite a newer model written concurrently.
pub(crate) fn record_antigravity_model_if_absent(
    hint: &ModelHint,
    gate: &ModelGate<'_>,
    is_update: bool,
) {
    if !gate.any_restricted() {
        return;
    }
    let Some(model) = hint.model.as_deref() else {
        return;
    };
    let Some(session) = hint.session.as_deref() else {
        return;
    };
    session_model::record_if_absent(
        "antigravity",
        session,
        model,
        gate.arrival_ns,
        is_update,
        hint.transcript.as_deref(),
    );
}

/// Persists Antigravity's reported `modelName` for the conversation when a model restriction is
/// found in a mounted workspace or its nested projects, or when updating an existing session
/// record so temporary `HOOKAH_MODELS="*"` overrides cannot leave a stale model behind.
///
/// Bounding workspace discovery by `deadline` prevents oversized workspaces from exceeding
/// Antigravity's hook timeout. An incomplete scan only refreshes an existing record. Returns
/// `true` when a record was written.
pub(crate) fn record_antigravity_model_until(
    roots: &[PathBuf],
    hint: &ModelHint,
    gate: &ModelGate<'_>,
    is_update: bool,
    deadline: Option<Instant>,
) -> bool {
    if roots.is_empty() {
        return false;
    }
    let Some(model) = hint.model.as_deref() else {
        return false;
    };
    let Some(session) = hint.session.as_deref() else {
        return false;
    };
    let should_update_existing = session_model::exists("antigravity", session);
    if should_update_existing
        || matches!(
            gate.workspaces_have_filter_until(roots, deadline),
            TreeFilterScan::Found
        )
    {
        session_model::record_at(
            "antigravity",
            session,
            model,
            gate.arrival_ns,
            is_update,
            hint.transcript.as_deref(),
        );
        return true;
    }
    false
}

/// The directory whose config governs `request`.
pub(crate) fn edit_dir(request: &EditRequest) -> &Path {
    request.file.parent().unwrap_or(&request.display_root)
}

/// Filters file-level edit invocations through `gate`.
///
/// `Start` and `Stop` are not gated here because they discover nested projects below `cwd`/`root`
/// and apply `gate` per discovered project inside `StartSession` and `CheckSession`.
pub(crate) fn filter_edits(invocation: Invocation, gate: &ModelGate<'_>) -> Invocation {
    match invocation {
        Invocation::Edit(req) => {
            if gate.allows(edit_dir(&req)) {
                Invocation::Edit(req)
            } else {
                Invocation::Ignore
            }
        }
        Invocation::EditBatch(reqs) => {
            let kept: Vec<_> = reqs
                .into_iter()
                .filter(|r| gate.allows(edit_dir(r)))
                .collect();
            if kept.is_empty() {
                Invocation::Ignore
            } else {
                Invocation::EditBatch(kept)
            }
        }
        other => other,
    }
}

/// Resolves the active model for `hint` together with the source that supplied it.
///
/// Purely read-only: creates no cache directories.
pub(crate) fn resolve_model_with_source(
    harness: &str,
    hint: &ModelHint,
) -> Option<(String, ModelSource)> {
    if let Some(model) = hint.model.clone() {
        return Some((model, ModelSource::Payload));
    }
    let resolved = session_model::resolve_with_origin(
        harness,
        hint.session.as_deref(),
        hint.transcript.as_deref(),
        !hint.is_subagent,
    )?;
    let source = match resolved.origin {
        session_model::ModelOrigin::SessionCache => ModelSource::SessionCache,
        session_model::ModelOrigin::Transcript => {
            ModelSource::Transcript(hint.transcript.clone().unwrap_or_default())
        }
    };
    Some((resolved.model, source))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use hookah_application::StartRequest;

    use super::*;

    #[test]
    fn session_scan_keeps_distinct_roots_in_arrival_order() {
        let root = scratch("session-roots");
        let cwd = root.join("cwd");
        let secondary = root.join("secondary");
        let invocation = Invocation::Start(StartRequest::new(&root, "session"));
        let hint = ModelHint {
            cwd: Some(cwd.clone()),
            roots: vec![cwd.clone(), secondary.clone(), root.clone()],
            ..Default::default()
        };

        let dirs = session_dirs(&invocation, &hint);

        assert_eq!(dirs, [root.clone(), cwd, secondary]);
        fs::remove_dir_all(root).unwrap();
    }

    fn scratch(name: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hookah-model-gate-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        canonical_dir(&dir)
    }

    fn quiet_host() -> Host {
        Host {
            var: Box::new(|_| None),
            windows: false,
        }
    }

    fn run_in_isolated_cache(env_key: &str, test_name: &str, scratch_name: &str) {
        let dir = scratch(scratch_name);
        let cache = dir.join("cache");
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name])
            .env(env_key, &cache)
            .env("HOOKAH_CACHE_DIR", &cache)
            .env("HOOKAH_CONFIG", dir.join("no-user-config.toml"))
            .env_remove("HOOKAH_MODELS")
            .output()
            .unwrap();
        let _ = fs::remove_dir_all(dir);
        assert!(
            result.status.success(),
            "{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }

    #[test]
    fn a_scan_timeout_does_not_create_a_model_cache() {
        const CHILD_CACHE: &str = "HOOKAH_TEST_SCAN_TIMEOUT_CACHE";
        if let Some(cache) = std::env::var_os(CHILD_CACHE).map(PathBuf::from) {
            let root = cache.parent().unwrap().join("workspace");
            fs::create_dir(&root).unwrap();
            let hint = ModelHint {
                model: Some("gemini-4-neon-low".into()),
                session: Some("timeout-without-filter".into()),
                ..ModelHint::default()
            };
            let gate = ModelGate::with_host("antigravity", &hint, quiet_host(), false);

            let wrote_model =
                record_antigravity_model_until(&[root], &hint, &gate, true, Some(Instant::now()));

            assert!(!wrote_model);
            assert!(!cache.exists());
            return;
        }

        // Cache settings come from the process environment, so isolate the filesystem check.
        let dir = scratch("scan-timeout");
        let cache = dir.join("cache");
        let test_name = "hooks::model::tests::a_scan_timeout_does_not_create_a_model_cache";
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name])
            .env(CHILD_CACHE, &cache)
            .env("HOOKAH_CACHE_DIR", &cache)
            .output()
            .unwrap();
        fs::remove_dir_all(dir).unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
    }

    #[test]
    fn allows_everything_by_default_and_filters_when_configured() {
        let dir = scratch("basic");
        let file = dir.join("src/lib.rs");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let req = EditRequest::new(&file, &dir);

        let empty_hint = ModelHint::default();
        let gate = ModelGate::with_host("claude", &empty_hint, quiet_host(), false);
        assert_eq!(
            filter_edits(Invocation::Edit(req.clone()), &gate),
            Invocation::Edit(req.clone())
        );

        fs::write(dir.join(".hookah.toml"), "models = [\"claude-sonnet-*\"]\n").unwrap();
        let yes = ModelHint {
            model: Some("claude-sonnet-4-6".into()),
            ..ModelHint::default()
        };
        let no = ModelHint {
            model: Some("claude-opus-4-6".into()),
            ..ModelHint::default()
        };
        let yes_gate = ModelGate::with_host("claude", &yes, quiet_host(), false);
        assert_eq!(
            filter_edits(Invocation::Edit(req.clone()), &yes_gate),
            Invocation::Edit(req.clone())
        );
        let no_gate = ModelGate::with_host("claude", &no, quiet_host(), false);
        assert_eq!(
            filter_edits(Invocation::Edit(req.clone()), &no_gate),
            Invocation::Ignore
        );
        let unknown_gate = ModelGate::with_host("claude", &empty_hint, quiet_host(), false);
        assert_eq!(
            filter_edits(Invocation::Edit(req), &unknown_gate),
            Invocation::Ignore
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn falls_back_to_transcript_once_and_skips_it_for_empty_filter() {
        let dir = scratch("transcript");
        fs::write(dir.join(".hookah.toml"), "models = []\n").unwrap();
        let transcript = dir.join("session.jsonl");
        fs::write(
            &transcript,
            r#"{"type":"assistant","message":{"model":"claude-opus-4-6","content":[]}}"#,
        )
        .unwrap();
        let hint = ModelHint {
            transcript: Some(transcript.clone()),
            ..ModelHint::default()
        };

        // Empty filter short-circuits before touching the transcript.
        let empty_gate = ModelGate::with_host("claude", &hint, quiet_host(), false);
        assert!(!empty_gate.allows(&dir));
        assert!(empty_gate.resolved_model.borrow().is_none());

        // Restrictive filter resolves the transcript once and caches it for later files.
        fs::write(dir.join(".hookah.toml"), "models = [\"claude-opus-*\"]\n").unwrap();
        let gate = ModelGate::with_host("claude", &hint, quiet_host(), false);
        assert!(gate.allows(&dir));
        let _ = fs::remove_file(&transcript);
        assert!(
            gate.allows(&dir),
            "reuses cached model instead of rereading"
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn edit_batch_filters_each_file_against_its_own_project_config() {
        let dir = scratch("batch");
        let a = dir.join("a");
        let b = dir.join("b");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::write(a.join(".hookah.toml"), "models = [\"gpt-5*\"]\n").unwrap();
        fs::write(b.join(".hookah.toml"), "models = [\"claude-*\"]\n").unwrap();

        let req_a = EditRequest::new(a.join("x.rs"), &dir);
        let req_b = EditRequest::new(b.join("y.rs"), &dir);
        let hint = ModelHint {
            model: Some("gpt-5.3-codex".into()),
            ..ModelHint::default()
        };
        let gate = ModelGate::with_host("opencode", &hint, quiet_host(), false);
        let filtered = filter_edits(Invocation::EditBatch(vec![req_a.clone(), req_b]), &gate);
        assert_eq!(filtered, Invocation::EditBatch(vec![req_a]));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn probe_and_gate_flags_distinguish_unrestricted_from_restricted_scopes() {
        // Arrange
        let dir = scratch("probe-flags");
        let unrestricted = dir.join("unrestricted");
        let restricted = dir.join("restricted");
        fs::create_dir_all(&unrestricted).unwrap();
        fs::create_dir_all(&restricted).unwrap();
        fs::write(
            restricted.join(".hookah.toml"),
            "models = [\"claude-sonnet-*\"]\n",
        )
        .unwrap();
        let transcript = dir.join("session.jsonl");
        fs::write(
            &transcript,
            r#"{"type":"assistant","message":{"model":"claude-sonnet-4-6","content":[]}}"#,
        )
        .unwrap();
        let transcript_hint = ModelHint {
            transcript: Some(transcript),
            ..ModelHint::default()
        };
        let denied_hint = ModelHint {
            model: Some("claude-opus-4-6".into()),
            ..ModelHint::default()
        };
        let global_host = Host {
            var: Box::new(|name| (name == "HOOKAH_MODELS").then(|| "claude-sonnet-*".into())),
            windows: false,
        };

        // Act & Assert: unrestricted scope stays unrestricted and does not mark allowed until checked.
        let unrestricted_gate =
            ModelGate::with_host("claude", &transcript_hint, quiet_host(), false);
        assert!(!unrestricted_gate.any_allowed());
        assert!(!unrestricted_gate.any_restricted());
        assert!(!unrestricted_gate.has_global_filter());
        assert!(!unrestricted_gate.probe_restricted(&unrestricted));
        assert!(!unrestricted_gate.any_restricted());
        assert!(unrestricted_gate.allows(&unrestricted));
        assert!(unrestricted_gate.any_allowed());
        assert!(!unrestricted_gate.any_restricted());

        // Act & Assert: probing a restricted scope marks restriction without resolving transcript or allowing.
        let probe_gate = ModelGate::with_host("claude", &transcript_hint, quiet_host(), false);
        assert!(probe_gate.probe_restricted(&restricted));
        assert!(probe_gate.any_restricted());
        assert!(probe_gate.has_global_filter());
        assert!(!probe_gate.any_allowed());
        assert!(probe_gate.resolved_model.borrow().is_none());

        // Act & Assert: denied restricted check records restriction while keeping any_allowed false.
        let denied_gate = ModelGate::with_host("claude", &denied_hint, quiet_host(), false);
        assert!(!denied_gate.allows(&restricted));
        assert!(!denied_gate.any_allowed());
        assert!(denied_gate.any_restricted());

        // Act & Assert: global env filter reports has_global_filter without probing a directory.
        let global_gate = ModelGate::with_host("claude", &denied_hint, global_host, false);
        assert!(global_gate.has_global_filter());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn with_arrival_preserves_event_timestamp_against_newer_cache_record() {
        const CHILD_CACHE: &str = "HOOKAH_TEST_WITH_ARRIVAL_CACHE";
        if let Some(cache) = std::env::var_os(CHILD_CACHE).map(PathBuf::from) {
            // Arrange
            let root = cache.parent().unwrap().join("workspace");
            fs::create_dir(&root).unwrap();
            fs::write(root.join(".hookah.toml"), "models = [\"claude-*\"]\n").unwrap();
            session_model::record_at(
                "antigravity",
                "arrival-order",
                "claude-opus-4-6",
                session_model::now_ns(),
                true,
                None,
            );
            let older_hint = ModelHint {
                model: Some("gemini-4-neon-low".into()),
                session: Some("arrival-order".into()),
                ..ModelHint::default()
            };
            let older_gate = ModelGate::with_arrival("antigravity", &older_hint, 1);

            // Act
            let _ = record_antigravity_model_until(&[root], &older_hint, &older_gate, true, None);
            let lookup = ModelHint {
                session: Some("arrival-order".into()),
                ..ModelHint::default()
            };
            let resolved = resolve_model_with_source("antigravity", &lookup);

            // Assert
            assert_eq!(
                resolved,
                Some(("claude-opus-4-6".into(), ModelSource::SessionCache))
            );
            return;
        }

        run_in_isolated_cache(
            CHILD_CACHE,
            "hooks::model::tests::with_arrival_preserves_event_timestamp_against_newer_cache_record",
            "with-arrival",
        );
    }

    #[test]
    fn record_antigravity_model_if_absent_seeds_only_when_restricted_and_absent() {
        const CHILD_CACHE: &str = "HOOKAH_TEST_IF_ABSENT_CACHE";
        if let Some(cache) = std::env::var_os(CHILD_CACHE).map(PathBuf::from) {
            // Arrange
            let base = cache.parent().unwrap();
            let unrestricted = base.join("unrestricted");
            let restricted = base.join("restricted");
            fs::create_dir(&unrestricted).unwrap();
            fs::create_dir(&restricted).unwrap();
            fs::write(restricted.join(".hookah.toml"), "models = [\"gemini-*\"]\n").unwrap();

            let unrestricted_hint = ModelHint {
                model: Some("gemini-4-neon-low".into()),
                session: Some("unrestricted-absent".into()),
                ..ModelHint::default()
            };
            let restricted_hint = ModelHint {
                model: Some("gemini-4-neon-low".into()),
                session: Some("restricted-absent".into()),
                ..ModelHint::default()
            };
            let overwrite_hint = ModelHint {
                model: Some("claude-opus-4-6".into()),
                session: Some("restricted-absent".into()),
                ..ModelHint::default()
            };

            // Act & Assert: unrestricted gate does not seed an absent cache.
            let unrestricted_gate =
                ModelGate::with_host("antigravity", &unrestricted_hint, quiet_host(), false);
            assert!(unrestricted_gate.allows(&unrestricted));
            record_antigravity_model_if_absent(&unrestricted_hint, &unrestricted_gate, true);
            assert!(!session_model::exists("antigravity", "unrestricted-absent"));
            assert!(!cache.exists());

            // Act & Assert: restricted gate seeds an absent cache, then refuses to overwrite it.
            let restricted_gate =
                ModelGate::with_host("antigravity", &restricted_hint, quiet_host(), false);
            assert!(restricted_gate.allows(&restricted));
            record_antigravity_model_if_absent(&restricted_hint, &restricted_gate, true);
            assert!(session_model::exists("antigravity", "restricted-absent"));

            let lookup = ModelHint {
                session: Some("restricted-absent".into()),
                ..ModelHint::default()
            };
            assert_eq!(
                resolve_model_with_source("antigravity", &lookup),
                Some(("gemini-4-neon-low".into(), ModelSource::SessionCache))
            );

            record_antigravity_model_if_absent(&overwrite_hint, &restricted_gate, true);
            assert_eq!(
                resolve_model_with_source("antigravity", &lookup),
                Some(("gemini-4-neon-low".into(), ModelSource::SessionCache))
            );
            return;
        }

        run_in_isolated_cache(
            CHILD_CACHE,
            "hooks::model::tests::record_antigravity_model_if_absent_seeds_only_when_restricted_and_absent",
            "if-absent",
        );
    }

    #[test]
    fn record_session_model_sets_from_switch_flag_by_event_transition() {
        const CHILD_CACHE: &str = "HOOKAH_TEST_RECORD_TRANSITION_CACHE";
        if let Some(cache) = std::env::var_os(CHILD_CACHE).map(PathBuf::from) {
            // Arrange
            let base = cache.parent().unwrap();
            let dir = base.join("project");
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join(".hookah.toml"), "models = [\"claude-*\"]\n").unwrap();
            let transcript = base.join("session.jsonl");
            fs::write(
                &transcript,
                r#"{"type":"assistant","message":{"model":"claude-opus-4-6","content":[]}}"#,
            )
            .unwrap();

            // Sub-case A: repeated SessionStart over an existing cache keeps from_switch = false,
            // so an untimestamped transcript entry supersedes the cache when no offset was recorded.
            let start_seed = ModelHint {
                model: Some("claude-haiku-4-5".into()),
                session: Some("s-start".into()),
                ..ModelHint::default()
            };
            let start_gate_1 = ModelGate::with_arrival("claude", &start_seed, 10);
            record_session_model(
                "claude",
                &Invocation::Start(StartRequest::new(dir.clone(), "s-start")),
                &start_seed,
                &start_gate_1,
            );
            let start_refresh = ModelHint {
                model: Some("claude-sonnet-4-6".into()),
                session: Some("s-start".into()),
                ..ModelHint::default()
            };
            let start_gate_2 = ModelGate::with_arrival("claude", &start_refresh, 20);
            record_session_model(
                "claude",
                &Invocation::Start(StartRequest::new(dir.clone(), "s-start")),
                &start_refresh,
                &start_gate_2,
            );
            let start_lookup = ModelHint {
                session: Some("s-start".into()),
                transcript: Some(transcript.clone()),
                ..ModelHint::default()
            };
            assert_eq!(
                resolve_model_with_source("claude", &start_lookup),
                Some((
                    "claude-opus-4-6".into(),
                    ModelSource::Transcript(transcript.clone())
                ))
            );

            // Sub-case B: mid-session Edit refreshing an existing cache sets from_switch = true,
            // so it supersedes an untimestamped transcript entry.
            let edit_seed = ModelHint {
                model: Some("claude-haiku-4-5".into()),
                session: Some("s-edit".into()),
                ..ModelHint::default()
            };
            let edit_gate_1 = ModelGate::with_arrival("claude", &edit_seed, 10);
            record_session_model(
                "claude",
                &Invocation::Start(StartRequest::new(dir.clone(), "s-edit")),
                &edit_seed,
                &edit_gate_1,
            );
            let edit_refresh = ModelHint {
                model: Some("claude-sonnet-4-6".into()),
                session: Some("s-edit".into()),
                ..ModelHint::default()
            };
            let edit_gate_2 = ModelGate::with_arrival("claude", &edit_refresh, 20);
            record_session_model(
                "claude",
                &Invocation::Edit(EditRequest::new(dir.join("src/lib.rs"), &dir)),
                &edit_refresh,
                &edit_gate_2,
            );
            let edit_lookup = ModelHint {
                session: Some("s-edit".into()),
                transcript: Some(transcript),
                ..ModelHint::default()
            };
            assert_eq!(
                resolve_model_with_source("claude", &edit_lookup),
                Some(("claude-sonnet-4-6".into(), ModelSource::SessionCache))
            );

            // Sub-case C: fresh switch without cwd/roots and without global filter writes nothing.
            let no_global_hint = ModelHint {
                model: Some("claude-sonnet-4-6".into()),
                session: Some("s-no-global".into()),
                model_switch: true,
                ..ModelHint::default()
            };
            let no_global_gate =
                ModelGate::with_host("claude", &no_global_hint, quiet_host(), false);
            record_session_model(
                "claude",
                &Invocation::Ignore,
                &no_global_hint,
                &no_global_gate,
            );
            assert!(!session_model::exists("claude", "s-no-global"));
            return;
        }

        run_in_isolated_cache(
            CHILD_CACHE,
            "hooks::model::tests::record_session_model_sets_from_switch_flag_by_event_transition",
            "record-transition",
        );
    }
}
