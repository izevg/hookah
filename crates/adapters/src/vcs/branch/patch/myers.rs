use hookah_application::PortError;
use hookah_domain::session::LineRange;

const MAX_EDIT_DISTANCE: usize = 1024;

pub(super) fn diff_lines_in_memory(before: &str, after: &str) -> Result<Vec<LineRange>, PortError> {
    let before: Vec<&str> = before.split_inclusive('\n').collect();
    let after: Vec<&str> = after.split_inclusive('\n').collect();
    let prefix = before
        .iter()
        .zip(&after)
        .take_while(|(left, right)| left == right)
        .count();
    let before_tail = &before[prefix..];
    let after_tail = &after[prefix..];
    let suffix = before_tail
        .iter()
        .rev()
        .zip(after_tail.iter().rev())
        .take_while(|(left, right)| left == right)
        .count();
    let before_mid = &before_tail[..before_tail.len() - suffix];
    let after_mid = &after_tail[..after_tail.len() - suffix];
    if after_mid.is_empty() {
        return Ok(Vec::new());
    }
    if before_mid.is_empty() {
        return Ok(range_for_slice(prefix, 0, after_mid.len())
            .into_iter()
            .collect());
    }
    let Some((final_d, trace)) = myers_trace(before_mid, after_mid) else {
        return Err(PortError::new(
            "Recreated source diff exceeds in-memory edit budget",
        ));
    };
    let changed = collect_changed_after(before_mid.len(), after_mid.len(), final_d, &trace);
    Ok(ranges_from_flags(prefix, &changed))
}

fn extend_snake(before: &[&str], after: &[&str], mut x: usize, mut y: usize) -> (usize, usize) {
    while x < before.len() && y < after.len() && before[x] == after[y] {
        x += 1;
        y += 1;
    }
    (x, y)
}

fn myers_trace(before: &[&str], after: &[&str]) -> Option<(usize, Vec<u32>)> {
    let (n, m) = (before.len(), after.len());
    let max_d = MAX_EDIT_DISTANCE.min(n.saturating_add(m));
    let (x0, y0) = extend_snake(before, after, 0, 0);
    let mut trace = vec![u32::try_from(x0).ok()?];
    if x0 == n && y0 == m {
        return Some((0, trace));
    }
    for d in 1..=max_d {
        let prev_start = (d - 1) * d / 2;
        let row_start = d * (d + 1) / 2;
        trace.resize(row_start + d + 1, 0);
        for c in 0..=d {
            let start_x = step_x(&trace[prev_start..row_start], d, c);
            let (x, y) = extend_snake(before, after, start_x, start_x + d - 2 * c);
            trace[row_start + c] = u32::try_from(x).ok()?;
            if x == n && y == m {
                return Some((d, trace));
            }
        }
    }
    None
}

fn step_x(prev: &[u32], d: usize, c: usize) -> usize {
    if choose_down(prev, d, c) {
        prev[c] as usize
    } else {
        prev[c - 1] as usize + 1
    }
}

fn choose_down(prev: &[u32], d: usize, c: usize) -> bool {
    c == 0 || (c < d && prev[c - 1] < prev[c])
}

fn collect_changed_after(n: usize, m: usize, final_d: usize, trace: &[u32]) -> Vec<bool> {
    let mut changed = vec![false; m];
    let (mut x, mut y) = (n, m);
    for d in (1..=final_d).rev() {
        let prev_start = (d - 1) * d / 2;
        let prev = &trace[prev_start..prev_start + d];
        let c = (x + d - y) / 2;
        let move_down = choose_down(prev, d, c);
        let prev_c = if move_down { c } else { c - 1 };
        let prev_x = prev[prev_c] as usize;
        let prev_y = prev_x + (d - 1) - 2 * prev_c;
        if move_down && let Some(slot) = changed.get_mut(prev_y) {
            *slot = true;
        }
        x = prev_x;
        y = prev_y;
    }
    changed
}

