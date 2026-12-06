//! Per-conversation feedback passed between Antigravity's independent hook processes.

use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::cache_dir::{fnv1a, project_cache_dir, project_cache_path};

/// Pending edit feedback and the last prompt for which the stop hook requested continuation.
pub struct HookFeedback {
    path: PathBuf,
}

#[derive(Default, PartialEq, Eq, Deserialize, Serialize)]
struct State {
    pending: Vec<Entry>,
    continued_for: Option<u64>,
}

/// A queued edit feedback message with the optional config directory that produced it.
#[derive(PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged)]
enum Entry {
    Scoped { message: String, scope: PathBuf },
    Advisory { advisory: String },
    Legacy(String),
}

impl Entry {
    fn scope(&self) -> Option<&Path> {
        match self {
            Self::Scoped { scope, .. } => Some(scope.as_path()),
            Self::Legacy(_) | Self::Advisory { .. } => None,
        }
    }

    fn into_message(self) -> String {
        match self {
            Self::Scoped { message, .. } | Self::Legacy(message) => message,
            Self::Advisory { advisory } => advisory,
        }
    }
}

impl HookFeedback {
    /// Locate the private feedback file for a workspace and conversation.
    pub fn antigravity(root: &Path, conversation: &str) -> io::Result<Self> {
        let directory = project_cache_dir(root).map_err(|e| io::Error::other(e.to_string()))?;
        Ok(Self::in_cache(&directory, conversation))
    }

    /// Read pending scopes in queue order without creating cache files or consuming feedback.
    /// Legacy messages use the primary workspace root.
    pub fn peek_antigravity_scopes(root: &Path, conversation: &str) -> io::Result<Vec<PathBuf>> {
        let directory = project_cache_path(root).map_err(|e| io::Error::other(e.to_string()))?;
        Self::in_cache(&directory, conversation).pending_scopes(root)
    }

    fn in_cache(directory: &Path, conversation: &str) -> Self {
        let key = fnv1a(conversation.as_bytes());
        Self {
            path: directory.join(format!("antigravity-{key:016x}.json")),
        }
    }

    fn pending_scopes(&self, primary_root: &Path) -> io::Result<Vec<PathBuf>> {
        // Writers publish complete snapshots by rename, so readers need no lock.
        let mut scopes = Vec::new();
        for entry in self.read_state()?.pending {
            if matches!(entry, Entry::Advisory { .. }) {
                continue;
            }
            let scope = entry.scope().unwrap_or(primary_root).to_path_buf();
            if !scopes.contains(&scope) {
                scopes.push(scope);
            }
        }
        Ok(scopes)
    }

    /// Queue actionable feedback once per batch, even when several edits happen concurrently.
    pub fn push(&self, message: String) -> io::Result<()> {
        self.push_entry(Entry::Legacy(message))
    }

    /// Queue actionable feedback tagged with the config directory that admitted the edit.
    pub fn push_scoped(&self, message: String, scope: PathBuf) -> io::Result<()> {
        self.push_entry(Entry::Scoped { message, scope })
    }

    /// Queue a shell advisory for delivery independently of check filters.
    pub fn push_advisory(&self, advisory: String) -> io::Result<()> {
        self.push_entry(Entry::Advisory { advisory })
    }

    fn push_entry(&self, entry: Entry) -> io::Result<()> {
        self.update(move |state| {
            if !state.pending.contains(&entry) {
                state.pending.push(entry);
            }
        })
    }

    /// Consume all queued messages that are ready for this model call.
    pub fn take(&self) -> io::Result<Vec<String>> {
        self.take_where(|_| true)
    }

    /// Consume only the queued messages whose originating scope satisfies `allow`, keeping the
    /// remaining entries queued for later. Identical messages across multiple eligible scopes are
    /// combined into one delivered message.
    pub fn take_where(
        &self,
        mut allow: impl FnMut(Option<&Path>) -> bool,
    ) -> io::Result<Vec<String>> {
        if !self.path.try_exists()? {
            return Ok(Vec::new());
        }
        self.update(|state| {
            let mut delivered = Vec::new();
            let mut remaining = Vec::new();
            for entry in std::mem::take(&mut state.pending) {
                if matches!(entry, Entry::Advisory { .. }) || allow(entry.scope()) {
                    let message = entry.into_message();
                    if !delivered.contains(&message) {
                        delivered.push(message);
                    }
                } else {
                    remaining.push(entry);
                }
            }
            state.pending = remaining;
            delivered
        })
    }

