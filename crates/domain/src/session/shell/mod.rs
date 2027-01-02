//! Detects source edits made through shell commands from their text alone.

mod commands;
mod scripts;
mod tokens;

use std::collections::HashSet;
use std::path::Path;

use crate::path::{display_path, normalize, slashed};

/// The concrete code paths a shell command appears to have written.
#[derive(Debug, PartialEq, Eq)]
pub struct ShellBypass {
    /// Deduplicated paths in encounter order.
    pub files: Vec<String>,
}

/// Identifies supported source paths explicitly targeted by a shell write.
pub fn detect_code_write_bypass(command: &str, cwd: Option<&Path>) -> Option<ShellBypass> {
    let mut seen = HashSet::new();
    let mut files = Vec::new();
    commands::detect(command, 0, &mut |target| {
        if let Some(path) = target_path(target, cwd)
            && seen.insert(path.clone())
        {
            files.push(path);
        }
    });
    (!files.is_empty()).then_some(ShellBypass { files })
}

fn target_path(raw: &str, cwd: Option<&Path>) -> Option<String> {
    if raw.starts_with(['~', '$']) || raw.contains(['*', '?', '[', ']', '$', '\0']) {
        return None;
    }
    let raw = platform_path(raw);
    let raw = raw.as_ref();
    if raw.ends_with('/') {
        return None;
    }
    let path = Path::new(raw);
    let extension = path.extension()?.to_str()?;
    let allowed = [
        "rs", "ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs", "py", "pyi", "java", "php",
        "phtml",
    ];
    if !allowed
        .iter()
        .any(|ext| extension.eq_ignore_ascii_case(ext))
    {
        return None;
    }

    let shown = if let Some(root) = cwd {
        display_path(path, root)
    } else {
        normalize(path)
    };
    let shown = slashed(&shown);
    // Use the full path even if display has made the target relative.
    let device = cwd.map_or_else(|| normalize(path), |cwd| normalize(&cwd.join(path)));
    if device.starts_with("/dev") || raw.starts_with("/dev/") {
        return None;
    }
    Some(shown)
}

fn platform_path(path: &str) -> std::borrow::Cow<'_, str> {
    // A Windows path can appear even when the hook is executing on Unix.
    if cfg!(windows)
        || matches!(path.as_bytes(), [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic())
        || path.starts_with(r"\\")
    {
        path.replace('\\', "/").into()
    } else {
        path.into()
    }
}

