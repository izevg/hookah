use super::{Language, TokenClass};
use crate::lexer::{csharp, swift};

// Each language occupies a distinct bit, so sums form composite masks.
const NODE: u8 = 1;
const PYTHON: u8 = 2;
const RUST: u8 = 4;
const JAVA: u8 = 8;
const CPP: u8 = 16;
const NODE_RUST_JAVA: u8 = NODE + RUST + JAVA;
const NODE_RUST_JAVA_CPP: u8 = NODE_RUST_JAVA + CPP;
const NODE_PYTHON_RUST: u8 = NODE + PYTHON + RUST;
const NODE_PYTHON_JAVA: u8 = NODE + PYTHON + JAVA;
const NODE_PYTHON_JAVA_CPP: u8 = NODE_PYTHON_JAVA + CPP;
const NODE_JAVA: u8 = NODE + JAVA;
const NODE_JAVA_CPP: u8 = NODE_JAVA + CPP;
const ALL_CODE_LANGUAGES: u8 = NODE + PYTHON + RUST + JAVA;
const ALL_WITH_CPP: u8 = ALL_CODE_LANGUAGES + CPP;
const RUST_JAVA: u8 = RUST + JAVA;
const NODE_PYTHON: u8 = NODE + PYTHON;
const NODE_RUST: u8 = NODE + RUST;
const NODE_RUST_CPP: u8 = NODE + RUST + CPP;
const NODE_CPP: u8 = NODE + CPP;
const PYTHON_CPP: u8 = PYTHON + CPP;
const RUST_CPP: u8 = RUST + CPP;
const JAVA_CPP: u8 = JAVA + CPP;
const PYTHON_RUST: u8 = PYTHON + RUST;

