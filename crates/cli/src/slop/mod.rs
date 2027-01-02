//! Wiring and presentation for `hookah slop`.

pub(crate) mod branch;
pub(crate) mod render;
mod wire;

use std::io::Write;

use hookah_application::{AuditSlop, SlopRequest};
use hookah_harness::protocol::canonical_dir;

use crate::{absolute_dir, args::SlopArgs, print_out, wiring};

pub fn run(args: SlopArgs, report_limit: usize) -> i32 {
    if args.max_score.is_some() {
        let _ = writeln!(
            std::io::stderr(),
            "hookah slop: --max-score was retired with the composite score in v2"
        );
        return 2;
    }
    let root = canonical_dir(&absolute_dir(args.root.as_deref()));
    if let Some(base) = args.base.as_deref() {
        return branch::run(&root, base, &args, report_limit);
    }
    let policy = if args.fail_on_regression {
        crate::check::resolve_policy(&root, None)
    } else {
        Default::default()
    };
    let request = SlopRequest {
        root,
        paths: args.paths,
        changed: args.changed,
        fail_on_regression: args.fail_on_regression,
        session: args.session,
        policy,
    };
    let adapters = wiring::build();
    match AuditSlop::new(adapters.ports()).run(&request) {
        Ok(audit) => {
            for diagnostic in &audit.diagnostics {
                let _ = writeln!(std::io::stderr(), "{diagnostic}");
            }
            print_out(&render::report(
                &audit,
                args.json,
                args.top,
                args.include_tests,
                report_limit,
            ));
            for failure in &audit.gate_failures {
                let _ = writeln!(std::io::stderr(), "{failure}");
            }
            i32::from(!audit.gate_failures.is_empty())
        }
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "hookah slop: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_exit_code_reflects_whether_the_source_can_be_read() {
        let args = |path: &str| SlopArgs {
            paths: vec![path.into()],
            changed: false,
            base: None,
            include_uncommitted: false,
            root: Some(
                concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../samples/ecosystems/rust/slop/project"
                )
                .into(),
            ),
            json: true,
            max_score: None,
            fail_on_regression: false,
            session: None,
            top: Some(0),
            include_tests: false,
        };

        assert_eq!(run(args("src/calc.rs"), 0), 0);
        assert_eq!(run(args("src/missing.rs"), 0), 1);
    }
}
