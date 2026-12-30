import type { EvidenceFamily, SlopEvidence, StructuralContext } from '../protocol'

const axes = [
  ['cc', 'Complex functions', 'CC', 'branch', 'branches'],
  ['nesting', 'Deep nesting', 'Nesting', 'level', 'levels'],
  ['arity', 'Too many parameters', 'Arity', 'param', 'params'],
  ['function_sloc', 'Long functions', 'Fn SLOC', 'line', 'lines'],
  ['file_sloc', 'Long files', 'File SLOC', 'line', 'lines']
] as const

export const dot = ' \u00b7 '
export const measured = (value: number | null) => value ?? 'N/A'
export const percent = (fraction: number | null) => fraction === null ? null : fraction * 100
export const riskTone = (pct: number) => pct >= 5 ? 'danger' : pct > 0 ? 'warning' : 'success'
const measuredTone = (pct: number | null) => pct === null ? 'neutral' : riskTone(pct)
export const plural = (count: number, singular: string, pluralForm = `${singular}s`) =>
  `${count} ${count === 1 ? singular : pluralForm}`

export function worstValue(value: number | null, singular: string, pluralForm: string): string {
  return value === null ? 'N/A' : plural(value, singular, pluralForm)
}

export function structuralAxes(context: StructuralContext) {
  return axes.map(([key, label, statLabel, unit, units]) => ({
    key, label, statLabel, unit, units, ...context.metrics[key]
  })).filter(({ over_limit, excess }) => over_limit > 0 || excess > 0)
}

export function reviewCounts(row: Extract<EvidenceFamily, { family: 'review' }>) {
  const counts = row.extensive
  const affected = counts.suppression_affected_lines
  const suppressionSuffix = affected > 0 ? ` (${plural(affected, 'line')})` : ''
  const entries: Array<[number, string]> = [
    [counts.handlers, plural(counts.handlers, 'error handler')],
    [counts.placeholders, plural(counts.placeholders, 'placeholder')],
    [counts.suppressions, `${plural(counts.suppressions, 'lint suppression')}${suppressionSuffix}`],
    [counts.comment_spans, plural(counts.comment_spans, 'comment block')],
    [row.context.advisory_comments, plural(row.context.advisory_comments, 'advisory note')]
  ]
  return entries.filter(([count]) => count > 0).map(([, text]) => text)
}

function reviewHeadline(total: number, row: Extract<EvidenceFamily, { family: 'review' }> | undefined) {
  if (total === 0) return ['None', 'success'] as const
  const breakdown = row ? reviewCounts(row) : []
  const detail = breakdown.length > 0 ? breakdown[0] : plural(total, 'item')
  return [detail, 'warning'] as const
}

function overLimitDetail(over: number, rate: number | null, checked: number): string {
  if (rate === null) return 'N/A'
  return over === 0 ? 'All within limits' : `${rate.toFixed(1)}% of ${checked}`
}

function duplicationHeadline(lines: number, rate: number | null): readonly [string, string] {
  if (rate === null) return ['N/A', 'N/A'] as const
  return [`${rate.toFixed(1)}%`, lines === 0 ? 'None' : plural(lines, 'line')] as const
}

export function headlineMetrics({ summary, families }: SlopEvidence) {
  const structural = families.find((row) => row.family === 'structural')
  const duplication = families.find((row) => row.family === 'duplication')
  const review = families.find((row) => row.family === 'review')
  const structuralRate = percent(structural?.context.over_limit_fraction ?? null)
  const duplicateRate = percent(duplication?.context.duplicated_fraction ?? null)
  const checked = structural ? structural.context.functions + structural.context.files : 0
  const overDetail = overLimitDetail(summary.overLimitEntities, structuralRate, checked)
  const [dupValue, dupDetail] = duplicationHeadline(summary.duplicatedLines, duplicateRate)
  const [reviewDetail, reviewTone] = reviewHeadline(summary.reviewSites, review)
  return [
    ['Over limit', String(summary.overLimitEntities), overDetail, measuredTone(structuralRate)],
    ['Repeated code', dupValue, dupDetail, measuredTone(duplicateRate)],
    ['Needs review', String(summary.reviewSites), reviewDetail, reviewTone]
  ] as const
}

export function compactPath(path: string): string {
  const parts = path.split('/')
  const tail = parts.slice(-2).join('/')
  if (tail.length > 27) return `${tail.slice(0, 6)}\u2026${tail.slice(-19)}`
  return parts.length > 2 ? `\u2026/${tail}` : tail
}

export function findingRuleCounts(findings: string[]): Map<string, number> {
  const counts = new Map<string, number>()
  for (const finding of findings) {
    const rule = /\[([\w./:-]+)\]$/.exec(finding)?.[1]
    if (rule) counts.set(rule, (counts.get(rule) ?? 0) + 1)
  }
  return counts
}
