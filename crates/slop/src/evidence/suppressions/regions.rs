use super::{SuppressionBreadth, SuppressionScope, SuppressionSite};

pub(super) fn close_region(
    site: &mut SuppressionSite,
    line: u32,
    last_line: u32,
    code_before_enable: bool,
) {
    if line <= site.line {
        site.scope = SuppressionScope::Line(site.line);
    } else if line <= last_line {
        site.scope = SuppressionScope::Region {
            start_line: site.line,
            end_line: line - u32::from(!code_before_enable),
        };
    }
}

pub(super) struct ActiveDisable {
    pub(super) site: usize,
    pub(super) remaining: SuppressionBreadth,
}

impl ActiveDisable {
    pub(super) fn enable(&mut self, rules: &SuppressionBreadth) -> bool {
        match (&mut self.remaining, rules) {
            (_, SuppressionBreadth::Blanket) => true,
            (SuppressionBreadth::Named(active), SuppressionBreadth::Named(enabled)) => {
                active.retain(|name| !enabled.contains(name));
                active.is_empty()
            }
            _ => false,
        }
    }
}
