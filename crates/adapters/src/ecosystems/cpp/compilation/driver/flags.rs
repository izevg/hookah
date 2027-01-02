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

/// Returns `true` when `args` contains flags unsafe to replay (plugins, frontend forwarding,
/// unverified response files, or side-output emitters).
pub(crate) fn has_unsafe_flags(args: &[String]) -> bool {
    args.iter().any(|arg| is_explicitly_unsafe(arg))
}

pub(super) fn is_two_token_option(arg: &str) -> bool {
    is_stripped_one_arg(arg) || is_allowed_two_token_flag(arg) || is_extra_two_token_flag(arg)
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

pub(super) fn is_stripped_one_arg(arg: &str) -> bool {
    matches!(arg, "-o" | "-MF" | "-MT" | "-MQ" | "-MJ")
}

pub(super) fn is_allowed_two_token_flag(arg: &str) -> bool {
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

pub(super) fn is_allowed_language(lang: &str) -> bool {
    matches!(lang, "c" | "c++" | "c-header" | "c++-header")
}

pub(super) fn is_allowed_single_flag(arg: &str) -> bool {
    if let Some(lang) = arg.strip_prefix("-x") {
        return is_allowed_language(lang);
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

pub(super) fn is_discarded_flag(arg: &str) -> bool {
    is_stripped_zero_arg(arg) || has_nonempty_prefix(arg, STRIPPED_JOINED_PREFIXES)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_options_consume_a_value_only_when_it_is_not_joined() {
        for flag in ["-o", "-MF", "-MT", "-MQ", "-MJ"] {
            let joined = format!("{flag}obj");
            assert!(is_stripped_one_arg(flag));
            assert!(!is_discarded_flag(flag));
            assert!(!is_stripped_one_arg(&joined));
            assert!(is_discarded_flag(&joined));
        }
        assert!(is_discarded_flag("-fdiagnostics-color=always"));
        assert!(!is_discarded_flag("-fdiagnostics-colorful"));
    }

    #[test]
    fn joined_flags_require_values_and_exclude_frontend_forwarding() {
        for flag in ["-mavx", "-gdwarf-4", "-ferror-limit=2", "-xc++", "-Wextra"] {
            assert!(is_allowed_single_flag(flag), "{flag}");
        }
        for flag in ["-m", "-mllvm", "-gdwarf", "-ferror-limit=", "-x", "-W"] {
            assert!(!is_allowed_single_flag(flag), "{flag}");
        }
    }
}
