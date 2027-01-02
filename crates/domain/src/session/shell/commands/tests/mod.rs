use super::*;

fn detected(command: &str) -> Vec<String> {
    detected_at(command, 0)
}

fn detected_at(command: &str, depth: usize) -> Vec<String> {
    let mut found = Vec::new();
    detect(command, depth, &mut |path| found.push(path.to_owned()));
    found
}

fn cow_args<'a>(args: &[&'a str]) -> Vec<Cow<'a, str>> {
    args.iter().copied().map(Cow::Borrowed).collect()
}

#[test]
fn redirections_interleave_with_command_targets_in_encounter_order() {
    assert_eq!(
        detected("tee a.rs b.rs > c.rs d.rs"),
        ["a.rs", "b.rs", "c.rs", "d.rs"]
    );
    assert_eq!(detected("tee > a.rs b.rs"), ["a.rs", "b.rs"]);
    assert_eq!(detected("> a.rs tee b.rs"), ["a.rs", "b.rs"]);
}

#[test]
fn shell_recursion_stops_at_max_depth() {
    assert!(detected_at("sh -c 'echo hi > a.rs'", MAX_SHELL_DEPTH - 1).is_empty());
    assert_eq!(
        detected_at("sh -c 'echo hi > a.rs'", MAX_SHELL_DEPTH - 2),
        ["a.rs"]
    );
}

