//! Positive semantic flag allowlist and Clang `-fsyntax-only` command builder.

use std::path::{Path, PathBuf};
use std::time::Duration;

use hookah_domain::toolchain::{Arg, CommandSpec};

use crate::ecosystems::python::detect::env::{exe_names, is_executable};

use super::database::{CompileEntry, canonical_key, join_entry_path, resolve_entry_file};

const UNSAFE_PREFIXES: &[&str] = &[
    "@",
    "-working-directory=",
    "--working-directory=",
    "-fplugin=",
    "-fplugin-arg-",
    "-fpass-plugin=",
    "-save-temps=",
    "-ftime-trace=",
    "-fmodules-cache-path=",
    "-Wl,",
    "-Wp,",
    "-Wa,",
];

const STRIPPED_JOINED_PREFIXES: &[&str] = &["-o", "-MF", "-MT", "-MQ", "-MJ"];

const ALLOWED_PREFIXES: &[&str] = &[
    "-I",
    "-isystem",
    "-iquote",
    "-idirafter",
    "-F",
    "-iframework",
    "-D",
    "-U",
    "-include",
    "-imacros",
    "-std=",
    "--std=",
    "-target=",
    "--target=",
    "--sysroot=",
    "-isysroot",
    "-stdlib=",
    "--gcc-toolchain=",
    "-W",
];

const ALLOWED_F_PREFIXES: &[&str] = &[
    "-fvisibility=",
    "-fms-compatibility-version=",
    "-fconstexpr-depth=",
    "-fconstexpr-steps=",
    "-ftemplate-depth=",
    "-ftemplate-backtrace-limit=",
    "-ferror-limit=",
    "-fmacro-backtrace-limit=",
    "-finput-charset=",
    "-fexec-charset=",
    "-ftrivial-auto-var-init=",
];

/// Returns `true` when `program` names a Clang family compiler driver (`clang`, `clang++`,
/// `clang-18`, `clang++-20`, etc.), rejecting wrappers, shells, and other drivers.
pub(crate) fn is_clang_driver(program: &str) -> bool {
    let base = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let trimmed = base
        .strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".EXE"))
        .unwrap_or(base);
    let Some(rest) = trimmed
        .strip_prefix("clang++")
        .or_else(|| trimmed.strip_prefix("clang"))
    else {
        return false;
    };
    if rest.is_empty() {
        return true;
    }
    rest.strip_prefix('-').is_some_and(is_dotted_digits)
}

fn is_dotted_digits(version: &str) -> bool {
    !version.is_empty()
        && version
            .split('.')
            .all(|seg| !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_digit()))
}

/// Resolves the actual Clang driver executable for a `compile_commands.json` entry's program
/// token, preserving C vs C++ driver semantics and version suffixes.
///
/// If `program` contains a path separator, relative paths are resolved against the compilation
/// row's `directory` first and returned as an absolute executable path before considering `PATH`
/// fallback. If an explicit path no longer exists (e.g. a relocated or stale build tree), or if
/// `program` is a bare name, the driver basename is resolved on `path_dirs` (exact versioned name
/// first, then unversioned same-family driver when a versioned name was given).
pub(crate) fn resolve_clang_driver(
    program: &str,
    directory: &Path,
    path_dirs: &[PathBuf],
) -> Option<PathBuf> {
    if !is_clang_driver(program) {
        return None;
    }
    if let Some(direct) = resolve_explicit_driver_path(program, directory) {
        return Some(direct);
    }
    let base = driver_base_name(program);
    if let Some(found) = find_driver_on_path(path_dirs, base) {
        return Some(found);
    }
    let fallback = base
        .starts_with("clang++-")
        .then_some("clang++")
        .or_else(|| base.starts_with("clang-").then_some("clang"))?;
    find_driver_on_path(path_dirs, fallback)
}

fn resolve_explicit_driver_path(program: &str, directory: &Path) -> Option<PathBuf> {
    if !program.contains(['/', '\\']) {
        return None;
    }
    let candidate = resolve_entry_file(directory, program);
    if is_executable(&candidate) {
        return Some(candidate);
    }
    if cfg!(windows) && candidate.extension().is_none() {
        let with_exe = candidate.with_extension("exe");
        if is_executable(&with_exe) {
            return Some(with_exe);
        }
    }
    None
}

fn driver_base_name(program: &str) -> &str {
    let base = program.rsplit(['/', '\\']).next().unwrap_or(program);
    base.strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".EXE"))
        .unwrap_or(base)
}

fn find_driver_on_path(path_dirs: &[PathBuf], exe: &str) -> Option<PathBuf> {
    let names = exe_names(exe, cfg!(windows));
    path_dirs
        .iter()
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|path| is_executable(path))
}

/// Returns `true` when `args` contains flags unsafe to replay (plugins, frontend forwarding,
/// unverified response files, or side-output emitters).
pub(crate) fn has_unsafe_flags(args: &[String]) -> bool {
    args.iter().any(|arg| is_explicitly_unsafe(arg))
}

