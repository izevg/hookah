mod baker;
mod detect;
mod groups;

use std::collections::BTreeMap;
use std::path::Path;

use hookah_domain::slop::{CloneGroup, SlopThresholds};

use crate::evidence::{ClonePair, CloneTruncation, PeerCloneCoverage};
use crate::lexer::{Language, Lexed, Token};

use baker::Symbol;

const BUCKET_BYTES: usize = 384 * 1024 * 1024;
const PROJECT_BYTES: usize = 2 * BUCKET_BYTES;

pub(super) struct Source {
    symbols: Vec<Symbol>,
    lines: Vec<(u32, u32)>,
    code_lines: Vec<u32>,
    cuts: Vec<usize>,
}

#[derive(Default)]
pub(super) struct Interner(BTreeMap<Box<str>, u32>);

impl Source {
    pub fn new(
        lexed: &Lexed<'_>,
        language: Language,
        interner: &mut Interner,
        budget: &mut Budget<'_>,
    ) -> Result<Self, CloneTruncation> {
        let mut tokens = lexed.tokens.as_slice();
        budget.tokens(tokens.len())?;
        let spelling = tokens.iter().try_fold(0usize, |bytes, token| {
            bytes
                .checked_add(token.text.len())
                .ok_or(CloneTruncation::Arithmetic)
        })?;
        let total_symbols = interner
            .0
            .len()
            .checked_add(tokens.len())
            .ok_or(CloneTruncation::Arithmetic)?;
        budget.work_product(
            spelling,
            total_symbols
                .checked_ilog2()
                .map_or(1, |log| log as usize + 1),
        )?;
        if language == Language::Node {
            while let Some(length) = import_length(tokens) {
                tokens = &tokens[length..];
            }
        }
        let skipped = lexed.tokens.len() - tokens.len();
        budget.storage(tokens.len(), size_of::<Symbol>() + size_of::<(u32, u32)>())?;
        budget.storage(lexed.clone_cuts.len(), size_of::<usize>())?;
        let mut cuts = Vec::with_capacity(lexed.clone_cuts.len());
        cuts.extend(lexed.clone_cuts.iter().filter_map(|cut| {
            cut.checked_sub(skipped)
                .filter(|&offset| offset > 0 && offset < tokens.len())
        }));
        cuts.sort_unstable();
        cuts.dedup();
        let mut symbols = Vec::with_capacity(tokens.len());
        let mut lines = Vec::with_capacity(tokens.len());
        for token in tokens {
            let code = if let Some(&code) = interner.0.get(token.text) {
                code
            } else {
                let code =
                    u32::try_from(interner.0.len()).map_err(|_| CloneTruncation::Arithmetic)?;
                budget.tree_entry::<Box<str>, u32>()?;
                budget.storage(token.text.len(), 1)?;
                interner.0.insert(token.text.into(), code);
                code
            };
            symbols.push(if token.ident() {
                Symbol::Identifier(code)
            } else {
                Symbol::Fixed(code)
            });
            lines.push((token.line, token.end_line));
        }
        let first = lines.first().map_or(lexed.code_lines.len(), |&(line, _)| {
            lexed.code_lines.partition_point(|&id| id < line)
        });
        budget.storage(lexed.code_lines.len() - first, size_of::<u32>())?;
        Ok(Self {
            symbols,
            lines,
            code_lines: lexed.code_lines[first..].to_vec(),
            cuts,
        })
    }

    fn len(&self) -> usize {
        self.symbols.len()
    }
}

// Static JavaScript imports can span multiple lines and end with import attributes.
fn import_length(tokens: &[Token<'_>]) -> Option<usize> {
    let (first, rest) = tokens.split_first()?;
    if !first.is("import") {
        return None;
    }
    let module = if rest.first()?.literal() {
        0
    } else {
        rest.windows(2)
            .take_while(|pair| !matches!(pair[0].text, "." | ";" | "(" | "="))
            .position(|pair| pair[0].is("from") && pair[1].literal())?
            + 1
    };
    let mut end = module + 2;
    if tokens
        .get(end)
        .is_some_and(|token| token.is("with") || token.is("assert"))
        && tokens.get(end + 1).is_some_and(|token| token.is("{"))
    {
        end += tokens[end + 2..].iter().position(|token| token.is("}"))? + 3;
    }
    Some(end + usize::from(tokens.get(end).is_some_and(|token| token.is(";"))))
}

#[derive(Clone, Copy)]
pub(super) struct Input<'a> {
    pub path: &'a Path,
    pub source: &'a Source,
}

pub(super) struct Clones {
    pub groups: Vec<CloneGroup>,
    pub coverage: Vec<PeerCloneCoverage>,
    pub pairs: Vec<ClonePair>,
    pub display_truncation: Option<CloneTruncation>,
}