#[test]
fn versioned_python_command_is_recognized() {
    assert_eq!(detected(r#"python3.12 -c "open('a.rs', 'w')""#), ["a.rs"]);
}

#[test]
fn pipeline_output_forwards_echo_and_printf_only_across_unredirected_pipes() {
    assert_eq!(detected("echo 'w' | ed a.rs"), ["a.rs"]);
    assert!(detected("echo 'w'; ed a.rs").is_empty());
    assert_eq!(detected("echo 'w' > out.txt | ed a.rs"), ["out.txt"]);
    assert_eq!(detected(r"printf '%s\n' '1s/a/b/' 'w' | ed a.rs"), ["a.rs"]);
    assert!(detected("printf '%s' '1s/a/b/' 'w' | ed a.rs").is_empty());
}

#[test]
fn printf_literal_decodes_supported_escapes_and_rejects_others() {
    assert_eq!(
        printf_literal(r"a\nb\tc\rd\\e%%f"),
        Some("a\nb\tc\rd\\e%f".into())
    );
    assert_eq!(printf_literal(r"\x"), None);
    assert_eq!(printf_literal("%s"), None);
    assert_eq!(printf_literal("\\"), None);
    assert_eq!(printf_literal("%"), None);
}

#[test]
fn unwrap_command_skips_command_lookup_and_requires_uv_run() {
    assert!(detected("command -v tee a.rs").is_empty());
    assert!(detected("command -V tee a.rs").is_empty());
    assert!(detected(r#"uv tool python -c "open('a.rs', 'w')""#).is_empty());
    assert!(detected("uv").is_empty());
}

#[test]
fn assignment_requires_valid_shell_identifier() {
    assert!(assignment("A=1"));
    assert!(assignment("_=1"));
    assert!(assignment("A_1=1"));
    assert!(!assignment("=1"));
    assert!(!assignment("1A=1"));
    assert!(!assignment("A-B=1"));
    assert!(!assignment("plain"));
}

#[test]
fn shell_script_handles_powershell_and_posix_options() {
    assert_eq!(
        detected(r#"pwsh -NoProfile -Command "Set-Content a.rs hi""#),
        ["a.rs"]
    );
    assert_eq!(
        detected(r#"pwsh -NoProfile -c "Set-Content a.rs hi""#),
        ["a.rs"]
    );
    assert_eq!(
        detected(r#"powershell -NoProfile --command "Set-Content a.rs hi""#),
        ["a.rs"]
    );
    assert!(detected("pwsh -NoProfile script.ps1").is_empty());
    assert!(detected("bash -- -c 'echo hi > a.rs'").is_empty());
    assert_eq!(detected("sh - arg <<EOF\necho hi > a.rs\nEOF"), ["a.rs"]);
    assert_eq!(detected("bash --command 'echo hi > a.rs'"), ["a.rs"]);
    assert_eq!(
        detected("bash --rcfile init.sh -c 'echo hi > a.rs'"),
        ["a.rs"]
    );
    assert_eq!(
        detected("bash --init-file init.sh -c 'echo hi > a.rs'"),
        ["a.rs"]
    );
    assert!(detected("bash --restricted 'echo hi > a.rs'").is_empty());
    assert_eq!(detected("bash --noprofile -c 'echo hi > a.rs'"), ["a.rs"]);
}

#[test]
fn posix_shell_skips_option_values_and_only_minus_flags_request_stdin() {
    let commands = [
        "bash +o pipefail -c 'tee result.rs'",
        "bash -O extglob -c 'tee result.rs'",
        "bash -s arg <<EOF\ntee result.rs\nEOF",
        "bash +s arg <<EOF\ntee result.rs\nEOF",
    ];

    let targets = commands.map(detected);

    assert_eq!(
        targets,
        [
            vec!["result.rs".to_owned()],
            vec!["result.rs".to_owned()],
            vec!["result.rs".to_owned()],
            vec![],
        ]
    );
}

#[test]
fn rewrite_options_keep_values_and_preview_modes_out_of_targets() {
    let commands = [
        "sd -f i 'a' 'b' sd.rs",
        "sd -p 'a' 'b' preview.rs",
        "ruplacer --type rust --go 'a' 'b' ruplacer.rs",
        "ruplacer 'a' 'b' -- --go read_only.rs",
        "fastmod --include '*.rs' 'a' 'b' fastmod.rs",
        "comby -rule rules.rs -i 'a' 'b' comby.rs",
        "comby -i -stdin 'a' 'b' filtered.rs",
        "sg -p pattern.rs -r replacement.rs -U sg.rs",
    ];

    let targets = commands.map(detected);

    assert_eq!(
        targets,
        [
            vec!["sd.rs".to_owned()],
            vec![],
            vec!["ruplacer.rs".to_owned()],
            vec![],
            vec!["fastmod.rs".to_owned()],
            vec!["comby.rs".to_owned()],
            vec![],
            vec!["sg.rs".to_owned()],
        ]
    );
}

#[test]
fn uv_run_unwraps_only_a_python_command_after_its_options() {
    let commands = [
        r#"uv run --project proj /opt/bin/python3 -c "open('a.rs', 'w')""#,
        "uv run --project proj tee b.rs",
        "uv run --project proj",
    ];

    let targets = commands.map(detected);

    assert_eq!(targets, [vec!["a.rs".to_owned()], vec![], vec![]]);
}

#[test]
fn uv_run_dispatch_takes_precedence_over_assignment_syntax() {
    let commands = [
        r#"UV=/opt/uv run python -c "open('a.rs','w')""#,
        r#"UV=/opt/uv.exe run python -c "open('b.rs','w')""#,
    ];

    let targets = commands.map(detected);

    assert_eq!(targets, [vec!["a.rs".to_owned()], vec!["b.rs".to_owned()]]);
}

#[test]
fn short_flags_rejects_bare_dash_and_long_options() {
    assert_eq!(short_flags("-a"), Some("a"));
    assert_eq!(short_flags("-"), None);
    assert_eq!(short_flags("--all"), None);
    assert_eq!(short_flags("a"), None);
}

#[test]
fn operands_consumes_values_of_attached_trailing_short_flags() {
    let trailing = cow_args(&["-xsf", "val", "a.rs"]);
    assert_eq!(operands(&trailing, &["-f"], &['f']), ["a.rs"]);

    let inline = cow_args(&["-fi", "a.rs"]);
    assert_eq!(operands(&inline, &["-f"], &['f']), ["a.rs"]);

    let single = cow_args(&["-f", "val", "a.rs"]);
    assert_eq!(operands(&single, &[], &['f']), ["a.rs"]);
}

#[test]
fn inline_script_stops_at_dash_skips_value_options_and_supports_pe_ne() {
    assert!(detected(r#"python3 - -c "open('a.rs', 'w')""#).is_empty());
    assert!(detected(r#"python3 -- -c "open('a.rs', 'w')""#).is_empty());
    assert_eq!(
        detected(r#"node -r preload.js -e "fs.writeFile('a.rs', 'x')""#),
        ["a.rs"]
    );
    assert_eq!(
        detected(r#"node --require preload.js -e "fs.writeFile('a.rs', 'x')""#),
        ["a.rs"]
    );
    assert_eq!(
        detected(r#"node -pe "fs.writeFile('a.rs', 'x')""#),
        ["a.rs"]
    );
    assert_eq!(detected(r#"ruby -ne "File.write('a.rs', 'x')""#), ["a.rs"]);
    assert_eq!(
        detected(r#"node -v -e "fs.writeFile('a.rs', 'x')""#),
        ["a.rs"]
    );
    assert!(detected(r#"python3 -ne "open('a.rs', 'w')""#).is_empty());
}