/// Validates that a compilation database command line has no unsafe flags and names a sole
/// positional input that canonically resolves to `abs_tu` relative to `directory` (including
/// inputs placed after `--`). Used by `clang-tidy` before crediting coverage.
pub(crate) fn validate_sole_input(directory: &Path, arguments: &[String], abs_tu: &Path) -> bool {
    let Some((_, rest)) = arguments.split_first() else {
        return false;
    };
    if has_unsafe_flags(arguments) {
        return false;
    }
    let Some(raw_input) = extract_sole_input(rest) else {
        return false;
    };
    let joined = join_entry_path(directory, raw_input);
    canonical_key(&joined) == canonical_key(abs_tu)
}

fn extract_sole_input(rest: &[String]) -> Option<&str> {
    let mut input: Option<&str> = None;
    let mut args = rest.iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            return sole_double_dash_input(args.as_slice(), input);
        }
        if is_two_token_option(arg) {
            args.next()?;
        } else if !arg.starts_with('-') {
            input = Some(record_positional(input, arg)?);
        }
    }
    input
}

fn sole_double_dash_input<'a>(remaining: &'a [String], existing: Option<&str>) -> Option<&'a str> {
    match remaining {
        [only] if existing.is_none() && !only.is_empty() => Some(only.as_str()),
        _ => None,
    }
}

fn is_two_token_option(arg: &str) -> bool {
    is_stripped_one_arg(arg) || is_allowed_two_token_flag(arg) || is_extra_two_token_flag(arg)
}

fn record_positional<'a>(existing: Option<&str>, arg: &'a str) -> Option<&'a str> {
    (!arg.is_empty() && existing.is_none()).then_some(arg)
}

fn is_extra_two_token_flag(arg: &str) -> bool {
    matches!(
        arg,
        "-B" | "--param"
            | "-iprefix"
            | "-iwithprefix"
            | "-iwithprefixbefore"
            | "-isystem-after"
            | "-ivfsoverlay"
            | "-fmodule-map-file"
            | "-gcc-toolchain"
            | "-aux-info"
            | "-dumpbase"
            | "-dumpdir"
            | "-L"
            | "-l"
            | "-T"
            | "-u"
            | "-z"
            | "-G"
    )
}

/// Builds a sanitized `-fsyntax-only` [`CommandSpec`] from a compilation database entry using an
/// already-resolved Clang `program`.
pub(crate) fn build_syntax_command(
    entry: &CompileEntry,
    abs_tu: &Path,
    program: &Path,
    timeout: Duration,
) -> Option<CommandSpec> {
    let (_, sanitized) = sanitize_syntax_args(&entry.directory, &entry.arguments, abs_tu)?;
    let args = sanitized.into_iter().map(Arg::Literal).collect();
    Some(CommandSpec::new(
        program.to_string_lossy(),
        args,
        &entry.directory,
        timeout,
    ))
}

/// Filters `arguments` through the positive semantic allowlist, verifies the sole positional
/// input resolves to `abs_tu` relative to `directory`, and appends `-fsyntax-only` flags plus
/// `--` and the exact validated `raw_input` spelling so quoted-include search matches the header
/// probe and compilation database verbatim.
pub(crate) fn sanitize_syntax_args(
    directory: &Path,
    arguments: &[String],
    abs_tu: &Path,
) -> Option<(String, Vec<String>)> {
    let base = sanitize_base_args(directory, arguments, abs_tu)?;
    if has_language_flag(&base.kept_after) {
        return None;
    }
    let mut kept = Vec::with_capacity(base.kept_before.len() + base.kept_after.len() + 5);
    kept.extend(base.kept_before);
    kept.extend(base.kept_after);
    kept.push("-fsyntax-only".into());
    kept.push("-fno-color-diagnostics".into());
    kept.push("-fno-caret-diagnostics".into());
    kept.push("--".into());
    kept.push(base.raw_input);
    Some((base.program, kept))
}

