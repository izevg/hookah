//! Keep user project rules that can still match descendants of a workspace.
use super::super::expand::{
    CompiledPattern, Context, expand, matches, matches_against_segs, may_match_tree, normalize_cow,
};
use super::super::{Host, ProjectEnv, file, text};
use hookah_domain::model::ModelFilter;
use std::path::Path;

#[derive(Default)]
pub(in crate::config::env) struct Unpruned {
    static_patterns: Vec<CompiledPattern>,
    dynamic_patterns: Vec<String>,
    rule_sources: Vec<String>,
}

fn dynamic(path: &str) -> bool {
    path.contains("{root}") || path.contains("{git_root}")
}

impl Unpruned {
    pub(super) fn for_root(
        dir: &Path,
        resolved: &ProjectEnv,
        host: &Host,
        home: Option<&str>,
        parsed: &file::ConfigFile,
        user_text: &str,
    ) -> Self {
        let mut unpruned = Self::default();
        let dir_text = text(dir);
        let (root_text, git_text) = (text(&resolved.root), text(&resolved.git_root));
        let ctx = Context {
            home,
            root: &root_text,
            git_root: &git_text,
            var: &*host.var,
        };

        let any_dynamic = parsed.project.iter().any(|s| dynamic(&s.path));
        for section in &parsed.project {
            let restricted = section
                .models
                .as_ref()
                .is_some_and(|list| !ModelFilter::from_patterns(list.iter().cloned()).is_all());
            if !restricted {
                continue;
            }
            unpruned
                .rule_sources
                .push(format!("{user_text} [[project]] path = {:?}", section.path));

            if dynamic(&section.path) {
                unpruned.dynamic_patterns.push(section.path.clone());
                continue;
            }
            let expanded = expand(&section.path, &ctx);
            // Ignore static sections that cannot match `dir` or any descendant of `dir`, and
            // static sections that already matched `resolved.root` (since `resolved` stayed
            // `All`, a later static section matching `resolved.root` overrode them for the
            // whole subtree).
            if !may_match_tree(&expanded, &dir_text, host.windows) {
                continue;
            }
            let already_overridden_at_root =
                !any_dynamic && matches(&expanded, &root_text, host.windows);
            if !already_overridden_at_root {
                unpruned
                    .static_patterns
                    .push(CompiledPattern::new(&expanded, host.windows));
            }
        }

        unpruned
    }

    pub(super) fn has_dynamic(&self) -> bool {
        !self.dynamic_patterns.is_empty()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.static_patterns.is_empty() && self.dynamic_patterns.is_empty()
    }

    pub(super) fn allows_static(&self, sub: &Path, windows: bool) -> bool {
        if self.static_patterns.is_empty() {
            return false;
        }
        let sub_text = sub.to_string_lossy();
        let norm = normalize_cow(&sub_text, windows);
        let segs: Vec<&str> = norm.split('/').collect();
        self.static_patterns
            .iter()
            .any(|p| p.may_match_tree_segs(&segs))
    }

    pub(super) fn matches_unmarked(&self, dir: &Path, home: Option<&str>, host: &Host) -> bool {
        if self.is_empty() {
            return false;
        }
        let dir_text = dir.to_string_lossy();
        let norm = normalize_cow(&dir_text, host.windows);
        let segs: Vec<&str> = norm.split('/').collect();
        if self.static_patterns.iter().any(|p| p.matches_segs(&segs)) {
            return true;
        }
        if self.dynamic_patterns.is_empty() {
            return false;
        }
        let ctx = Context {
            home,
            root: &dir_text,
            git_root: &dir_text,
            var: &*host.var,
        };
        self.dynamic_patterns
            .iter()
            .any(|raw| matches_against_segs(&expand(raw, &ctx), &segs, host.windows))
    }

    pub(super) fn matches_rule_source(&self, source: Option<&str>) -> bool {
        source.is_some_and(|s| self.rule_sources.iter().any(|rs| rs == s))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pruning_discards_overridden_and_unreachable_static_rules() -> Result<(), String> {
        let host = Host {
            windows: false,
            var: Box::new(|_| None),
        };
        let project = ProjectEnv {
            root: "/repo".into(),
            git_root: "/repo".into(),
            ..Default::default()
        };
        let rules =
            |config| Unpruned::for_root(&project.root, &project, &host, None, config, "user.toml");
        let config = file::parse(
            r#"
            [[project]]
            path = "/repo"
            models = ["restricted"]
            [[project]]
            path = "/repo"
            models = ["*"]
            [[project]]
            path = "/other"
            models = []
        "#,
        )?;

        let overridden = rules(&config);

        assert!(overridden.is_empty());
        assert!(!overridden.has_dynamic());
        assert!(!overridden.allows_static(Path::new("/repo"), false));
        assert!(overridden.matches_rule_source(Some(r#"user.toml [[project]] path = "/repo""#)));
        assert!(!overridden.matches_rule_source(None));
        Ok(())
    }

    #[test]
    fn root_placeholders_are_dynamic_even_when_only_one_kind_is_used() {
        for path in ["{root}/lib", "{git_root}/app"] {
            assert!(dynamic(path));
        }
        assert!(!dynamic("/repo/lib"));
    }
}
