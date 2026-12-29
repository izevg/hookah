use super::{Language, Path, SlopConfig, analyze_sources, input};
use hookah_slop::evidence::PlaceholderKind;

#[test]
fn placeholder_spellings_require_a_raise_or_throw_of_a_supported_type() {
    let python = "def return_value():\n    return NotImplementedError\n\ndef unimplemented():\n    raise NotImplementedError('later')\n";
    let java = concat!(
        "class A {\n",
        " Object make() { return new UnsupportedOperationException(); }\n",
        " void fail() { throw new IllegalArgumentException(); }\n",
        " void wrongName() { throw new java.lang.OtherException(); }\n",
        " void wrongPackage() { throw new custom.lang.UnsupportedOperationException(); }\n",
        " void wrongSubpackage() { throw new java.util.UnsupportedOperationException(); }\n",
        " void todo() { throw new java.lang.UnsupportedOperationException(); }\n",
        "}\n",
    );
    let php = concat!(
        "<?php\n",
        "function wrong() { throw new \\OtherException(); }\n",
        "function todo() { throw new \\UnsupportedOperationException(); }\n",
    );
    let node = concat!(
        "function wrongPackage() { throw new java.lang.UnsupportedOperationException(); }\n",
        "function dynamic() { throw UnsupportedOperationException(); }\n",
        "function wrong() { throw new OtherException(); }\n",
        "function invalid() { throw new \\UnsupportedOperationException(); }\n",
    );
    let files = [
        input("a.py", Language::Python, python),
        input("A.java", Language::Java, java),
        input("a.php", Language::Php, php),
        input("a.js", Language::Node, node),
    ];

    let (_, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();
    let sites = |path: &str| {
        evidence.files[Path::new(path)]
            .placeholders
            .iter()
            .map(|site| (site.line, site.kind))
            .collect::<Vec<_>>()
    };

    assert_eq!(sites("a.py"), [(5, PlaceholderKind::PythonNotImplemented)]);
    assert_eq!(
        sites("A.java"),
        [(7, PlaceholderKind::UnsupportedOperation)]
    );
    assert_eq!(sites("a.php"), [(3, PlaceholderKind::UnsupportedOperation)]);
    assert!(sites("a.js").is_empty());
}

#[test]
fn rust_placeholders_exclude_attribute_and_macro_definition_token_trees() {
    let rust = concat!(
        "#![contract(todo!())]\n",
        "#[contract(todo!(), unimplemented!())]\n",
        "fn annotated() {}\n",
        "macro_rules! generate { () => { todo!() }; }\n",
        "fn source() {\n",
        "  std::todo!();\n",
        "  ::core::unimplemented!();\n",
        "  nested::core::todo!();\n",
        "  crate::std::todo!();\n",
        "  self::core::unimplemented!();\n",
        "  super::std::todo!();\n",
        "  Self::std::todo!();\n",
        "}\n",
    );
    let files = [input("a.rs", Language::Rust, rust)];

    let (_, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();
    let sites: Vec<_> = evidence.files[Path::new("a.rs")]
        .placeholders
        .iter()
        .map(|site| (site.line, site.kind))
        .collect();

    assert_eq!(
        sites,
        [
            (6, PlaceholderKind::RustTodo),
            (7, PlaceholderKind::RustUnimplemented)
        ]
    );
}

#[test]
fn php_markup_between_code_regions_prevents_a_sole_body_classification() {
    let text = concat!(
        "<?php function real() { ?> visible output ",
        "<?php throw new UnsupportedOperationException(); } ",
        "function solely() { throw new UnsupportedOperationException(); }",
    );
    let files = [input("a.php", Language::Php, text)];

    let (_, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();
    let sites: Vec<_> = evidence.files[Path::new("a.php")]
        .placeholders
        .iter()
        .map(|site| (site.start_byte, site.kind))
        .collect();

    assert_eq!(
        sites,
        [(
            text.rfind("throw").unwrap(),
            PlaceholderKind::UnsupportedOperation
        )]
    );
}

#[test]
fn abstract_python_contracts_remain_excluded_across_stacked_decorators() {
    let text = concat!(
        "class Contract:\n",
        "    @abstractmethod\n",
        "    @audit\n",
        "    def abstract(self):\n",
        "        raise NotImplementedError\n",
        "    @audit\n",
        "    def concrete(self):\n",
        "        raise NotImplementedError\n",
        "    @unrelated.abstractmethod\n",
        "    def unrelated(self):\n",
        "        raise NotImplementedError\n",
    );
    let files = [input("a.py", Language::Python, text)];

    let (_, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();
    let lines: Vec<_> = evidence.files[Path::new("a.py")]
        .placeholders
        .iter()
        .map(|site| site.line)
        .collect();

    assert_eq!(lines, [8, 11]);
}

#[test]
fn an_abstract_inline_definition_does_not_consume_the_following_definition() {
    let text = concat!(
        "class A:\n",
        "    @abstractmethod\n",
        "    def abstract(self): raise NotImplementedError\n",
        "    def concrete(self): raise NotImplementedError\n",
    );
    let files = [input("a.py", Language::Python, text)];

    let (_, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();
    let lines: Vec<_> = evidence.files[Path::new("a.py")]
        .placeholders
        .iter()
        .map(|site| site.line)
        .collect();

    assert_eq!(lines, [4]);
}

#[test]
fn cpp_placeholder_throw_is_recorded_for_production_files_only() {
    use super::{SourceInput, Test};

    let cpp = concat!(
        "void real_work() { throw std::runtime_error(\"boom\"); }\n",
        "void stub() { throw UnsupportedOperationException(\"todo\"); }\n",
    );
    let files = [
        input("src/impl.cpp", Language::Cpp, cpp),
        SourceInput {
            role: Test,
            ..input("tests/impl_test.cpp", Language::Cpp, cpp)
        },
    ];

    let (_, evidence) = analyze_sources(&files, &SlopConfig::default()).unwrap();

    assert_eq!(
        evidence.files[Path::new("src/impl.cpp")]
            .placeholders
            .iter()
            .map(|site| (site.line, site.kind))
            .collect::<Vec<_>>(),
        [(2, PlaceholderKind::UnsupportedOperation)]
    );
    assert!(
        evidence.files[Path::new("tests/impl_test.cpp")]
            .placeholders
            .is_empty()
    );
}