/// Filters `arguments` (plus optional effective `.clang-tidy` `extra_args_before` and
/// `extra_args`) through the positive semantic allowlist for include-trace discovery
/// (`clang -E -H`), preserving the exact validated `raw_input` spelling and option order around
/// the operand so quoted-include search and positional language flags (`-x`) match syntax
/// checking and `clang-tidy` verbatim.
///
/// Rejects `-imacros` (macro-only inputs must not certify normal header syntax/lint coverage) and
/// rejects order-sensitive trailing `-x` flags when the input starts with `-` (where `--` cannot
/// be omitted).
///
/// Returns `(program, args)`. Preprocessed stdout is always retained (never redirected to the null
/// device) so `-dI` include directives and linemarkers can be verified alongside `-H` and `-MD`.
pub(crate) fn sanitize_dep_args_with_extra(
    directory: &Path,
    arguments: &[String],
    abs_tu: &Path,
    extra_before: &[String],
    extra_after: &[String],
) -> Option<(String, Vec<String>)> {
    let base = sanitize_base_args(directory, arguments, abs_tu)?;
    let before_kept = sanitize_extra_args(extra_before)?;
    let after_kept = sanitize_extra_args(extra_after)?;
    let mut trailing = Vec::with_capacity(base.kept_after.len() + after_kept.len());
    trailing.extend(base.kept_after);
    trailing.extend(after_kept);
    if has_imacros_flag(&before_kept)
        || has_imacros_flag(&base.kept_before)
        || has_imacros_flag(&trailing)
    {
        return None;
    }
    let trailing_has_lang = has_language_flag(&trailing);
    if trailing_has_lang && base.raw_input.starts_with('-') {
        return None;
    }
    let mut kept =
        Vec::with_capacity(before_kept.len() + base.kept_before.len() + trailing.len() + 8);
    kept.extend(before_kept);
    kept.extend(base.kept_before);
    if !trailing_has_lang {
        kept.extend(trailing.iter().cloned());
    }
    kept.push("-E".into());
    kept.push("-H".into());
    kept.push("-fno-color-diagnostics".into());
    kept.push("-fno-caret-diagnostics".into());
    if trailing_has_lang {
        kept.push(base.raw_input);
        kept.extend(trailing);
    } else {
        kept.push("--".into());
        kept.push(base.raw_input);
    }
    Some((base.program, kept))
}

/// Convenience wrapper for [`sanitize_dep_args_with_extra`] with no extra `clang-tidy` arguments.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn sanitize_dep_args(
    directory: &Path,
    arguments: &[String],
    abs_tu: &Path,
) -> Option<(String, Vec<String>)> {
    sanitize_dep_args_with_extra(directory, arguments, abs_tu, &[], &[])
}

fn sanitize_extra_args(extra: &[String]) -> Option<Vec<String>> {
    if has_unsafe_flags(extra) {
        return None;
    }
    let filter = ArgFilter::parse(extra)?;
    filter.input.is_none().then_some(filter.kept_before)
}

fn has_imacros_flag(args: &[String]) -> bool {
    args.iter().any(|arg| arg.starts_with("-imacros"))
}

fn has_language_flag(args: &[String]) -> bool {
    args.iter().any(|arg| arg.starts_with("-x"))
}

struct SanitizedBaseArgs {
    program: String,
    kept_before: Vec<String>,
    kept_after: Vec<String>,
    raw_input: String,
}

fn sanitize_base_args(
    directory: &Path,
    arguments: &[String],
    abs_tu: &Path,
) -> Option<SanitizedBaseArgs> {
    let (program, rest) = arguments.split_first()?;
    if !is_clang_driver(program) || has_unsafe_flags(arguments) {
        return None;
    }
    let filter = ArgFilter::parse(rest)?;
    let raw_input = filter.input?;
    let joined_input = join_entry_path(directory, &raw_input);
    if canonical_key(&joined_input) != canonical_key(abs_tu) {
        return None;
    }
    Some(SanitizedBaseArgs {
        program: program.clone(),
        kept_before: filter.kept_before,
        kept_after: filter.kept_after,
        raw_input,
    })
}

#[derive(Default)]
struct ArgFilter {
    kept_before: Vec<String>,
    kept_after: Vec<String>,
    input: Option<String>,
}

impl ArgFilter {
    fn push_flag(&mut self, value: String) {
        if self.input.is_some() {
            self.kept_after.push(value);
        } else {
            self.kept_before.push(value);
        }
    }

    fn parse(args: &[String]) -> Option<Self> {
        let mut filter = Self::default();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            if arg == "--" {
                let input = sole_double_dash_input(args.as_slice(), filter.input.as_deref())?;
                filter.input = Some(input.to_owned());
                break;
            }
            if is_stripped_zero_arg(arg) || has_nonempty_prefix(arg, STRIPPED_JOINED_PREFIXES) {
                continue;
            }
            if is_stripped_one_arg(arg) {
                args.next()?;
            } else if is_allowed_two_token_flag(arg) {
                let value = args.next()?;
                if arg == "-x" && !is_allowed_language(value) {
                    return None;
                }
                filter.push_flag(arg.clone());
                filter.push_flag(value.clone());
            } else if is_allowed_single_flag(arg) {
                filter.push_flag(arg.clone());
            } else if arg.starts_with('-') {
                return None;
            } else {
                let input = record_positional(filter.input.as_deref(), arg)?;
                filter.input = Some(input.to_owned());
            }
        }
        Some(filter)
    }
}

