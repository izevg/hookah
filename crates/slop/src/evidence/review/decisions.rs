use hookah_domain::slop::{DecisionKind, DecisionProfile};

pub(crate) trait TrackDecision {
    fn new(function_index: usize) -> Self;
    fn record(&mut self, depth: usize, text: &str);
}

impl TrackDecision for DecisionProfile {
    fn new(function_index: usize) -> Self {
        Self {
            function_index,
            histogram: Default::default(),
            event_count: 0,
            load: Some(0),
            complete: true,
        }
    }

    fn record(&mut self, depth: usize, text: &str) {
        let Ok(depth) = u32::try_from(depth) else {
            self.complete = false;
            self.load = None;
            return;
        };
        let kind = match text {
            "if" | "elif" | "elseif" | "when" | "guard" | "where" => DecisionKind::Conditional,
            "for" | "foreach" | "while" | "loop" | "do" | "repeat" => DecisionKind::Loop,
            "case" | "=>" => DecisionKind::Arm,
            "catch" | "except" => DecisionKind::Handler,
            "&&" | "||" | "&&=" | "||=" | "and" | "or" => DecisionKind::Logical,
            "??" | "??=" => DecisionKind::Nullish,
            "?." => DecisionKind::OptionalAccess,
            "?" => DecisionKind::ConditionalExpression,
            _ => {
                self.complete = false;
                return;
            }
        };
        let count = self.histogram.entry((depth, kind)).or_default();
        if let Some((events, bin)) = self.event_count.checked_add(1).zip(count.checked_add(1)) {
            self.event_count = events;
            *count = bin;
            self.load = self
                .load
                .and_then(|load| load.checked_add(u64::from(depth) + 1));
        } else {
            self.load = None;
        }
        self.complete &= self.load.is_some();
    }
}