/// Formats a one-line model advisory with the corresponding manual check command.
pub fn format_advisory(bypass: &ShellBypass) -> String {
    let files = &bypass.files;
    let label = if files.is_empty() {
        "source files".into()
    } else {
        files
            .iter()
            .take(3)
            .map(|file| one_line(file))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let more = if files.len() > 3 {
        format!(" (+{} more)", files.len() - 3)
    } else {
        String::new()
    };
    let args = if (1..=3).contains(&files.len()) {
        files
            .iter()
            .map(|file| shell_quote(file))
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        "--changed".into()
    };
    format!(
        "[hookah] Caught you dodging the file-edit tool via shell on {label}{more}. Because you bypassed the write tool like a coward, hookah did NOT check your changes. NOW run 'hookah check {args}' BY HAND and fix EVERY SINGLE FINDING yourself. Use the edit tool next time."
    )
}

fn line_character(ch: char) -> bool {
    !ch.is_control() && !matches!(ch, '\u{2028}' | '\u{2029}')
}

fn one_line(path: &str) -> String {
    let mut text = String::new();
    for ch in path.chars() {
        if line_character(ch) {
            text.push(ch);
        } else {
            text.extend(ch.escape_default());
        }
    }
    text
}

fn shell_quote(path: &str) -> String {
    let leading_dash = if path.starts_with('-') { "./" } else { "" };
    if path
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-_./:".contains(&b))
    {
        return format!("{leading_dash}{path}");
    }
    if path.chars().all(line_character) {
        return format!("'{leading_dash}{}'", path.replace('\'', "'\\''"));
    }
    format!("$'{leading_dash}{}'", ansi_quote_body(path))
}

fn ansi_quote_body(path: &str) -> String {
    let mut escaped = String::new();
    for ch in path.chars() {
        match ch {
            '\u{2028}' => escaped.push_str("\\u2028"),
            '\u{2029}' => escaped.push_str("\\u2029"),
            ch if !line_character(ch) || matches!(ch, '\'' | '\\') => {
                escaped.extend(ch.escape_default());
            }
            ch => escaped.push(ch),
        }
    }
    escaped
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn assert_targets(command: &str, expected: &[&str]) {
        let bypass = detect_code_write_bypass(command, None)
            .unwrap_or_else(|| panic!("missed write in {command:?}"));
        assert_eq!(bypass.files, expected, "{command:?}");
    }

    #[test]
    fn scans_shell_writes_and_skips_heredoc_data() {
        for (command, expected) in [
            ("printf hi 1>>src/a.RS", "src/a.RS"),
            ("cat << 'EOF' >a.py\n echo > decoy.rs\nEOF", "a.py"),
            ("cat >a.ts <<-EOF\n\tdata\n\tEOF", "a.ts"),
            ("base64 -d <<< 'data' >a.php", "a.php"),
            ("echo hi >|a.java", "a.java"),
            ("echo hi &>a.tsx", "a.tsx"),
            ("echo hi &>>a.mts", "a.mts"),
            (
                "env A=1 command time sudo nice -n 5 nohup sh -lc 'printf hi > a.js'",
                "a.js",
            ),
            (r"echo hi > a\ b.js", "a b.js"),
        ] {
            assert_targets(command, &[expected]);
        }
        assert_targets(
            "echo x | tee -ai ./a.rs notes.md b.PY; sponge -- c.java && echo > ./a.rs",
            &["a.rs", "b.PY", "c.java"],
        );
        assert_targets("tee a.rs > b.rs c.rs", &["a.rs", "b.rs", "c.rs"]);
    }

    #[test]
    fn shell_groups_preserve_source_targets_and_quoted_parentheses() {
        for command in [
            "(echo hi > a.rs)",
            "{ sed -i 's/a/b/' a.rs; }",
            "if true; then sed -i 's/a/b/' a.rs; fi",
            "if false; then :; elif sed -i 's/a/b/' a.rs; then :; fi",
            "if false; then :; elif false; then :; else ! sed -i 's/a/b/' a.rs; fi",
            "for f in x; do ! tee a.rs; done",
        ] {
            assert_targets(command, &["a.rs"]);
        }
        assert_targets("echo hi > 'name (copy).rs'", &["name (copy).rs"]);
        assert_eq!(
            detect_code_write_bypass("echo '(echo hi > data.rs)'", None),
            None
        );
    }

    #[test]
    fn nested_shell_options_and_stdin_select_script_source() {
        for command in [
            "bash -euo pipefail -c 'echo hi > a.rs'",
            "bash +o pipefail -c 'echo hi > a.rs'",
            "bash -ce 'echo hi > a.rs'",
            "sh -cx 'echo hi > a.rs'",
            "bash -c -o pipefail -- 'echo hi > a.rs'",
            "bash <<'EOF'\necho hi > a.rs\nEOF",
            "sh <<EOF\necho hi > a.rs\nEOF",
            "bash <<< 'echo hi > a.rs'",
            "sh -s -- arg <<EOF\necho hi > a.rs\nEOF",
        ] {
            assert_targets(command, &["a.rs"]);
        }
        for command in [
            "bash reader.sh <<EOF\necho text > decoy.rs\nEOF",
            "bash -c 'cat > readme.md' <<EOF\necho text > decoy.rs\nEOF",
            "bash <<'FIRST' <<< ':'\necho hi > decoy.rs\nFIRST",
            "bash 3<<'EOF' <<< ':'\necho hi > decoy.rs\nEOF",
        ] {
            assert_eq!(detect_code_write_bypass(command, None), None, "{command}");
        }
    }

    #[test]
    fn stream_edits_respect_editor_options_and_shell_input() {
        for command in [
            "ed -s a.rs <<EOF\nw\nq\nEOF",
            "ex -s a.rs <<< w",
            "nvim -s script.keys -c wq a.rs",
            "gawk -iinplace '{print}' a.rs",
            "awk --include=inplace '{print}' a.rs",
            r"printf '1s/a/b/\nw\nq\n' | ed a.rs",
        ] {
            assert_targets(command, &["a.rs"]);
        }
        for command in [
            r"printf '%s' 'w\nq\n' | ed a.rs",
            "printf 'w\\n' | ed a.rs <<< q",
            "printf 'w\\n' | ed a.rs < editor-input.txt",
        ] {
            assert_eq!(detect_code_write_bypass(command, None), None, "{command}");
        }
    }

    #[test]
    fn python_source_handles_keywords_floor_division_and_string_prefixes() {
        for command in [
            r#"python3 -c "open(mode='w', file='a.rs').write('x')""#,
            r#"python3 -c "shutil.copy(dst='a.rs', src='b.py')""#,
            r#"python3 -c "n = 10 // 2; open('a.rs', 'w').write('x')""#,
            r#"python3 -c "open(r'a.rs', 'w')""#,
            r#"python3 -c "open(file=b'a.rs', mode='w')""#,
            r#"python3 -c "open(U'a.rs', 'w')""#,
            "cat <<'PY' | python3\nopen('a.rs', 'w')\nPY",
        ] {
            assert_targets(command, &["a.rs"]);
        }
        assert_targets(
            r#"python3 -c "open(r'C:\repo\a.rs', 'w')""#,
            &["C:/repo/a.rs"],
        );
        for command in [
            "cat <<'PY' | python3 reader.py\nopen('decoy.rs', 'w')\nPY",
            "cat <<'PY' | python3 < reader.py\nopen('decoy.rs', 'w')\nPY",
            r#"python3 -c "print(r'open(a.rs)'); open(u'docs.md', 'w')""#,
            "node <<'JS'\n// fs.writeFile('decoy.rs', 'x')\nfs.writeFile('docs.md', 'x')\nJS",
            "php <<'PHP'\n<?php // file_put_contents('decoy.rs', 'x');\nfile_put_contents('docs.md', 'x'); ?>\nPHP",
        ] {
            assert_eq!(detect_code_write_bypass(command, None), None, "{command}");
        }
    }

    #[test]
    fn identifies_editors_and_their_actual_operands() {
        for command in [
            "sed -i '' 's/a/b/' a.rs",
            "sed -ni.bak -e 's/a/b/p' a.rs",
            "sed --in-place 's/a/b/' a.rs",
            "perl -pi.bak -e 's/a/b/' a.rs",
            "ruby -pi -e 'gsub(/a/, /b/)' a.rs",
            "gawk -i inplace '{print}' a.rs",
            "sd 'a' 'b' a.rs",
            "ruplacer --go 'a' 'b' a.rs",
            "fastmod 'a' 'b' a.rs",
            "comby 'a' 'b' -in-place a.rs",
            "ast-grep -p 'foo()' -r 'bar()' --update-all a.rs",
            "sg -p a -r b -U a.rs",
            "nvim --headless -c 'set noai | wq' a.rs",
            "ex -es a.rs <<< w",
            "ed a.rs <<EOF\nw\nq\nEOF",
        ] {
            assert_targets(command, &["a.rs"]);
        }
    }

    #[test]
    fn identifies_inline_interpreter_write_destinations() {
        for command in [
            "python3 -c \"open('a.rs', mode='r+').write('x')\"",
            "uv run python - <<'PY'\nfrom pathlib import Path\nPath('a.rs').write_text('x')\nPY",
            "python -c \"shutil.copy('original.py', 'a.rs')\"",
            "python3 -c \"os.replace('notes.txt', 'a.rs')\"",
            "node --eval \"fs.promises.writeFile('a.rs', 'body.js')\"",
            "bun -e \"Bun.write('a.rs', 'hi')\"",
            "deno eval \"Deno.writeTextFile('a.rs', 'hi')\"",
            "node <<EOF\nfs.createWriteStream('a.rs')\nEOF",
            "php -r \"file_put_contents('a.rs', 'hi');\"",
            "php <<EOF\n<?php fwrite(fopen('a.rs', 'w'), 'hi'); ?>\nEOF",
            "ruby -e \"File.open('a.rs', 'a') { |f| f.write('hi') }\"",
        ] {
            assert_targets(command, &["a.rs"]);
        }
    }

    #[test]
    fn identifies_destinations_of_file_operations_and_powershell_writers() {
        for command in [
            "cp notes.txt a.rs",
            "mv original.py a.rs",
            "install -m 644 template a.rs",
            "rsync -a template a.rs",
            "dd if=notes.txt of=a.rs",
            "curl --output=a.rs https://example.invalid/notes",
            "wget -Oa.rs https://example.invalid/notes",
            "truncate --size 0 a.rs",
            "patch a.rs fix.diff",
            "patch -p1 <<< $'+++ b/a.rs'",
            "git apply <<'PATCH'\n--- a/a.rs\n+++ b/a.rs\nPATCH",
            "cat <<'PATCH' | git apply\n--- a/a.rs\n+++ b/a.rs\nPATCH",
            "printf '%s\\n' '+++ b/a.rs' | patch -p1",
            "Set-Content -Value 'content.py' -LiteralPath a.rs",
            "'hello' | Out-File -Encoding utf8 a.rs",
            "ac a.rs 'content.py'",
            "[System.IO.File]::WriteAllText('a.rs', 'content.py')",
        ] {
            assert_targets(command, &["a.rs"]);
        }
        assert_targets(
            "cp -t out src/a.rs src/b.py notes.md",
            &["out/a.rs", "out/b.py"],
        );
        assert_targets("mv src/a.rs out/", &["out/a.rs"]);
        assert_targets(r"Set-Content .\src\a.rs body", &["src/a.rs"]);
        assert_targets(
            r"[IO.File]::AppendAllText('C:\repo\a.rs', 'content')",
            &["C:/repo/a.rs"],
        );
    }

    #[test]
    fn ignores_non_code_and_read_only_commands() {
        for command in [
            "ls",
            "cat a.rs | grep foo",
            "cat a.rs > notes.md",
            "cat a.rs > /tmp/out.txt",
            "rg foo a.rs > results.log",
            "echo hi > ~/a.rs",
            "echo hi > $HOME/a.rs",
            "echo hi > src/*.rs",
            "echo hi > src/a?.rs",
            "echo hi > /dev/null",
            "echo hi > /tmp/../dev/foo.rs",
            "echo hi 2>&1 1>&2 >&-",
            "echo hi 2> err.log",
            "echo hi 2> err.rs",
            "echo '> a.rs' # > b.py",
            "printf hi > data.json ; echo hi > design.svg",
            "tee config.toml book.rst compose.yaml schema.xml index.html theme.css query.sql test.sh",
            "cat <<EOF > README.md\n echo a > a.rs\nEOF",
            "sed -i '' 's/a/b/' docs/guide.md",
            "sed 's/a/b/' a.rs",
            "ruplacer 'a' 'b' a.rs",
            "comby a b -i -match-only a.rs",
            "fastmod --extensions rs 'find' 'literal.rs' README.md",
            "Out-File -InputObject a.rs README.md",
            "sd --preview 'a' 'b' a.rs",
            "ast-grep -p a a.rs",
            "cp a.rs LICENSE",
            "mv a.rs README.md",
            "patch --dry-run a.rs fix.diff",
            "git apply --check <<EOF\n+++ b/a.rs\nEOF",
            "python -c \"open('a.rs').read(); open('notes.txt', 'w').write('a.rs')\"",
            "python script.py -c \"open('a.rs', 'w')\"",
            "node script.js --eval \"fs.writeFile('a.rs', 'x')\"",
            "curl -H '-o header.rs' -o response.json https://example.invalid",
            "vim -c 'w docs.md' a.rs",
            "Set-Content -Path a.rs -Value test -WhatIf",
            "rsync -an template a.rs",
            "node -e \"fs.readFileSync('source.rs'); fs.writeFileSync('notes.txt', 'body.rs')\"",
            "node -e \"console.log(\\\"writeFile('a.rs', 'body')\\\")\"",
            "cargo fmt",
            "prettier --write a.ts",
            "ruff format a.py",
            "eslint --fix a.ts",
        ] {
            assert_eq!(detect_code_write_bypass(command, None), None, "{command}");
        }
        for op in [
            "checkout",
            "switch",
            "merge",
            "rebase",
            "cherry-pick",
            "pull",
            "fetch",
            "restore",
            "stash",
            "reset",
            "diff",
            "show",
            "status",
            "log",
            "add",
            "commit",
            "clone",
            "worktree",
        ] {
            assert_eq!(
                detect_code_write_bypass(&format!("git {op} a.rs"), None),
                None,
                "{op}"
            );
        }
    }

    #[test]
    fn checks_only_the_supported_source_extensions() {
        for extension in [
            "RS", "ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs", "py", "pyi", "java", "php",
            "phtml",
        ] {
            let path = format!("file.{extension}");
            assert_targets(&format!("echo x > {path}"), &[&path]);
        }
        for path in [
            "readme.md",
            "notes.txt",
            "readme.rst",
            "guide.adoc",
            "f.json",
            "c.toml",
            "x.yaml",
            "x.yml",
            "x.xml",
            "x.html",
            "x.css",
            "x.sql",
            "x.sh",
            "build.log",
            "c.lock",
            "x.csv",
            "logo.svg",
            "image.png",
            "Dockerfile",
            "Makefile",
            "LICENSE",
            "/dev/null",
            "/dev/stdout",
            "/dev/stderr",
            "/dev/tty",
        ] {
            assert_eq!(
                detect_code_write_bypass(&format!("echo x > {path}"), None),
                None,
                "{path}"
            );
        }
    }

    #[test]
    fn normalizes_against_working_directory() {
        let cwd = if cfg!(windows) { "C:/repo" } else { "/repo" };
        let command = format!("echo > {cwd}/src/../a.rs; tee ./a.rs");
        assert_eq!(
            detect_code_write_bypass(&command, Some(Path::new(cwd)))
                .unwrap()
                .files,
            ["a.rs"],
        );
    }

    #[test]
    fn advisory_is_one_line_and_caps_the_list() {
        let msg = format_advisory(&ShellBypass {
            files: vec!["a.rs".into()],
        });
        assert_eq!(
            msg,
            "[hookah] Caught you dodging the file-edit tool via shell on a.rs. Because you bypassed the write tool like a coward, hookah did NOT check your changes. NOW run 'hookah check a.rs' BY HAND and fix EVERY SINGLE FINDING yourself. Use the edit tool next time."
        );
        assert!(!msg.contains('\n'));

        let mut bypass = ShellBypass {
            files: vec!["a b.rs".into(), "c.py".into(), "d.js".into()],
        };
        let msg = format_advisory(&bypass);
        assert!(msg.contains("on a b.rs, c.py, d.js."));
        assert!(msg.contains("run 'hookah check 'a b.rs' c.py d.js' BY HAND"));
        assert!(!msg.contains('\n'));

        bypass.files.push("one\ntwo.java".into());
        let msg = format_advisory(&bypass);
        assert!(msg.contains("on a b.rs, c.py, d.js (+1 more)."));
        assert!(msg.contains("run 'hookah check --changed' BY HAND"));
        assert!(!msg.contains('\n'));

        let msg = format_advisory(&ShellBypass {
            files: vec!["one\ntwo.java".into()],
        });
        assert!(!msg.contains('\n'));
        assert!(msg.contains("one\\ntwo.java"));

        let msg = format_advisory(&ShellBypass {
            files: vec!["café\n\"a\"'\\b.rs".into()],
        });
        assert!(!msg.contains('\n'));
        assert!(msg.contains(r#"run 'hookah check $'café\n"a"\'\\b.rs'' BY HAND"#));
    }
}