fn is_explicitly_unsafe(arg: &str) -> bool {
    matches!(
        arg,
        "-working-directory"
            | "--working-directory"
            | "-Xclang"
            | "-Xpreprocessor"
            | "-Xassembler"
            | "-Xlinker"
            | "-load"
            | "-mllvm"
            | "-save-temps"
            | "--serialize-diagnostics"
            | "-ftime-trace"
            | "-emit-pch"
            | "-emit-module"
    ) || UNSAFE_PREFIXES.iter().any(|prefix| arg.starts_with(prefix))
}

fn is_stripped_zero_arg(arg: &str) -> bool {
    matches!(
        arg,
        "-c" | "-S"
            | "-E"
            | "-H"
            | "-MD"
            | "-MMD"
            | "-MP"
            | "-M"
            | "-MM"
            | "-MG"
            | "-MV"
            | "-fsyntax-only"
            | "-fcolor-diagnostics"
            | "-fno-color-diagnostics"
            | "-fdiagnostics-color"
            | "-fcaret-diagnostics"
            | "-fno-caret-diagnostics"
    ) || arg.starts_with("-fdiagnostics-color=")
}

fn is_stripped_one_arg(arg: &str) -> bool {
    matches!(arg, "-o" | "-MF" | "-MT" | "-MQ" | "-MJ")
}

fn is_allowed_two_token_flag(arg: &str) -> bool {
    matches!(
        arg,
        "-I" | "-isystem"
            | "-iquote"
            | "-idirafter"
            | "-F"
            | "-iframework"
            | "-D"
            | "-U"
            | "-include"
            | "-imacros"
            | "-target"
            | "-isysroot"
            | "--sysroot"
            | "-x"
            | "-arch"
            | "-stdlib"
            | "--gcc-toolchain"
    )
}

fn is_allowed_language(lang: &str) -> bool {
    matches!(lang, "c" | "c++" | "c-header" | "c++-header")
}

fn is_allowed_single_flag(arg: &str) -> bool {
    if let Some(lang) = arg.strip_prefix("-x") {
        return !lang.is_empty() && is_allowed_language(lang);
    }
    has_nonempty_prefix(arg, ALLOWED_PREFIXES)
        || (arg.starts_with("-m") && arg.len() > 2 && arg != "-mllvm")
        || is_allowed_misc_flag(arg)
        || is_allowed_f_flag(arg)
}

fn is_allowed_misc_flag(arg: &str) -> bool {
    matches!(
        arg,
        "-w" | "-pedantic"
            | "-pedantic-errors"
            | "-ansi"
            | "-pthread"
            | "-nostdinc"
            | "-nostdinc++"
            | "-nobuiltininc"
            | "-undef"
            | "-O"
            | "-O0"
            | "-O1"
            | "-O2"
            | "-O3"
            | "-Os"
            | "-Oz"
            | "-Og"
            | "-g"
            | "-g0"
            | "-g1"
            | "-g2"
            | "-g3"
    ) || arg.starts_with("-gdwarf-")
}

fn has_nonempty_prefix(arg: &str, prefixes: &[&str]) -> bool {
    prefixes
        .iter()
        .any(|prefix| arg.starts_with(prefix) && arg.len() > prefix.len())
}

