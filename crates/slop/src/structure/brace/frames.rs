use super::{
    Active, Control, ExtractCtx, FunctionBody, Language, Span, Token, csharp, is, placeholders,
};
use hookah_domain::slop::FunctionMetrics;

impl<'a, 't> ExtractCtx<'a, 't> {
    pub(super) fn pop_finished_frames(&mut self, index: usize) {
        while let Some(frame) = self.active.last().filter(|frame| frame.end < index) {
            self.controls.truncate(frame.control_base);
            self.active.pop();
        }
        let control_base = self.active.last().map_or(0, |frame| frame.control_base);
        while self.controls[control_base..]
            .last()
            .is_some_and(|&end| end < index)
        {
            self.controls.pop();
        }
    }

    pub(super) fn open_matching_spans(&mut self, index: usize, token: &Token<'t>) {
        while self.spans.peek().is_some_and(|span| span.start == index) {
            if let Some(span) = self.spans.next() {
                self.enter_function_span(span, token);
            }
        }
    }

    fn enter_function_span(&mut self, span: Span<'a>, token: &Token<'t>) {
        let end_line = self.tokens[span.end].end_line;
        self.active.push(Active {
            function: self.result.functions.len(),
            body: span.body,
            end: span.end,
            control_base: self.controls.len(),
        });
        self.result.functions.push(FunctionMetrics {
            name: if span.name.is_empty() {
                format!("<anonymous:{}>", token.line)
            } else if self.language == Language::CSharp {
                csharp::display_name(token.text, span.name)
            } else {
                span.name.into()
            },
            start_line: token.line,
            end_line,
            sloc: self.lexed.sloc_between(token.line, end_line),
            cc: 1,
            max_nesting: 0,
            param_count: span.params,
        });
        self.result.add_profile();
        self.depths.push(0usize);
        if span.try_body && is(self.tokens, span.body, "{") {
            self.brace_controls[span.body] = Some(Control::Try);
        }
        self.record_placeholder(&span);
        self.result.bodies.push(FunctionBody {
            start_line: self.tokens[span.body].line,
            end_line,
        });
    }

    fn record_placeholder(&mut self, span: &Span<'_>) {
        // A Swift closure with an explicit signature starts its body after 'in'.
        let body = if is(self.tokens, span.body, "{") || self.language == Language::Swift {
            &self.tokens[span.body + 1..span.end]
        } else if self.language == Language::CSharp {
            &self.tokens[span.body..=span.end]
        } else {
            &[]
        };
        if !span.try_body
            && !self.crosses_cut(span.body, span.end)
            && let Some(site) = placeholders::sole_body(body, self.language)
        {
            self.result.placeholders.push(site);
        }
    }
}