fn ranges_from_flags(prefix: usize, changed: &[bool]) -> Vec<LineRange> {
    let mut ranges = Vec::new();
    let mut run_start = None;
    for (idx, &is_changed) in changed.iter().enumerate() {
        if is_changed {
            run_start.get_or_insert(idx);
        } else if let Some(start) = run_start.take() {
            ranges.extend(range_for_slice(prefix, start, idx));
        }
    }
    if let Some(start) = run_start {
        ranges.extend(range_for_slice(prefix, start, changed.len()));
    }
    ranges
}

fn range_for_slice(prefix: usize, start: usize, end_exclusive: usize) -> Option<LineRange> {
    if start >= end_exclusive {
        return None;
    }
    let first = u32::try_from(prefix.checked_add(start)?.checked_add(1)?).ok()?;
    let last = u32::try_from(prefix.checked_add(end_exclusive)?).ok()?;
    LineRange::new(first, last)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn numbered_lines(label: &str, count: usize) -> String {
        (0..count).map(|idx| format!("{label} {idx}\n")).collect()
    }

    #[test]
    fn in_memory_diff_returns_empty_for_identical_text() {
        let text = "line 1\nline 2\nline 3\n";

        let actual = diff_lines_in_memory(text, text).unwrap();

        assert_eq!(actual, Vec::new());
    }

    #[test]
    fn in_memory_diff_returns_empty_for_pure_deletion() {
        let before = "alpha\nbeta\ngamma\ndelta\n";
        let after = "alpha\ndelta\n";

        let actual = diff_lines_in_memory(before, after).unwrap();

        assert_eq!(actual, Vec::new());
    }

    #[test]
    fn in_memory_diff_reports_exact_range_for_insertion() {
        let before = "alpha\ndelta\n";
        let after = "alpha\nbeta\ngamma\ndelta\n";

        let actual = diff_lines_in_memory(before, after).unwrap();

        assert_eq!(actual, vec![LineRange::new(2, 3).unwrap()]);
    }

    #[test]
    fn in_memory_diff_reports_exact_range_for_replacement() {
        let before = "fn run() {\n    let a = 1;\n    println!(\"{a}\");\n}\n";
        let after = "fn run() {\n    let a = 1;\n    if a == 0 { todo!(); }\n}\n";

        let actual = diff_lines_in_memory(before, after).unwrap();

        assert_eq!(actual, vec![LineRange::new(3, 3).unwrap()]);
    }

    #[test]
    fn in_memory_diff_coalesces_multiple_changed_hunks() {
        let before = "a\nb\nc\nd\ne\n";
        let after = "a\nB\nc\nD1\nD2\ne\n";

        let actual = diff_lines_in_memory(before, after).unwrap();

        assert_eq!(
            actual,
            vec![LineRange::new(2, 2).unwrap(), LineRange::new(4, 5).unwrap()]
        );
    }

    #[test]
    fn in_memory_diff_reports_exact_distant_hunks_on_large_file() {
        let before = numbered_lines("line", 2000);
        let after = format!("// first\n{before}// last\n");

        let actual = diff_lines_in_memory(&before, &after).unwrap();

        assert_eq!(
            actual,
            vec![
                LineRange::new(1, 1).unwrap(),
                LineRange::new(2002, 2002).unwrap(),
            ]
        );
    }

    #[test]
    fn in_memory_diff_errors_when_edit_distance_exceeds_budget() {
        let before = numbered_lines("old", 600);
        let after = numbered_lines("new", 600);

        let error = diff_lines_in_memory(&before, &after).unwrap_err();

        assert_eq!(
            error.to_string(),
            "Recreated source diff exceeds in-memory edit budget"
        );
    }

    #[test]
    fn myers_trace_handles_identical_and_prefix_only_inputs() {
        assert_eq!(myers_trace(&["a"], &["a"]), Some((0, vec![1])));
        let (d_ins, _) = myers_trace(&["a"], &["a", "b"]).unwrap();
        assert_eq!(d_ins, 1);
        let (d_del, _) = myers_trace(&["a", "b"], &["a"]).unwrap();
        assert_eq!(d_del, 1);
    }
}
