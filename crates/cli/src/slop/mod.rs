//! Wiring and presentation for `hookah slop`.

mod render;

use std::io::Write;

use hookah_application::{AuditSlop, SlopRequest};
use hookah_harness::protocol::canonical_dir;

use crate::{absolute_dir, args::SlopArgs, print_out, wiring};

pub fn run(args: SlopArgs, report_limit: usize) -> i32 {
    let request = SlopRequest {
        root: canonical_dir(&absolute_dir(args.root.as_deref())),
        paths: args.paths,
        changed: args.changed,
        max_score: args.max_score,
        fail_on_regression: args.fail_on_regression,
    };
    let adapters = wiring::build();
    match AuditSlop::new(adapters.ports()).run(&request) {
        Ok(audit) => {
            print_out(&render::report(&audit, args.json, args.top, report_limit));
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
