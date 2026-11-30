//! Model selection rules for agent hooks.
//!
//! `hookah` hooks run for every model by default ([`ModelFilter::All`]). When the configuration
//! restricts hooks to specific models ([`ModelFilter::Only`]), a hook runs only if the harness
//! reports a model matching at least one configured pattern.
//!
//! Patterns are matched ASCII case-insensitively with `*` (any run of characters) and `?` (any
//! single character). A pattern without `/` matches either the full identifier or the bare model
//! name after the last `/` (so `claude-sonnet-*` matches both `claude-sonnet-4-6` and
//! `anthropic/claude-sonnet-4-6`). A pattern containing `/` matches the full identifier only.

/// Which AI models `hookah` hooks should run for.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ModelFilter {
    /// Run for every model, including harnesses that do not report one.
    #[default]
    All,
    /// Run only when the reported model matches at least one pattern. An empty list matches none.
    Only(Vec<String>),
}

/// The outcome and reason of evaluating a [`ModelFilter`] against a reported model identifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelDecision {
    /// No model restriction is configured (`ModelFilter::All`).
    AllowAll,
    /// The reported model matched this configured pattern.
    AllowMatch {
        /// The first configured pattern that matched.
        pattern: String,
    },
    /// Hooks are explicitly disabled (`models = []`).
    SkipDisabled,
    /// A restriction is active, but the hook reported no model identifier.
    SkipMissing,
    /// A restriction is active and none of the configured patterns matched.
    SkipMismatch,
}

impl ModelDecision {
    /// True when the hook invocation should run.
    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::AllowAll | Self::AllowMatch { .. })
    }
}

impl ModelFilter {
    /// Builds a filter from raw configured patterns.
    ///
    /// Leading and trailing whitespace is trimmed, empty entries are dropped, and duplicates are
    /// removed while preserving order. Any `"*"` entry means [`ModelFilter::All`].
    pub fn from_patterns(patterns: impl IntoIterator<Item = String>) -> Self {
        let mut cleaned = Vec::new();
        for raw in patterns {
            let trimmed = raw.trim();
            if trimmed == "*" {
                return Self::All;
            }
            if !trimmed.is_empty() && !cleaned.iter().any(|existing| existing == trimmed) {
                cleaned.push(trimmed.to_owned());
            }
        }
        Self::Only(cleaned)
    }

    /// True when no model restriction is in effect.
    pub fn is_all(&self) -> bool {
        matches!(self, Self::All)
    }

    /// True when the filter explicitly excludes every model (`models = []`).
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Only(patterns) if patterns.is_empty())
    }

    /// The configured patterns, or `None` when every model is allowed.
    pub fn patterns(&self) -> Option<&[String]> {
        match self {
            Self::All => None,
            Self::Only(patterns) => Some(patterns),
        }
    }

    /// Evaluates whether a hook invocation with the reported `model` should run, and why.
    pub fn decide(&self, model: Option<&str>) -> ModelDecision {
        match self {
            Self::All => ModelDecision::AllowAll,
            Self::Only(patterns) if patterns.is_empty() => ModelDecision::SkipDisabled,
            Self::Only(patterns) => {
                let Some(model) = model.map(str::trim).filter(|m| !m.is_empty()) else {
                    return ModelDecision::SkipMissing;
                };
                match patterns
                    .iter()
                    .find(|pattern| model_matches(pattern, model))
                {
                    Some(pattern) => ModelDecision::AllowMatch {
                        pattern: pattern.clone(),
                    },
                    None => ModelDecision::SkipMismatch,
                }
            }
        }
    }

    /// Whether a hook invocation with the reported `model` should run.
    pub fn allows(&self, model: Option<&str>) -> bool {
        self.decide(model).is_allowed()
    }
}