fn is_allowed_f_flag(arg: &str) -> bool {
    matches!(
        arg,
        "-fexceptions"
            | "-fno-exceptions"
            | "-frtti"
            | "-fno-rtti"
            | "-fPIC"
            | "-fpic"
            | "-fPIE"
            | "-fpie"
            | "-fno-PIC"
            | "-fno-pic"
            | "-fno-PIE"
            | "-fno-pie"
            | "-fsigned-char"
            | "-funsigned-char"
            | "-fshort-enums"
            | "-fno-short-enums"
            | "-fshort-wchar"
            | "-fstrict-aliasing"
            | "-fno-strict-aliasing"
            | "-fvisibility-inlines-hidden"
            | "-fcoroutines"
            | "-fcoroutines-ts"
            | "-fconcepts"
            | "-fchar8_t"
            | "-fno-char8_t"
            | "-fms-extensions"
            | "-fms-compatibility"
            | "-fgnu-keywords"
            | "-fno-gnu-keywords"
            | "-fblocks"
            | "-fno-common"
            | "-fcommon"
            | "-fwrapv"
            | "-fno-wrapv"
            | "-fstack-protector"
            | "-fstack-protector-strong"
            | "-fstack-protector-all"
            | "-fno-stack-protector"
            | "-ffreestanding"
            | "-fhosted"
            | "-fdiagnostics-show-option"
            | "-fpermissive"
            | "-fno-elide-constructors"
            | "-fomit-frame-pointer"
            | "-fno-omit-frame-pointer"
            | "-funroll-loops"
            | "-ffast-math"
            | "-fno-fast-math"
            | "-fmath-errno"
            | "-fno-math-errno"
            | "-fstrict-overflow"
            | "-fno-strict-overflow"
            | "-ffunction-sections"
            | "-fno-function-sections"
            | "-fdata-sections"
            | "-fno-data-sections"
    ) || has_nonempty_prefix(arg, ALLOWED_F_PREFIXES)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use crate::ecosystems::testing::abs;

    use super::*;

    fn vec_s(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn is_clang_driver_accepts_clang_family_and_rejects_wrappers() {
        let accepted = (
            is_clang_driver("clang"),
            is_clang_driver("clang++"),
            is_clang_driver("/usr/bin/clang-18"),
            is_clang_driver(r"C:\LLVM\bin\clang++-20.exe"),
            is_clang_driver("/opt/llvm/bin/clang-18.1"),
        );
        let rejected = (
            is_clang_driver("gcc"),
            is_clang_driver("g++"),
            is_clang_driver("clang-cl"),
            is_clang_driver("ccache"),
            is_clang_driver("sh"),
            is_clang_driver("clang-foo"),
        );

        assert_eq!(accepted, (true, true, true, true, true));
        assert_eq!(rejected, (false, false, false, false, false, false));
    }

    #[test]
    fn sanitize_preserves_semantic_flags_and_strips_output_and_dep_flags() {
        let args = vec_s(&[
            "/usr/bin/clang++",
            "-I",
            "../include",
            "-isystem",
            "/sys/inc",
            "-DFOO=1",
            "-U",
            "BAR",
            "-std=c++20",
            "-Wall",
            "-fexceptions",
            "-fno-rtti",
            "-MD",
            "-MT",
            "foo.o",
            "-MF",
            "foo.d",
            "-o",
            "foo.o",
            "-c",
            "../src/foo.cpp",
        ]);
        let tu = abs("/ws/proj/src/foo.cpp");
        let dir = abs("/ws/proj/build");

        let (program, out) = sanitize_syntax_args(&dir, &args, &tu).unwrap();

        assert_eq!(program, "/usr/bin/clang++");
        assert_eq!(
            out,
            vec![
                "-I".to_owned(),
                "../include".to_owned(),
                "-isystem".to_owned(),
                "/sys/inc".to_owned(),
                "-DFOO=1".to_owned(),
                "-U".to_owned(),
                "BAR".to_owned(),
                "-std=c++20".to_owned(),
                "-Wall".to_owned(),
                "-fexceptions".to_owned(),
                "-fno-rtti".to_owned(),
                "-fsyntax-only".to_owned(),
                "-fno-color-diagnostics".to_owned(),
                "-fno-caret-diagnostics".to_owned(),
                "--".to_owned(),
                "../src/foo.cpp".to_owned(),
            ]
        );
    }

    #[test]
    fn sanitize_rejects_plugin_response_file_xclang_and_save_temps() {
        let dir = abs("/ws/proj");
        let tu = abs("/ws/proj/src/foo.cpp");

        let results = (
            sanitize_syntax_args(
                &dir,
                &vec_s(&["clang++", "-fplugin=bad.so", "src/foo.cpp"]),
                &tu,
            ),
            sanitize_syntax_args(
                &dir,
                &vec_s(&["clang++", "-fpass-plugin=bad.so", "src/foo.cpp"]),
                &tu,
            ),
            sanitize_syntax_args(
                &dir,
                &vec_s(&["clang++", "-Xclang", "-load", "src/foo.cpp"]),
                &tu,
            ),
            sanitize_syntax_args(&dir, &vec_s(&["clang++", "@flags.rsp", "src/foo.cpp"]), &tu),
            sanitize_syntax_args(
                &dir,
                &vec_s(&["clang++", "-D", "@flags.rsp", "src/foo.cpp"]),
                &tu,
            ),
            sanitize_syntax_args(
                &dir,
                &vec_s(&["clang++", "-o", "@out.rsp", "src/foo.cpp"]),
                &tu,
            ),
            sanitize_syntax_args(&dir, &vec_s(&["clang++", "--", "@flags.rsp"]), &tu),
            sanitize_syntax_args(
                &dir,
                &vec_s(&["clang++", "-save-temps", "src/foo.cpp"]),
                &tu,
            ),
        );

        assert_eq!(results, (None, None, None, None, None, None, None, None));
    }

    #[test]
    fn sanitize_rejects_absent_mismatched_and_multiple_inputs() {
        let dir = abs("/ws/proj");
        let tu = abs("/ws/proj/src/a.cpp");

        let results = (
            sanitize_syntax_args(&dir, &vec_s(&["clang++"]), &tu),
            sanitize_syntax_args(&dir, &vec_s(&["clang++", "-c", "src/bogus.cpp"]), &tu),
            sanitize_syntax_args(&dir, &vec_s(&["clang++", "--", "src/bogus.cpp"]), &tu),
            sanitize_syntax_args(&dir, &vec_s(&["clang++", "src/a.cpp", "src/b.cpp"]), &tu),
            sanitize_syntax_args(
                &dir,
                &vec_s(&["clang++", "-funknown-flag", "src/a.cpp"]),
                &tu,
            ),
            sanitize_syntax_args(&dir, &vec_s(&["clang++", "-I"]), &tu),
            sanitize_syntax_args(&dir, &vec_s(&["clang++", "-o"]), &tu),
        );

        assert_eq!(results, (None, None, None, None, None, None, None));
    }

    #[test]
    fn is_clang_driver_validates_version_segments_and_uppercase_exe() {
        let valid = (
            is_clang_driver("CLANG.EXE".to_ascii_lowercase().as_str()),
            is_clang_driver("clang.EXE"),
            is_clang_driver("clang++-18.1.2"),
        );
        let invalid = (
            is_clang_driver("clang-"),
            is_clang_driver("clang-18."),
            is_clang_driver("clang-.18"),
            is_clang_driver("clang-18..1"),
            is_clang_driver("clang-18a"),
        );

        assert_eq!(valid, (true, true, true));
        assert_eq!(invalid, (false, false, false, false, false));
    }

    #[test]
    fn sanitize_handles_double_dash_joined_flags_language_arch_and_misc_allowlist() {
        let dir = abs("/ws/proj");
        let tu = abs("/ws/proj/src/a.cpp");
        let args = vec_s(&[
            "clang++",
            "-xc++",
            "-x",
            "c++",
            "-march=native",
            "-O2",
            "-gdwarf-4",
            "-fvisibility=hidden",
            "-fdiagnostics-color=always",
            "-oout.o",
            "-MFdep.d",
            "--",
            "src/a.cpp",
        ]);

        let (_, kept) = sanitize_syntax_args(&dir, &args, &tu).unwrap();

        assert_eq!(
            kept,
            vec![
                "-xc++".to_owned(),
                "-x".to_owned(),
                "c++".to_owned(),
                "-march=native".to_owned(),
                "-O2".to_owned(),
                "-gdwarf-4".to_owned(),
                "-fvisibility=hidden".to_owned(),
                "-fsyntax-only".to_owned(),
                "-fno-color-diagnostics".to_owned(),
                "-fno-caret-diagnostics".to_owned(),
                "--".to_owned(),
                "src/a.cpp".to_owned(),
            ]
        );
    }

    #[test]
    fn sanitize_rejects_empty_args_bad_double_dash_bad_language_and_bare_prefixes() {
        let dir = abs("/ws/proj");
        let tu = abs("/ws/proj/src/a.cpp");

        let rejected = (
            sanitize_syntax_args(&dir, &[], &tu),
            sanitize_syntax_args(&dir, &vec_s(&["clang++", "--"]), &tu),
            sanitize_syntax_args(
                &dir,
                &vec_s(&["clang++", "--", "src/a.cpp", "src/b.cpp"]),
                &tu,
            ),
            sanitize_syntax_args(
                &dir,
                &vec_s(&["clang++", "src/a.cpp", "--", "src/b.cpp"]),
                &tu,
            ),
            sanitize_syntax_args(
                &dir,
                &vec_s(&["clang++", "-x", "fortran", "src/a.cpp"]),
                &tu,
            ),
            sanitize_syntax_args(&dir, &vec_s(&["clang++", "-xfortran", "src/a.cpp"]), &tu),
            sanitize_syntax_args(&dir, &vec_s(&["clang++", "-m", "src/a.cpp"]), &tu),
            sanitize_syntax_args(&dir, &vec_s(&["clang++", "-mllvm", "src/a.cpp"]), &tu),
            sanitize_syntax_args(
                &dir,
                &vec_s(&["clang++", "-fvisibility=", "src/a.cpp"]),
                &tu,
            ),
        );

        assert_eq!(
            rejected,
            (None, None, None, None, None, None, None, None, None)
        );
    }

    #[test]
    fn build_syntax_command_sets_directory_resolved_program_and_timeout() {
        let tu = abs("/ws/proj/src/a.cpp");
        let entry = CompileEntry {
            directory: abs("/ws/proj/build"),
            file: tu.clone(),
            arguments: vec_s(&["/old/clang++", "-std=c++20", "../src/a.cpp"]),
            directory_was_relative: false,
        };

        let spec = build_syntax_command(
            &entry,
            &tu,
            Path::new("/opt/llvm/bin/clang++"),
            Duration::from_secs(45),
        )
        .unwrap();

        assert_eq!(spec.program, "/opt/llvm/bin/clang++");
        assert_eq!(spec.cwd, abs("/ws/proj/build"));
        assert_eq!(spec.timeout, Duration::from_secs(45));
    }

    #[test]
    fn validate_sole_input_accepts_direct_c_flag_tu() {
        let dir = abs("/ws/proj");
        let tu = abs("/ws/proj/src/a.cpp");

        let valid = validate_sole_input(&dir, &vec_s(&["clang++", "-c", "src/a.cpp"]), &tu);

        assert!(valid);
    }

    #[test]
    fn validate_sole_input_accepts_tu_after_double_dash() {
        let dir = abs("/ws/proj");
        let tu = abs("/ws/proj/src/a.cpp");

        let valid = validate_sole_input(&dir, &vec_s(&["clang++", "--", "src/a.cpp"]), &tu);

        assert!(valid);
    }

    #[test]
    fn validate_sole_input_accepts_gpp_with_include_flag() {
        let dir = abs("/ws/proj");
        let tu = abs("/ws/proj/src/a.cpp");

        let valid = validate_sole_input(
            &dir,
            &vec_s(&["g++", "-I", "include", "-c", "src/a.cpp"]),
            &tu,
        );

        assert!(valid);
    }

    #[test]
    fn validate_sole_input_rejects_missing_input() {
        let dir = abs("/ws/proj");
        let tu = abs("/ws/proj/src/a.cpp");

        let valid = validate_sole_input(&dir, &vec_s(&["clang++"]), &tu);

        assert!(!valid);
    }

    #[test]
    fn validate_sole_input_rejects_mismatched_source() {
        let dir = abs("/ws/proj");
        let tu = abs("/ws/proj/src/a.cpp");

        let valid = validate_sole_input(&dir, &vec_s(&["clang++", "-c", "src/bogus.cpp"]), &tu);

        assert!(!valid);
    }

    #[test]
    fn validate_sole_input_rejects_mismatched_source_after_double_dash() {
        let dir = abs("/ws/proj");
        let tu = abs("/ws/proj/src/a.cpp");

        let valid = validate_sole_input(&dir, &vec_s(&["clang++", "--", "src/bogus.cpp"]), &tu);

        assert!(!valid);
    }

    #[test]
    fn validate_sole_input_rejects_multiple_sources() {
        let dir = abs("/ws/proj");
        let tu = abs("/ws/proj/src/a.cpp");

        let valid = validate_sole_input(&dir, &vec_s(&["clang++", "src/a.cpp", "src/b.cpp"]), &tu);

        assert!(!valid);
    }

    #[test]
    fn validate_sole_input_rejects_duplicate_source_across_double_dash() {
        let dir = abs("/ws/proj");
        let tu = abs("/ws/proj/src/a.cpp");

        let valid = validate_sole_input(
            &dir,
            &vec_s(&["clang++", "src/a.cpp", "--", "src/a.cpp"]),
            &tu,
        );

        assert!(!valid);
    }

    #[test]
    fn validate_sole_input_rejects_response_file_after_double_dash() {
        let dir = abs("/ws/proj");
        let tu = abs("/ws/proj/src/a.cpp");

        let valid = validate_sole_input(&dir, &vec_s(&["clang++", "--", "@flags.rsp"]), &tu);

        assert!(!valid);
    }

    #[cfg(windows)]
    const CLANGXX_EXE: &str = "clang++.exe";
    #[cfg(not(windows))]
    const CLANGXX_EXE: &str = "clang++";

    #[test]
    fn resolve_clang_driver_anchors_relative_driver_path_against_row_directory() {
        let base = std::env::temp_dir().join(format!("hookah-drv-rel-{}", std::process::id()));
        let tools = base.join("tools");
        let path_bin = base.join("path_bin");
        std::fs::create_dir_all(&tools).unwrap();
        std::fs::create_dir_all(&path_bin).unwrap();
        let local_drv = tools.join(CLANGXX_EXE);
        let path_drv = path_bin.join(CLANGXX_EXE);
        std::fs::write(&local_drv, "").unwrap();
        std::fs::write(&path_drv, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(&local_drv, perms.clone()).unwrap();
            std::fs::set_permissions(&path_drv, perms).unwrap();
        }

        let resolved = resolve_clang_driver("tools/clang++", &base, &[path_bin]).unwrap();
        let _ = std::fs::remove_dir_all(&base);

        assert!(resolved.is_absolute());
        assert_eq!(resolved, crate::ecosystems::output::normalize(&local_drv));
    }

    fn assert_working_dir_flag_rejected(raw: &[&str]) {
        let dir = abs("/ws/proj");
        let tu = abs("/ws/proj/a.cpp");
        let args = vec_s(raw);
        assert!(has_unsafe_flags(&args), "expected unsafe: {args:?}");
        assert!(!validate_sole_input(&dir, &args, &tu));
        assert!(sanitize_syntax_args(&dir, &args, &tu).is_none());
        assert!(sanitize_dep_args(&dir, &args, &tu).is_none());
    }

    #[test]
    fn working_directory_single_dash_separate_flag_is_rejected() {
        assert_working_dir_flag_rejected(&[
            "clang++",
            "-working-directory",
            "other",
            "-c",
            "a.cpp",
        ]);
    }

    #[test]
    fn working_directory_single_dash_joined_flag_is_rejected() {
        assert_working_dir_flag_rejected(&["clang++", "-working-directory=other", "-c", "a.cpp"]);
    }

    #[test]
    fn working_directory_double_dash_separate_flag_is_rejected() {
        assert_working_dir_flag_rejected(&[
            "clang++",
            "--working-directory",
            "other",
            "-c",
            "a.cpp",
        ]);
    }

    #[test]
    fn working_directory_double_dash_joined_flag_is_rejected() {
        assert_working_dir_flag_rejected(&["clang++", "--working-directory=other", "-c", "a.cpp"]);
    }

    #[test]
    fn sole_input_skips_extra_option_values_and_rejects_incomplete_rows() {
        assert_eq!(
            extract_sole_input(&vec_s(&["-c", "-L", "lib", "-B", "bin", "a.cpp"])),
            Some("a.cpp")
        );
        for row in [
            &["a.cpp", "-I"],
            &["a.cpp", "-o"],
            &["", "a.cpp"],
            &["a.cpp", "b.cpp"],
        ] {
            assert_eq!(extract_sole_input(&vec_s(row)), None, "{row:?}");
        }
    }

    #[test]
    fn dependency_args_require_one_input_and_complete_options() {
        let dir = abs("/project");
        let tu = dir.join("a.cpp");
        for rest in [
            &["a.cpp", "-o"][..],
            &["a.cpp", "-I"],
            &["a.cpp", "--", "a.cpp"],
            &["--", "a.cpp", "b.cpp"],
            &["--", ""],
            &["", "a.cpp"],
            &["a.cpp", "a.cpp"],
            &["-unknown", "a.cpp"],
        ] {
            let mut args = vec_s(&["clang++"]);
            args.extend(vec_s(rest));
            assert_eq!(sanitize_dep_args(&dir, &args, &tu), None, "{rest:?}");
        }
    }

    #[test]
    fn dependency_args_keep_semantic_options_and_protect_dash_prefixed_input() {
        let dir = abs("/project");
        let tu = dir.join("-a.cpp");
        let args = vec_s(&["clang++", "-c", "-o", "a.o", "-Wall", "--", "-a.cpp"]);
        let (program, kept) = sanitize_dep_args(&dir, &args, &tu).unwrap();

        assert_eq!(program, "clang++");
        assert_eq!(
            kept,
            [
                "-Wall",
                "-E",
                "-H",
                "-fno-color-diagnostics",
                "-fno-caret-diagnostics",
                "--",
                "-a.cpp"
            ]
        );
        for lang in [vec_s(&["-xc++"]), vec_s(&["-x", "c"])] {
            assert_eq!(
                sanitize_dep_args_with_extra(&dir, &args, &tu, &[], &lang),
                None
            );
        }
    }

    #[test]
    fn dependency_args_preserve_extra_order_around_positional_language_changes() {
        let dir = abs("/project");
        let tu = dir.join("a.cpp");
        let args = vec_s(&["clang++", "-DBASE", "a.cpp", "-Wextra"]);
        let before = vec_s(&["-I", "inc", "-MD"]);
        let after = vec_s(&["-DEND"]);

        let sanitize = |after: &[String]| {
            sanitize_dep_args_with_extra(&dir, &args, &tu, &before, after)
                .unwrap()
                .1
        };
        assert_eq!(
            sanitize(&after),
            [
                "-I",
                "inc",
                "-DBASE",
                "-Wextra",
                "-DEND",
                "-E",
                "-H",
                "-fno-color-diagnostics",
                "-fno-caret-diagnostics",
                "--",
                "a.cpp"
            ]
        );
        assert_eq!(
            sanitize(&vec_s(&["-x", "c"])),
            [
                "-I",
                "inc",
                "-DBASE",
                "-E",
                "-H",
                "-fno-color-diagnostics",
                "-fno-caret-diagnostics",
                "a.cpp",
                "-Wextra",
                "-x",
                "c"
            ]
        );
    }

    #[test]
    fn dependency_args_reject_macro_only_includes_in_every_option_group() {
        let dir = abs("/project");
        let tu = dir.join("a.cpp");
        let args = vec_s(&["clang++", "a.cpp"]);
        let base = vec_s(&["clang++", "-imacros", "a.hpp", "a.cpp"]);
        let extra = vec_s(&["-imacrosa.hpp"]);

        assert_eq!(sanitize_dep_args(&dir, &base, &tu), None);
        assert_eq!(
            sanitize_dep_args_with_extra(&dir, &args, &tu, &extra, &[]),
            None
        );
        assert_eq!(
            sanitize_dep_args_with_extra(&dir, &args, &tu, &[], &extra),
            None
        );
        for extra in [&["--", "a.cpp"][..], &["a.cpp"], &["-I"], &["-Xclang"]] {
            assert_eq!(sanitize_extra_args(&vec_s(extra)), None, "{extra:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn explicit_unix_driver_does_not_gain_an_exe_suffix() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("hookah-drv-exe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("clang.exe");
        std::fs::write(&exe, "").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();

        let resolved = resolve_explicit_driver_path("./clang", &dir);
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(resolved, None);
    }
}