pub(super) fn find(
    inputs: &[Input<'_>],
    thresholds: &SlopThresholds,
    budget: &mut Budget<'_>,
) -> Result<Clones, CloneTruncation> {
    let width = thresholds.min_clone_tokens.max(1);
    budget.storage(inputs.len(), size_of::<baker::Encoded<'_>>())?;
    let encoded = inputs
        .iter()
        .map(|input| baker::Encoded::new(input.source, budget))
        .collect::<Result<Vec<_>, _>>()?;
    let pairs = detect::matches(
        inputs,
        &encoded,
        width,
        thresholds.min_clone_lines,
        budget,
        baker::BASE,
    )?;
    groups::finalize(inputs, &encoded, pairs, budget)
}

pub(super) struct Resources {
    tokens: usize,
    work: usize,
    pairs: usize,
    extensions: usize,
    bytes: usize,
}

impl Resources {
    pub fn new(thresholds: &SlopThresholds) -> Self {
        Self {
            tokens: thresholds.max_tokens_budget,
            work: thresholds.max_match_work_budget,
            pairs: 500_000,
            extensions: 10_000_000,
            bytes: PROJECT_BYTES,
        }
    }

    pub fn bucket(&mut self) -> Budget<'_> {
        let local = Self {
            tokens: self.tokens,
            work: self.work,
            pairs: 200_000,
            extensions: 4_000_000,
            bytes: BUCKET_BYTES,
        };
        Budget {
            local,
            shared: self,
        }
    }
}

pub(super) struct Budget<'a> {
    local: Resources,
    shared: &'a mut Resources,
}

impl Budget<'_> {
    pub fn reserve_peers(
        &mut self,
        path_lengths: impl Iterator<Item = usize>,
    ) -> Result<(), CloneTruncation> {
        for length in path_lengths {
            self.storage(1, 256)?;
            self.storage(length, 2)?;
            self.work(1)?;
        }
        Ok(())
    }

    fn tokens(&mut self, cost: usize) -> Result<(), CloneTruncation> {
        charge(
            &mut self.local.tokens,
            &mut self.shared.tokens,
            cost,
            CloneTruncation::Tokens,
        )
    }

    fn work(&mut self, cost: usize) -> Result<(), CloneTruncation> {
        charge(
            &mut self.local.work,
            &mut self.shared.work,
            cost,
            CloneTruncation::MatchWork,
        )
    }

    fn work_product(&mut self, n: usize, unit: usize) -> Result<(), CloneTruncation> {
        self.work(n.checked_mul(unit).ok_or(CloneTruncation::Arithmetic)?)
    }

    fn sort(&mut self, n: usize) -> Result<(), CloneTruncation> {
        self.work_product(n, n.checked_ilog2().map_or(1, |log| log as usize + 1))
    }

    fn pair(&mut self) -> Result<(), CloneTruncation> {
        charge(
            &mut self.local.pairs,
            &mut self.shared.pairs,
            1,
            CloneTruncation::CandidatePairs,
        )
    }

    fn extend(&mut self) -> Result<(), CloneTruncation> {
        charge(
            &mut self.local.extensions,
            &mut self.shared.extensions,
            1,
            CloneTruncation::ExtensionSteps,
        )
    }

    fn storage(&mut self, count: usize, unit: usize) -> Result<(), CloneTruncation> {
        charge(
            &mut self.local.bytes,
            &mut self.shared.bytes,
            count.checked_mul(unit).ok_or(CloneTruncation::Arithmetic)?,
            CloneTruncation::Memory,
        )
    }

    fn tree_entry<K, V>(&mut self) -> Result<(), CloneTruncation> {
        // Allow for partially filled tree nodes, child pointers and allocator overhead.
        self.storage(1, 2 * size_of::<(K, V)>() + 48)
    }

    fn reserve_next<T>(&mut self, entries: &mut Vec<T>) -> Result<(), CloneTruncation> {
        let capacity = entries.capacity();
        if entries.len() == capacity {
            let growth = capacity.max(1);
            self.storage(growth, size_of::<T>())?;
            entries
                .try_reserve_exact(growth)
                .map_err(|_| CloneTruncation::Memory)?;
        }
        Ok(())
    }

    fn with_scratch(
        &mut self,
        use_scratch: impl FnOnce(&mut Self) -> Result<(), CloneTruncation>,
    ) -> Result<(), CloneTruncation> {
        let local = self.local.bytes;
        let shared = self.shared.bytes;
        let result = use_scratch(self);
        self.local.bytes = local;
        self.shared.bytes = shared;
        result
    }
}

fn charge(
    local: &mut usize,
    shared: &mut usize,
    cost: usize,
    reason: CloneTruncation,
) -> Result<(), CloneTruncation> {
    let next_local = local.checked_sub(cost).ok_or(reason)?;
    let next_shared = shared.checked_sub(cost).ok_or(reason)?;
    *local = next_local;
    *shared = next_shared;
    Ok(())
}

#[cfg(test)]
mod tests;