/// Whether `model` matches `pattern`.
///
/// Matching is ASCII case-insensitive. `*` matches any sequence of characters and `?` matches any
/// single character. A pattern without `/` matches either the full model string or the bare model
/// name after the last `/`; a pattern with `/` matches the full string only.
pub fn model_matches(pattern: &str, model: &str) -> bool {
    let pattern = pattern.trim().to_ascii_lowercase();
    let model = model.trim().to_ascii_lowercase();
    if pattern.is_empty() || model.is_empty() {
        return false;
    }
    if pattern.contains('/') {
        return wildcard_match(&pattern, &model);
    }
    wildcard_match(&pattern, &model)
        || model
            .rsplit_once('/')
            .is_some_and(|(_, bare)| !bare.is_empty() && wildcard_match(&pattern, bare))
}

/// Iterative glob matcher supporting `*` and `?` in linear/quadratic worst-case time.
fn wildcard_match(pattern: &str, text: &str) -> bool {
    let mut pat = pattern.chars();
    let mut txt = text.chars();
    let mut star: Option<(std::str::Chars<'_>, std::str::Chars<'_>)> = None;

    while let Some(tc) = txt.clone().next() {
        match pat.clone().next() {
            Some('*') => {
                pat.next();
                star = Some((pat.clone(), txt.clone()));
            }
            Some(pc) if pc == '?' || pc == tc => {
                pat.next();
                txt.next();
            }
            _ => {
                let Some((star_pat, star_txt)) = &mut star else {
                    return false;
                };
                star_txt.next();
                pat = star_pat.clone();
                txt = star_txt.clone();
            }
        }
    }
    pat.all(|c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_filter_allows_everything_including_unknown_models() {
        let filter = ModelFilter::default();
        assert!(filter.is_all());
        assert!(!filter.is_empty());
        assert_eq!(filter.patterns(), None);
        assert!(filter.allows(None));
        assert!(filter.allows(Some("")));
        assert!(filter.allows(Some("claude-sonnet-4-6")));
    }

    #[test]
    fn wildcard_star_pattern_collapses_to_all() {
        let filter = ModelFilter::from_patterns(["gpt-5".into(), " * ".into()]);
        assert_eq!(filter, ModelFilter::All);
        assert!(filter.allows(None));
    }

    #[test]
    fn empty_only_filter_matches_nothing() {
        let filter = ModelFilter::from_patterns(Vec::<String>::new());
        assert!(!filter.is_all());
        assert!(filter.is_empty());
        assert_eq!(filter.patterns(), Some(&[][..]));
        assert!(!filter.allows(None));
        assert!(!filter.allows(Some("gpt-5")));
    }

    #[test]
    fn only_filter_skips_unknown_or_blank_models() {
        let filter = ModelFilter::from_patterns(["gpt-5*".into()]);
        assert!(!filter.is_all());
        assert!(!filter.is_empty());
        assert!(!filter.allows(None));
        assert!(!filter.allows(Some("")));
        assert!(!filter.allows(Some("   ")));
        assert!(filter.allows(Some("gpt-5")));
    }

    #[test]
    fn trims_and_deduplicates_patterns_in_order() {
        let filter = ModelFilter::from_patterns([
            " gpt-5 ".into(),
            "".into(),
            "claude-sonnet-*".into(),
            "gpt-5".into(),
        ]);
        assert_eq!(
            filter,
            ModelFilter::Only(vec!["gpt-5".into(), "claude-sonnet-*".into()])
        );
    }

    #[test]
    fn exact_case_insensitive_and_wildcard_matching() {
        assert!(model_matches("gpt-5", "gpt-5"));
        assert!(model_matches("gpt-5", "GPT-5"));
        assert!(!model_matches("gpt-5", "gpt-5.4"));
        assert!(model_matches("gpt-5*", "gpt-5"));
        assert!(model_matches("gpt-5*", "gpt-5.3-codex"));
        assert!(model_matches("o?-mini", "o4-mini"));
        assert!(!model_matches("o?-mini", "o40-mini"));
        assert!(model_matches("*opus*", "claude-opus-4-6"));
        assert!(!model_matches("", "gpt-5"));
        assert!(!model_matches("gpt-5", ""));
    }

    #[test]
    fn bare_patterns_match_provider_prefixed_models_and_provider_patterns_stay_scoped() {
        assert!(model_matches(
            "claude-sonnet-*",
            "anthropic/claude-sonnet-4-6"
        ));
        assert!(model_matches(
            "claude-sonnet-4-6",
            "openrouter/anthropic/claude-sonnet-4-6"
        ));
        assert!(model_matches(
            "anthropic/claude-sonnet-*",
            "anthropic/claude-sonnet-4-6"
        ));
        assert!(!model_matches(
            "anthropic/claude-sonnet-*",
            "openai/claude-sonnet-4-6"
        ));
        assert!(!model_matches(
            "anthropic/claude-sonnet-*",
            "claude-sonnet-4-6"
        ));
        assert!(model_matches("anthropic/*", "anthropic/claude-opus-4-6"));
    }

    #[test]
    fn blank_boundaries_and_nonmatching_bare_patterns_return_false() {
        // Arrange / Act / Assert: blank pattern or blank model never matches, even with `*`.
        assert!(!model_matches("*", ""));
        assert!(!model_matches("*", "   "));
        assert!(!model_matches("", "gpt-5"));
        assert!(!model_matches("   ", "gpt-5"));

        // Nonmatching bare patterns must not match provider-qualified model identifiers.
        assert!(!model_matches("gpt-5*", "anthropic/claude-opus-4-6"));
        assert!(!model_matches(
            "claude-sonnet-*",
            "anthropic/claude-opus-4-6"
        ));
        assert!(!model_matches("claude-sonnet-*", "anthropic/"));
    }

    #[test]
    fn repeated_stars_do_not_backtrack_exponentially() {
        let pat = "*a*a*a*a*a*a*a*a*a*a*b";
        let text = "a".repeat(64);
        assert!(!model_matches(pat, &text));
    }

    #[test]
    fn wildcard_star_matches_literal_star_in_text() {
        assert!(model_matches("a*b", "a*xb"));
        assert!(model_matches("a*b", "ab"));
        assert!(!model_matches("a*b", "a*xc"));
    }

    #[test]
    fn wildcard_handles_unicode_consecutive_stars_and_trailing_stars() {
        // Multi-byte Unicode scalar values match `?` as one character and `*` across runs.
        assert!(model_matches("m?del", "mödel"));
        assert!(!model_matches("m??del", "mödel"));
        assert!(model_matches("*🚀*", "gpt-5-🚀-beta"));
        assert!(!model_matches("é*", "Éx"));

        // Consecutive, leading, and trailing stars preserve exact matching boundaries.
        assert!(model_matches("a***b", "ab"));
        assert!(model_matches("a***b", "axxxb"));
        assert!(model_matches("gpt-5***", "gpt-5"));
        assert!(model_matches("***", "gpt-5"));
        assert!(!model_matches("a*?", "a"));
        assert!(model_matches("a*?", "ab"));
        assert!(model_matches("?", "a"));
        assert!(!model_matches("?", "ab"));
        assert!(model_matches("a*b", "a*b*b"));
    }

    #[test]
    fn decide_reports_exact_reason_for_allow_and_skip() {
        assert_eq!(ModelFilter::All.decide(None), ModelDecision::AllowAll);
        assert_eq!(
            ModelFilter::Only(vec![]).decide(Some("gpt-5")),
            ModelDecision::SkipDisabled
        );
        let filter = ModelFilter::from_patterns(["claude-sonnet-*".into(), "gpt-5*".into()]);
        assert_eq!(filter.decide(None), ModelDecision::SkipMissing);
        assert_eq!(filter.decide(Some("  ")), ModelDecision::SkipMissing);
        assert_eq!(
            filter.decide(Some("anthropic/claude-sonnet-4-6")),
            ModelDecision::AllowMatch {
                pattern: "claude-sonnet-*".into()
            }
        );
        assert_eq!(
            filter.decide(Some("claude-opus-4-6")),
            ModelDecision::SkipMismatch
        );
    }
}
