//! Compilation database discovery, command decoding, driver sanitization, and header-to-TU mapping.

pub(crate) mod database;
pub(crate) mod driver;
pub(crate) mod headers;

use std::iter::Peekable;
use std::str::Chars;

use hookah_application::error::PortError;

/// Decodes a `compile_commands.json` `command` string without invoking a shell.
pub(crate) fn parse_command_string(cmd: &str) -> Result<Vec<String>, PortError> {
    parse_command_string_for(cmd, cfg!(windows))
}

/// Decodes a `compile_commands.json` `command` string using explicit host platform rules.
pub(crate) fn parse_command_string_for(
    cmd: &str,
    windows_host: bool,
) -> Result<Vec<String>, PortError> {
    if windows_host || looks_like_windows_command(cmd) {
        parse_windows_command(cmd)
    } else {
        parse_posix_command(cmd)
    }
}

pub(crate) fn has_windows_drive(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn is_shell_ascii_whitespace(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\r' | '\n')
}

fn looks_like_windows_command(cmd: &str) -> bool {
    let trimmed = cmd.trim_start_matches(is_shell_ascii_whitespace);
    let first = trimmed
        .strip_prefix('"')
        .and_then(|rest| rest.split('"').next())
        .unwrap_or_else(|| {
            trimmed
                .split(is_shell_ascii_whitespace)
                .next()
                .unwrap_or_default()
        });
    let lower = first.to_ascii_lowercase();
    if has_windows_drive(first)
        || first.starts_with(r"\\")
        || lower.ends_with(".exe")
        || lower.ends_with(".cmd")
        || lower.ends_with(".bat")
    {
        return true;
    }
    first.contains('\\')
        && !first.starts_with('/')
        && !first.contains('/')
        && !first.ends_with('\\')
}

#[derive(Default)]
struct PosixState {
    args: Vec<String>,
    current: String,
    in_token: bool,
    in_single: bool,
    in_double: bool,
}

impl PosixState {
    fn step(&mut self, ch: char, chars: &mut Peekable<Chars<'_>>) {
        if self.in_single {
            self.step_single(ch);
        } else if self.in_double {
            self.step_double(ch, chars);
        } else {
            self.step_unquoted(ch, chars);
        }
    }

    fn step_single(&mut self, ch: char) {
        if ch == '\'' {
            self.in_single = false;
        } else {
            self.current.push(ch);
        }
    }

    fn step_double(&mut self, ch: char, chars: &mut Peekable<Chars<'_>>) {
        if ch == '"' {
            self.in_double = false;
        } else if ch == '\\' {
            push_double_escape(&mut self.current, chars);
        } else {
            self.current.push(ch);
        }
    }

    fn step_unquoted(&mut self, ch: char, chars: &mut Peekable<Chars<'_>>) {
        match ch {
            '\'' => {
                self.in_single = true;
                self.in_token = true;
            }
            '"' => {
                self.in_double = true;
                self.in_token = true;
            }
            '\\' => self.step_unquoted_escape(chars),
            c if is_shell_ascii_whitespace(c) => self.flush(),
            other => {
                self.in_token = true;
                self.current.push(other);
            }
        }
    }

    fn step_unquoted_escape(&mut self, chars: &mut Peekable<Chars<'_>>) {
        match chars.peek().copied() {
            Some('\n') => {
                chars.next();
            }
            Some('\r') => {
                let mut look = chars.clone();
                look.next();
                if look.peek() == Some(&'\n') {
                    chars.next();
                    chars.next();
                } else {
                    chars.next();
                    self.in_token = true;
                    self.current.push('\r');
                }
            }
            Some(next) => {
                chars.next();
                self.in_token = true;
                self.current.push(next);
            }
            None => {
                self.in_token = true;
                self.current.push('\\');
            }
        }
    }

    fn flush(&mut self) {
        if self.in_token {
            self.args.push(std::mem::take(&mut self.current));
            self.in_token = false;
        }
    }
}

fn push_double_escape(current: &mut String, chars: &mut Peekable<Chars<'_>>) {
    match chars.peek().copied() {
        Some(next @ ('"' | '\\' | '$' | '`' | '\n')) => {
            chars.next();
            if next != '\n' {
                current.push(next);
            }
        }
        _ => current.push('\\'),
    }
}

/// Decodes a POSIX-quoted `command` string (single quotes, double quotes, backslash escapes).
pub(crate) fn parse_posix_command(cmd: &str) -> Result<Vec<String>, PortError> {
    let mut state = PosixState::default();
    let mut chars = cmd.chars().peekable();
    while let Some(ch) = chars.next() {
        state.step(ch, &mut chars);
    }
    if state.in_single || state.in_double {
        return Err(PortError::new(
            "unterminated quote in compile_commands.json command",
        ));
    }
    state.flush();
    Ok(state.args)
}

#[derive(Default)]
struct WinState {
    args: Vec<String>,
    current: String,
    in_token: bool,
    in_quotes: bool,
}

impl WinState {
    fn step(&mut self, ch: char, chars: &mut Peekable<Chars<'_>>) {
        match ch {
            '\\' => self.step_backslash(chars),
            '"' => self.step_quote(chars),
            c if is_shell_ascii_whitespace(c) && !self.in_quotes => self.flush(),
            other => {
                self.in_token = true;
                self.current.push(other);
            }
        }
    }

    fn step_backslash(&mut self, chars: &mut Peekable<Chars<'_>>) {
        self.in_token = true;
        let mut slashes = 1usize;
        while chars.next_if_eq(&'\\').is_some() {
            slashes += 1;
        }
        if chars.peek() == Some(&'"') {
            self.current.extend(std::iter::repeat_n('\\', slashes / 2));
            if slashes % 2 == 1 {
                chars.next();
                self.current.push('"');
            }
        } else {
            self.current.extend(std::iter::repeat_n('\\', slashes));
        }
    }

    fn step_quote(&mut self, chars: &mut Peekable<Chars<'_>>) {
        self.in_token = true;
        if self.in_quotes && chars.peek() == Some(&'"') {
            chars.next();
            self.current.push('"');
        } else {
            self.in_quotes = !self.in_quotes;
        }
    }

    fn flush(&mut self) {
        if self.in_token {
            self.args.push(std::mem::take(&mut self.current));
            self.in_token = false;
        }
    }
}

/// Decodes a Windows `CommandLineToArgvW`-style `command` string.
pub(crate) fn parse_windows_command(cmd: &str) -> Result<Vec<String>, PortError> {
    let mut state = WinState::default();
    let mut chars = cmd.chars().peekable();
    while let Some(ch) = chars.next() {
        state.step(ch, &mut chars);
    }
    if state.in_quotes {
        return Err(PortError::new(
            "unterminated quote in Windows compile_commands.json command",
        ));
    }
    state.flush();
    Ok(state.args)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn parse_posix_command_handles_quotes_and_escapes() {
        let cmd = r#"clang++ -I"my path/include" -DMSG='hello world' -DQUOTE=\"x\" src/a\ b.cpp"#;

        let args = parse_posix_command(cmd).unwrap();

        assert_eq!(
            args,
            vec![
                "clang++",
                "-Imy path/include",
                "-DMSG=hello world",
                r#"-DQUOTE="x""#,
                "src/a b.cpp",
            ]
        );
    }

    #[test]
    fn parse_posix_command_rejects_unterminated_quote() {
        let result = parse_posix_command(r#"clang++ -I"unterminated src/a.cpp"#);

        assert!(result.is_err());
    }

    #[test]
    fn parse_windows_command_preserves_backslashes_and_decodes_quotes() {
        let cmd = r#""C:\Program Files\LLVM\bin\clang++.exe" -IC:\proj\include -DNAME=\"hi\" C:\proj\src\foo.cpp"#;

        let args = parse_windows_command(cmd).unwrap();

        assert_eq!(
            args,
            vec![
                r"C:\Program Files\LLVM\bin\clang++.exe",
                r"-IC:\proj\include",
                r#"-DNAME="hi""#,
                r"C:\proj\src\foo.cpp",
            ]
        );
    }

    #[test]
    fn parse_windows_command_rejects_unterminated_quote() {
        let result = parse_windows_command(r#""C:\LLVM\clang++.exe src\foo.cpp"#);

        assert!(result.is_err());
    }

    #[test]
    fn parse_command_string_dispatches_windows_drive_exe_and_backslash_commands() {
        let by_drive =
            parse_command_string_for(r#"C:/LLVM/clang++ C:\proj\src\a.cpp"#, false).unwrap();
        let by_exe = parse_command_string_for(r#"clang++.exe C:\proj\src\b.cpp"#, false).unwrap();
        let by_slash =
            parse_command_string_for(r#"tools\clang++ C:\proj\src\c.cpp"#, false).unwrap();
        let win_host = parse_command_string_for(r#"clang++ C:\proj\src\d.cpp"#, true).unwrap();

        assert_eq!(by_drive, vec!["C:/LLVM/clang++", r"C:\proj\src\a.cpp"]);
        assert_eq!(by_exe, vec!["clang++.exe", r"C:\proj\src\b.cpp"]);
        assert_eq!(by_slash, vec![r"tools\clang++", r"C:\proj\src\c.cpp"]);
        assert_eq!(win_host, vec!["clang++", r"C:\proj\src\d.cpp"]);
    }

    #[test]
    fn parse_command_string_uses_posix_rules_for_unix_escaped_paths_and_continuations() {
        let unix = parse_command_string_for(r#"clang++ src/a\ b.cpp"#, false).unwrap();
        let escaped_prog =
            parse_command_string_for(r#"/opt/test\ toolchain/clang++ -c a.cpp"#, false).unwrap();
        let quoted_prog =
            parse_command_string_for(r#""/opt/test toolchain/clang++" -c a.cpp"#, false).unwrap();
        let continued = parse_posix_command("clang++ \\\n-c \\\r\na.cpp").unwrap();
        let short = parse_command_string_for(r#"a src/x\ y.cpp"#, false).unwrap();
        let digit_colon = parse_command_string_for(r#"1:cc src/z\ w.cpp"#, false).unwrap();

        assert_eq!(unix, vec!["clang++", "src/a b.cpp"]);
        assert_eq!(
            escaped_prog,
            vec!["/opt/test toolchain/clang++", "-c", "a.cpp"]
        );
        assert_eq!(escaped_prog, quoted_prog);
        assert_eq!(continued, vec!["clang++", "-c", "a.cpp"]);
        assert_eq!(short, vec!["a", "src/x y.cpp"]);
        assert_eq!(digit_colon, vec!["1:cc", "src/z w.cpp"]);
    }

    #[test]
    fn parse_posix_command_decodes_double_quoted_escapes_and_preserves_other_backslashes() {
        let cmd = concat!(
            r#"clang++ -DMSG="a\"b\\c\$d\`e" "#,
            "\"line1\\\nline2\" ",
            r#"-DLIT="\n""#,
        );

        let args = parse_posix_command(cmd).unwrap();

        assert_eq!(
            args,
            vec!["clang++", r#"-DMSG=a"b\c$d`e"#, "line1line2", r"-DLIT=\n"]
        );
    }

    #[test]
    fn batch_wrappers_preserve_unc_paths_and_backslash_runs() {
        for wrapper in ["cc.CMD", "cc.bat"] {
            let cmd = format!(r#"{wrapper} \\share\src\a.cpp "dir\\" a\\\"b end\\"#);
            assert_eq!(
                parse_command_string_for(&cmd, false).unwrap(),
                [wrapper, r"\\share\src\a.cpp", r"dir\", r#"a\"b"#, r"end\\"]
            );
        }
    }
}