pub(super) const KEYWORDS: &[(&str, u8)] = &[
    ("Self", RUST),
    ("_Alignas", CPP),
    ("_Alignof", CPP),
    ("_Atomic", CPP),
    ("_Bool", CPP),
    ("_Complex", CPP),
    ("_Generic", CPP),
    ("_Imaginary", CPP),
    ("_Noreturn", CPP),
    ("_Static_assert", CPP),
    ("_Thread_local", CPP),
    ("abstract", NODE_RUST_JAVA),
    ("alignas", CPP),
    ("alignof", CPP),
    ("and", PYTHON_CPP),
    ("and_eq", CPP),
    ("any", NODE),
    ("as", NODE_PYTHON_RUST),
    ("asm", CPP),
    ("assert", NODE_PYTHON_JAVA),
    ("asserts", NODE),
    ("async", NODE_PYTHON_RUST),
    ("auto", CPP),
    ("await", NODE_PYTHON_RUST),
    ("become", RUST),
    ("bigint", NODE),
    ("bitand", CPP),
    ("bitor", CPP),
    ("bool", CPP),
    ("boolean", NODE_JAVA),
    ("box", RUST),
    ("break", ALL_WITH_CPP),
    ("byte", JAVA),
    ("case", NODE_PYTHON_JAVA_CPP),
    ("catch", NODE_JAVA_CPP),
    ("char", JAVA_CPP),
    ("char16_t", CPP),
    ("char32_t", CPP),
    ("char8_t", CPP),
    ("class", NODE_PYTHON_JAVA_CPP),
    ("co_await", CPP),
    ("co_return", CPP),
    ("co_yield", CPP),
    ("compl", CPP),
    ("concept", CPP),
    ("const", NODE_RUST_JAVA_CPP),
    ("const_cast", CPP),
    ("consteval", CPP),
    ("constexpr", CPP),
    ("constinit", CPP),
    ("constructor", NODE),
    ("continue", ALL_WITH_CPP),
    ("crate", RUST),
    ("debugger", NODE),
    ("declare", NODE),
    ("decltype", CPP),
    ("def", PYTHON),
    ("default", NODE_JAVA_CPP),
    ("del", PYTHON),
    ("delete", NODE_CPP),
    ("do", NODE_RUST_JAVA_CPP),
    ("double", JAVA_CPP),
    ("dyn", RUST),
    ("dynamic_cast", CPP),
    ("elif", PYTHON),
    ("else", ALL_WITH_CPP),
    ("enum", NODE_RUST_JAVA_CPP),
    ("except", PYTHON),
    ("explicit", CPP),
    ("export", NODE_CPP),
    ("exports", JAVA),
    ("extends", NODE_JAVA),
    ("extern", RUST_CPP),
    ("final", RUST_JAVA),
    ("finally", NODE_PYTHON_JAVA),
    ("float", JAVA_CPP),
    ("fn", RUST),
    ("for", ALL_WITH_CPP),
    ("friend", CPP),
    ("from", NODE_PYTHON),
    ("function", NODE),
    ("gen", RUST),
    ("get", NODE),
    ("global", NODE_PYTHON),
    ("goto", JAVA_CPP),
    ("if", ALL_WITH_CPP),
    ("impl", RUST),
    ("implements", NODE_JAVA),
    ("import", NODE_PYTHON_JAVA),
    ("in", NODE_PYTHON_RUST),
    ("infer", NODE),
    ("inline", CPP),
    ("instanceof", NODE_JAVA),
    ("int", JAVA_CPP),
    ("interface", NODE_JAVA),
    ("is", NODE_PYTHON),
    ("keyof", NODE),
    ("lambda", PYTHON),
    ("let", NODE_RUST),
    ("long", JAVA_CPP),
    ("loop", RUST),
    ("macro", RUST),
    ("match", PYTHON_RUST),
    ("mod", RUST),
    ("module", NODE_JAVA),
    ("move", RUST),
    ("mut", RUST),
    ("mutable", CPP),
    ("namespace", NODE_CPP),
    ("native", JAVA),
    ("never", NODE),
    ("new", NODE_JAVA_CPP),
    ("noexcept", CPP),
    ("non", JAVA),
    ("nonlocal", PYTHON),
    ("not", PYTHON_CPP),
    ("not_eq", CPP),
    ("number", NODE),
    ("object", NODE),
    ("of", NODE),
    ("open", JAVA),
    ("opens", JAVA),
    ("operator", CPP),
    ("or", PYTHON_CPP),
    ("or_eq", CPP),
    ("out", NODE),
    ("override", NODE_RUST),
    ("package", NODE_JAVA),
    ("pass", PYTHON),
    ("permits", JAVA),
    ("priv", RUST),
    ("private", NODE_JAVA_CPP),
    ("protected", NODE_JAVA_CPP),
    ("provides", JAVA),
    ("pub", RUST),
    ("public", NODE_JAVA_CPP),
    ("raise", PYTHON),
    ("readonly", NODE),
    ("record", JAVA),
    ("ref", RUST),
    ("register", CPP),
    ("reinterpret_cast", CPP),
    ("require", NODE),
    ("requires", JAVA_CPP),
    ("restrict", CPP),
    ("return", ALL_WITH_CPP),
    ("satisfies", NODE),
    ("sealed", JAVA),
    ("self", RUST),
    ("set", NODE),
    ("short", JAVA_CPP),
    ("signed", CPP),
    ("sizeof", CPP),
    ("static", NODE_RUST_JAVA_CPP),
    ("static_assert", CPP),
    ("static_cast", CPP),
    ("strictfp", JAVA),
    ("string", NODE),
    ("struct", RUST_CPP),
    ("super", NODE_RUST_JAVA),
    ("switch", NODE_JAVA_CPP),
    ("symbol", NODE),
    ("synchronized", JAVA),
    ("template", CPP),
    ("this", NODE_JAVA_CPP),
    ("thread_local", CPP),
    ("throw", NODE_JAVA_CPP),
    ("throws", JAVA),
    ("to", JAVA),
    ("trait", RUST),
    ("transient", JAVA),
    ("transitive", JAVA),
    ("try", ALL_WITH_CPP),
    ("type", NODE_PYTHON_RUST),
    ("typedef", CPP),
    ("typeid", CPP),
    ("typename", CPP),
    ("typeof", NODE_RUST_CPP),
    ("typeof_unqual", CPP),
    ("undefined", NODE),
    ("union", RUST_CPP),
    ("unique", NODE),
    ("unknown", NODE),
    ("unsafe", RUST),
    ("unsigned", CPP),
    ("unsized", RUST),
    ("use", RUST),
    ("uses", JAVA),
    ("using", NODE_CPP),
    ("var", NODE_JAVA),
    ("virtual", RUST_CPP),
    ("void", NODE_JAVA_CPP),
    ("volatile", JAVA_CPP),
    ("wchar_t", CPP),
    ("when", JAVA),
    ("where", RUST),
    ("while", ALL_WITH_CPP),
    ("with", NODE_PYTHON_JAVA),
    ("xor", CPP),
    ("xor_eq", CPP),
    ("yield", ALL_CODE_LANGUAGES),
];

pub(in crate::lexer) fn word_class(language: Language, word: &str) -> TokenClass {
    let language_mask = match language {
        Language::Cpp => CPP,
        Language::CSharp => return csharp::word_class(word),
        Language::Swift => return swift::word_class(word),
        Language::Node => NODE,
        Language::Python => PYTHON,
        Language::Rust => RUST,
        Language::Java => JAVA,
        Language::Php | Language::Ui => 0,
    };
    match (language, word) {
        (Language::Cpp, "true" | "false" | "nullptr" | "NULL")
        | (Language::Node | Language::Java, "true" | "false" | "null")
        | (Language::Rust, "true" | "false")
        | (Language::Python, "True" | "False" | "None") => return TokenClass::LITERAL,
        _ => {}
    }
    keyword_class(language_mask, word)
}

fn keyword_class(language_mask: u8, word: &str) -> TokenClass {
    let Ok(index) = KEYWORDS.binary_search_by_key(&word, |&(keyword, _)| keyword) else {
        return TokenClass::IDENT;
    };
    if KEYWORDS[index].1 & language_mask != 0 {
        TokenClass::keyword(index)
    } else {
        TokenClass::IDENT
    }
}
