mod cleanup;

use super::*;
use hookah_domain::toolchain::{Arg, CommandSpec};
use std::time::Duration;

#[test]
fn test_project_classification_does_not_leak_to_a_sibling_source() {
    let tree = Fixture::new();
    tree.tests("");
    let source = tree.0.join("Lib/Foo.cs");

    let role = CSharpEcosystem.classify(&tree.project("Spec"), &source, &ChangedLines::All);

    assert_eq!(role, FileRole::Source);
}

#[test]
fn format_specialization_keeps_file_placeholders_and_timeout() {
    let tree = Fixture::new();
    tree.write(".config/dotnet-tools.json", r#"{"tools":{"csharpier":{}}}"#);
    let format = tree.tool("Lib", CheckKind::Format);

    let commands = CSharpEcosystem.specialize(&tree.project("Lib"), &format, &["Foo.cs".into()]);

    assert_eq!(commands, [format]);
}

macro_rules! preserves_custom_tool {
    ($test:ident, $kind:ident) => {
        #[test]
        fn $test() {
            let tree = Fixture::new();
            tree.tests("");
            let project = tree.project("Lib");
            let tool = Tool {
                name: "custom".into(),
                kind: CheckKind::$kind,
                command: CommandSpec::new(
                    "custom",
                    vec![Arg::Targets],
                    &project.root,
                    Duration::from_secs(3),
                ),
            };

            let commands = CSharpEcosystem.specialize(&project, &tool, &["Foo.cs".into()]);

            assert_eq!(commands, [tool]);
        }
    };
}
preserves_custom_tool!(custom_linter_skips_dependent_builds, Lint);
preserves_custom_tool!(custom_test_runner_keeps_its_arguments, Test);
preserves_custom_tool!(custom_mutation_tool_keeps_its_arguments, Mutation);
