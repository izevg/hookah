import type { EvidenceFamily, SlopEvidence, StructuralContext } from '../protocol'

const axes = [
  ['cc', 'CC'], ['nesting', 'Nesting'], ['arity', 'Arity'],
  ['function_sloc', 'Fn SLOC'], ['file_sloc', 'File SLOC']
] as const

export const dot = ' \u00b7 '
export const measured = (value: number | null) => value ?? 'N/A'
export const percent = (fraction: number | null) => fraction === null ? null : fraction * 100
export const riskTone = (pct: number) => pct >= 10 ? 'danger' : pct > 0 ? 'warning' : 'success'
const measuredTone = (pct: number | null) => pct === null ? 'neutral' : riskTone(pct)

function reviewDetail(rate: number | null) {
  if (rate === null) return ['N/A', 'neutral'] as const
  if (rate === 0) return ['clean', 'success'] as const
  return [`${rate.toFixed(1)}/kSLOC`, 'warning'] as const
}

export function structuralAxes(context: StructuralContext) {
  return axes.map(([key, label]) => ({ key, label, ...context.metrics[key] }))
    .filter(({ over_limit, excess }) => over_limit > 0 || excess > 0)
}

export function reviewCounts(row: Extract<EvidenceFamily, { family: 'review' }>) {
  const counts = row.extensive
  const affected = counts.suppression_affected_lines
  const suppressions = affected > 0 ? `Suppressions (${affected} lines)` : 'Suppressions'
  return [
    ['Handlers', counts.handlers], ['Placeholders', counts.placeholders],
    [suppressions, counts.suppressions], ['Comments', counts.comment_spans],
    ['Advisory', row.context.advisory_comments]
  ].filter(([, count]) => Number(count) > 0).map(([label, count]) => `${count} ${label}`)
}

export function headlineMetrics({ summary, families }: SlopEvidence) {
  const structural = families.find((row) => row.family === 'structural')
  const duplication = families.find((row) => row.family === 'duplication')
  const review = families.find((row) => row.family === 'review')
  const structuralRate = percent(structural?.context.over_limit_fraction ?? null)
  const duplicateRate = percent(duplication?.context.duplicated_fraction ?? null)
  const [reviewRate, reviewTone] = reviewDetail(review?.context.sites_per_ksloc ?? null)
  return [
    ['Structural', summary.structuralExcess, `${summary.overLimitEntities} over limit`, measuredTone(structuralRate)],
    ['Duplication', summary.duplicatedLines, duplicateRate === null ? 'N/A' : `${duplicateRate.toFixed(1)}%`, measuredTone(duplicateRate)],
    ['Review', summary.reviewSites, reviewRate, reviewTone]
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
