import type { EvidenceSummary, RoleEvidenceSummary, SlopDisplay, SlopFileRow } from '../protocol'
export { EVIDENCE_SCHEMA, readEvidence } from './parse'

export function compareFiles(a: SlopFileRow, b: SlopFileRow): number {
  return b.structuralExcess - a.structuralExcess
    || b.duplicatedLines - a.duplicatedLines
    || b.reviewSites - a.reviewSites
    || b.findings - a.findings
    || b.sloc - a.sloc
    || (a.path < b.path ? -1 : Number(a.path > b.path))
}

export function compareSummaries(a: EvidenceSummary, b: EvidenceSummary): number {
  return b.structuralExcess - a.structuralExcess
    || b.duplicatedLines - a.duplicatedLines
    || b.reviewSites - a.reviewSites
    || b.findingsCount - a.findingsCount
    || b.totalFindings - a.totalFindings
    || b.test.structuralExcess - a.test.structuralExcess
    || b.test.duplicatedLines - a.test.duplicatedLines
    || b.test.reviewSites - a.test.reviewSites
}

export function isHotspot(file: SlopFileRow): boolean {
  return file.structuralExcess > 0 || file.duplicatedLines > 0 || file.reviewSites > 0 || file.findings > 0
}

export function topFiles(rows: SlopFileRow[]): SlopFileRow[] {
  const hotspots = rows.filter(isHotspot)
  const candidates = hotspots.length > 0 ? hotspots : rows
  const production = candidates.filter((file) => !file.isTest)
  return (production.length > 0 ? production : candidates).sort(compareFiles).slice(0, 5)
}

export function isPartial(report: SlopDisplay): boolean {
  return report.partial || (!report.legacy && report.summary.partial)
}

function roleClean(role: RoleEvidenceSummary): boolean {
  return role.structuralExcess === 0 && role.duplicatedLines === 0
    && role.reviewSites === 0 && role.findingsCount === 0
}

function allFamiliesDisabled(report: SlopDisplay): boolean {
  return !report.legacy && 'families' in report && Array.isArray(report.families)
    && report.families.length > 0 && report.families.every((family) => family.status === 'disabled')
}

export function isCleanEvidence(report: SlopDisplay): boolean {
  if (report.legacy || isPartial(report) || allFamiliesDisabled(report)) return false
  const { summary } = report
  return summary.measuredProductionFiles > 0 && roleClean(summary.production) && summary.totalFindings === 0
}

export function isEmptyScope(report: SlopDisplay): boolean {
  if (report.legacy || isPartial(report)) return false
  const { summary } = report
  return report.filesCount === 0 && summary.measuredProductionFiles === 0
    && summary.measuredTestFiles === 0 && summary.totalFindings === 0
}

export function formatMetrics(metrics: {
  structuralExcess: number; duplicatedLines: number; reviewSites: number
}): string {
  const parts: string[] = []
  if (metrics.structuralExcess > 0) parts.push(`${metrics.structuralExcess} excess`)
  if (metrics.duplicatedLines > 0) parts.push(`${metrics.duplicatedLines} dup`)
  if (metrics.reviewSites > 0) parts.push(`${metrics.reviewSites} review`)
  return parts.join(', ')
}

function formatRoleDetail(role: RoleEvidenceSummary, fallbackFindings: number): string | null {
  const metrics = formatMetrics(role)
  if (metrics !== '') return metrics
  const count = role.findingsCount || fallbackFindings
  return count > 0 ? `${count} ${count === 1 ? 'finding' : 'findings'}` : null
}

function formatUnmeasuredProduction(summary: EvidenceSummary, suffix: string, disabled: boolean): string {
  if (summary.measuredTestFiles > 0) {
    const detail = formatRoleDetail(summary.test, summary.totalFindings)
    return detail !== null ? `test: ${detail}${suffix}` : summary.partial ? 'test (partial)' : 'tests clean'
  }
  const detail = formatRoleDetail(summary.production, summary.totalFindings)
  return detail !== null ? `${detail}${suffix}` : summary.partial ? 'partial' : disabled ? 'disabled' : 'unmeasured'
}

export function formatEvidence(report: SlopDisplay): string {
  const partial = isPartial(report)
  const suffix = partial ? ' (partial)' : ''
  if (report.legacy) return `${report.index}/100 (v1)${suffix}`
  const { summary } = report
  const view = { ...summary, partial }
  if (view.measuredProductionFiles === 0) {
    return formatUnmeasuredProduction(view, suffix, allFamiliesDisabled(report))
  }
  const prod = formatRoleDetail(view.production, 0)
  if (prod !== null) return prod + suffix
  if (view.totalFindings > 0) {
    const test = formatRoleDetail(view.test, view.totalFindings) ?? `${view.totalFindings} findings`
    return `test: ${test}${suffix}`
  }
  return partial ? 'partial' : 'clean'
}

export function formatChangedEvidence(report: SlopDisplay, separator: string): string {
  if (isEmptyScope(report)) return 'no changes'
  const evidence = formatEvidence(report)
  if (report.filesCount === null) return evidence
  return `diff ${report.filesCount}f${separator}${evidence}`
}