    /// Return true once per prompt with unresolved findings. A clean stop resets the guard.
    pub fn claim_continuation(&self, prompt: &str, has_findings: bool) -> io::Result<bool> {
        if !has_findings && !self.path.try_exists()? {
            return Ok(false);
        }
        let prompt_key = fnv1a(prompt.as_bytes());
        self.update(|state| {
            if !has_findings {
                state.continued_for = None;
                false
            } else if state.continued_for == Some(prompt_key) {
                false
            } else {
                state.continued_for = Some(prompt_key);
                true
            }
        })
    }

    fn read_state(&self) -> io::Result<State> {
        match fs::read(&self.path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(State::default()),
            Err(error) => Err(error),
        }
    }

    fn update<T>(&self, change: impl FnOnce(&mut State) -> T) -> io::Result<T> {
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.path.with_extension("lock"))?;
        lock.lock()?;
        let mut state = self.read_state()?;
        let before = serde_json::to_vec(&state)?;
        let result = change(&mut state);
        let after = serde_json::to_vec(&state)?;
        if after != before {
            let tmp = self.path.with_extension("tmp");
            let saved = fs::write(&tmp, after).and_then(|()| fs::rename(&tmp, &self.path));
            if saved.is_err() {
                let _ = fs::remove_file(tmp);
            }
            saved?;
        }
        Ok(result)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn clean_conversations_leave_no_feedback_files() {
        let dir =
            std::env::temp_dir().join(format!("hookah-no-feedback-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let feedback = HookFeedback {
            path: dir.join("messages.json"),
        };
        assert!(!feedback.claim_continuation("prompt", false).unwrap());
        assert!(feedback.take().unwrap().is_empty());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        assert!(feedback.claim_continuation("prompt", true).unwrap());
        assert!(!feedback.claim_continuation("prompt", true).unwrap());
        assert!(!feedback.claim_continuation("prompt", false).unwrap());
        assert!(feedback.claim_continuation("prompt", true).unwrap());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unreadable_state_is_reported_to_the_caller() {
        let dir = std::env::temp_dir().join(format!("hookah-bad-feedback-{}", std::process::id()));
        let feedback = HookFeedback {
            path: dir.join("messages.json"),
        };
        fs::create_dir_all(&feedback.path).unwrap();
        assert!(feedback.take().is_err());
        assert!(feedback.push("message".into()).is_err());
        assert!(feedback.claim_continuation("prompt", true).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn concurrent_writers_deliver_one_copy_of_each_message() {
        let dir = std::env::temp_dir().join(format!("hookah-feedback-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let feedback = HookFeedback {
            path: dir.join("messages.json"),
        };
        std::thread::scope(|scope| {
            let feedback = &feedback;
            for message in ["a", "b", "a"] {
                scope.spawn(move || feedback.push(message.into()).unwrap());
            }
        });
        let mut messages = feedback.take().unwrap();
        messages.sort_unstable();
        assert_eq!(messages, ["a", "b"]);
        assert!(feedback.take().unwrap().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn peek_lists_child_and_legacy_root_scopes_without_consuming_or_locking() {
        let dir = std::env::temp_dir().join(format!("hookah-peek-feedback-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let root = dir.join("workspace");
        let child = root.join("child");
        let feedback = HookFeedback::in_cache(&dir, "conversation");
        assert!(feedback.pending_scopes(&root).unwrap().is_empty());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);

        feedback
            .push_scoped("child edit".into(), child.clone())
            .unwrap();
        feedback.push("legacy edit".into()).unwrap();
        feedback
            .push_scoped("another child edit".into(), child.clone())
            .unwrap();
        let lock = feedback.path.with_extension("lock");
        fs::remove_file(&lock).unwrap();
        let before = fs::read(&feedback.path).unwrap();

        assert_eq!(
            feedback.pending_scopes(&root).unwrap(),
            [child.clone(), root.clone()]
        );
        assert!(!lock.exists());
        assert_eq!(fs::read(&feedback.path).unwrap(), before);

        let delivered = feedback
            .take_where(|scope| scope.unwrap_or(&root) == child)
            .unwrap();
        assert_eq!(delivered, ["child edit", "another child edit"]);
        assert_eq!(feedback.take().unwrap(), ["legacy edit"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn scoped_entries_deliver_only_matching_scopes_and_preserve_others() {
        let dir =
            std::env::temp_dir().join(format!("hookah-scoped-feedback-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let feedback = HookFeedback {
            path: dir.join("messages.json"),
        };
        feedback
            .push_scoped("from-a".into(), PathBuf::from("/root/a"))
            .unwrap();
        feedback
            .push_scoped("from-b".into(), PathBuf::from("/root/b"))
            .unwrap();
        let only_b = feedback
            .take_where(|scope| scope == Some(Path::new("/root/b")))
            .unwrap();
        assert_eq!(only_b, ["from-b"]);
        let remaining = feedback.take().unwrap();
        assert_eq!(remaining, ["from-a"]);

        // Identical text from two distinct scopes is stored separately and delivered to the
        // eligible scope without losing the second scope's copy.
        let same = "hookah reformatted src/lib.rs. Re-read before editing.";
        feedback
            .push_scoped(same.into(), PathBuf::from("/root/a"))
            .unwrap();
        feedback
            .push_scoped(same.into(), PathBuf::from("/root/b"))
            .unwrap();
        let delivered_b = feedback
            .take_where(|scope| scope == Some(Path::new("/root/b")))
            .unwrap();
        assert_eq!(delivered_b, [same]);
        let delivered_a = feedback
            .take_where(|scope| scope == Some(Path::new("/root/a")))
            .unwrap();
        assert_eq!(delivered_a, [same]);

        // When both scopes are eligible at once, identical text is combined once.
        feedback
            .push_scoped(same.into(), PathBuf::from("/root/a"))
            .unwrap();
        feedback
            .push_scoped(same.into(), PathBuf::from("/root/b"))
            .unwrap();
        assert_eq!(feedback.take().unwrap(), [same]);

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn peek_antigravity_scopes_returns_scoped_feedback_and_repeats_without_consuming() {
        const CHILD_CACHE: &str = "HOOKAH_TEST_PEEK_SCOPES_CACHE";
        if let Some(cache) = std::env::var_os(CHILD_CACHE).map(PathBuf::from) {
            // Arrange
            let root = cache.parent().unwrap().join("workspace");
            let scope_alpha = root.join("packages").join("alpha");
            let scope_beta = root.join("packages").join("beta");
            let conversation = "conv-peek-scopes";
            fs::create_dir_all(&root).unwrap();

            assert!(
                HookFeedback::peek_antigravity_scopes(&root, conversation)
                    .unwrap()
                    .is_empty()
            );
            assert!(!cache.exists());

            let feedback = HookFeedback::antigravity(&root, conversation).unwrap();
            feedback
                .push_scoped("alpha finding".into(), scope_alpha.clone())
                .unwrap();
            feedback
                .push_scoped("beta finding".into(), scope_beta.clone())
                .unwrap();

            // Act
            let first = HookFeedback::peek_antigravity_scopes(&root, conversation).unwrap();
            let second = HookFeedback::peek_antigravity_scopes(&root, conversation).unwrap();

            // Assert
            assert_eq!(first, vec![scope_alpha, scope_beta]);
            assert_eq!(second, first);
            assert_eq!(
                feedback.take().unwrap(),
                vec!["alpha finding", "beta finding"]
            );
            assert!(
                HookFeedback::peek_antigravity_scopes(&root, conversation)
                    .unwrap()
                    .is_empty()
            );
            return;
        }

        // Arrange
        let base = std::env::temp_dir().join(format!(
            "hookah-peek-antigravity-scopes-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let cache = base.join("cache");
        let test_name = "store::hook_feedback::tests::peek_antigravity_scopes_returns_scoped_feedback_and_repeats_without_consuming";

        // Act
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name])
            .env(CHILD_CACHE, &cache)
            .env("HOOKAH_CACHE_DIR", &cache)
            .output()
            .unwrap();
        let _ = fs::remove_dir_all(&base);

        // Assert
        assert!(
            output.status.success(),
            "child stdout:\n{}\nchild stderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn push_advisory_delivers_independently_of_scope_filters_and_peeking() {
        let dir =
            std::env::temp_dir().join(format!("hookah-advisory-feedback-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let root = dir.join("workspace");
        let scope = root.join("pkg");
        let feedback = HookFeedback {
            path: dir.join("messages.json"),
        };

        feedback.push_advisory("use rg instead".into()).unwrap();
        feedback.push_advisory("use rg instead".into()).unwrap();
        feedback
            .push_scoped("scoped finding".into(), scope.clone())
            .unwrap();

        assert_eq!(
            feedback.pending_scopes(&root).unwrap(),
            std::slice::from_ref(&scope)
        );
        assert_eq!(feedback.take_where(|_| false).unwrap(), ["use rg instead"]);
        assert_eq!(
            feedback.take_where(|s| s == Some(scope.as_path())).unwrap(),
            ["scoped finding"]
        );
        assert!(feedback.take().unwrap().is_empty());

        fs::remove_dir_all(dir).unwrap();
    }
}
