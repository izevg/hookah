import type { EvidenceFamily, EvidenceSummary, ExtensiveDebt, SlopDisplay, SlopEvidence, SlopFileRow } from '../protocol'

export const EVIDENCE_SCHEMA = '2.0.0-evidence'

const familyStatuses = ['complete', 'empty', 'disabled', 'unsupported', 'incomplete', 'unavailable'] as const
const fileStatuses = ['complete', 'incomplete', 'unsupported', 'not_applicable'] as const
const scopes = ['project', 'changed', 'path'] as const
const fileCounters = ['sloc', 'max_cc', 'decision_load', 'structural_excess', 'duplicated_lines', 'review_sites', 'findings'] as const
const familyFields = {
  structural: {
    extensive: ['cc_excess', 'nesting_excess', 'arity_excess', 'function_sloc_excess', 'file_sloc_excess',
      'over_limit_entities', 'decision_load'],
    context: ['functions', 'files', 'sloc'],
    nullable: ['cc_p50', 'cc_p90', 'cc_max', 'over_limit_fraction', 'excess_per_ksloc'],
    flags: []
  },
  duplication: {
    extensive: ['duplicated_lines', 'duplicated_tokens', 'exact_lines', 'parameterized_lines', 'clone_groups'],
    context: ['eligible_lines', 'eligible_tokens'],
    nullable: ['duplicated_fraction'],
    flags: ['clone_search_truncated']
  },
  review: {
    extensive: ['review_sites', 'handlers', 'placeholders', 'suppressions', 'comment_spans'],
    context: ['sloc', 'advisory_comments'],
    nullable: ['sites_per_ksloc'],
    flags: []
  }
} as const

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function isStringList(value: unknown): value is string[] {
  return Array.isArray(value) && value.every((entry) => typeof entry === 'string')
}

function isCount(value: unknown): value is number {
  return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0
}

function isU32(value: unknown): value is number {
  return isCount(value) && value <= 0xffffffff
}

function isRate(value: unknown): value is number | null {
  return value === null || (typeof value === 'number' && Number.isFinite(value) && value >= 0)
}

function isBoolean(value: unknown): value is boolean {
  return typeof value === 'boolean'
}

function isFamily(value: unknown): value is keyof typeof familyFields {
  return typeof value === 'string' && Object.hasOwn(familyFields, value)
}

function isOneOf<T>(value: unknown, choices: readonly T[]): value is T {
  return choices.some((choice) => choice === value)
}

function readFields<T>(
  record: Record<string, unknown>, fields: readonly string[], accepts: (value: unknown) => value is T, invalid: () => Error
): Record<string, T> {
  return Object.fromEntries(fields.map((field) => {
    const value = record[field]
    if (!accepts(value)) throw invalid()
    return [field, value]
  }))
}

function readSummary(value: unknown, invalid: () => Error): EvidenceSummary {
  if (!isRecord(value)) throw invalid()
  const { structural_excess, over_limit_entities, duplicated_lines, review_sites, findings_count, partial } = value
  if (!isU32(structural_excess) || !isU32(over_limit_entities) || !isU32(duplicated_lines) ||
      !isU32(review_sites) || !isU32(findings_count) || typeof partial !== 'boolean') throw invalid()
  return {
    structuralExcess: structural_excess, overLimitEntities: over_limit_entities,
    duplicatedLines: duplicated_lines, reviewSites: review_sites, findingsCount: findings_count, partial
  }
}

function readFamily(value: unknown, invalid: () => Error): EvidenceFamily {
  if (!isRecord(value)) throw invalid()
  const { family, status, reasons, extensive, context, summary } = value
  if (!isFamily(family) || !isOneOf(status, familyStatuses) || !isStringList(reasons) || typeof summary !== 'string') throw invalid()
  if (!isRecord(extensive) || !isRecord(context)) throw invalid()
  const fields = familyFields[family]
  return {
    family, status, reasons, summary,
    extensive: readFields(extensive, fields.extensive, isCount, invalid),
    context: {
      ...readFields(context, fields.context, isCount, invalid),
      ...readFields(context, fields.nullable, isRate, invalid),
      ...readFields(context, fields.flags, isBoolean, invalid)
    }
  }
}

function readFamilies(values: unknown[], invalid: () => Error): EvidenceFamily[] {
  const families = values.map((family) => readFamily(family, invalid))
  if (new Set(families.map(({ family }) => family)).size !== families.length) throw invalid()
  return families
}

function readFile(value: unknown, invalid: () => Error): SlopFileRow {
  if (!isRecord(value)) throw invalid()
  const { path, language, status, is_test } = value
  if (typeof path !== 'string' || typeof language !== 'string' || !isOneOf(status, fileStatuses) ||
      typeof is_test !== 'boolean') throw invalid()
  const { sloc, max_cc, decision_load, structural_excess, duplicated_lines, review_sites, findings } =
    readFields(value, fileCounters, isCount, invalid)
  return {
    path, language, status, isTest: is_test, sloc, maxCc: max_cc, decisionLoad: decision_load,
    structuralExcess: structural_excess, duplicatedLines: duplicated_lines, reviewSites: review_sites, findings
  }
}

export function debt(evidence: ExtensiveDebt): number {
  return evidence.structuralExcess + evidence.duplicatedLines + evidence.reviewSites
}

function compareFiles(a: SlopFileRow, b: SlopFileRow): number {
  return debt(b) - debt(a) || b.findings - a.findings || b.sloc - a.sloc || (a.path < b.path ? -1 : Number(a.path > b.path))
}

export function isHotspot(file: SlopFileRow): boolean {
  return debt(file) > 0 || file.findings > 0
}

function topFiles(rows: SlopFileRow[]): SlopFileRow[] {
  const hotspots = rows.filter(isHotspot)
  const candidates = hotspots.length > 0 ? hotspots : rows
  const production = candidates.filter((file) => !file.isTest)
  return (production.length > 0 ? production : candidates).sort(compareFiles).slice(0, 5)
}

export function readEvidence(doc: Record<string, unknown>, invalid: () => Error): SlopEvidence {
  const { families, files, findings, reasons, partial, root, scope, changed_only } = doc
  if (!isOneOf(scope, scopes) || !isBoolean(changed_only)) throw invalid()
  if (typeof root !== 'string' || root.trim() === '' || typeof partial !== 'boolean' ||
      !Array.isArray(families) || !Array.isArray(files) || !isStringList(findings) || !isStringList(reasons)) throw invalid()
  const summary = readSummary(doc.summary, invalid)
  const rows = files.map((file) => readFile(file, invalid))
  return {
    version: 2, schemaVersion: EVIDENCE_SCHEMA, legacy: false, partial, summary,
    families: readFamilies(families, invalid), reasons, topFiles: topFiles(rows),
    filesCount: rows.length, findings, findingsCount: summary.findingsCount
  }
}

export function isPartial(report: SlopDisplay): boolean {
  return report.partial || (!report.legacy && report.summary.partial)
}

export function isCleanEvidence(report: SlopDisplay): boolean {
  return !report.legacy && !isPartial(report) && debt(report.summary) === 0 && report.summary.findingsCount === 0
}

export function formatEvidence(report: SlopDisplay): string {
  const suffix = isPartial(report) ? ' (partial)' : ''
  if (report.legacy) return `${report.index}/100 (v1)${suffix}`
  if (isCleanEvidence(report)) return 'clean'
  const total = debt(report.summary)
  const count = report.summary.findingsCount
  const label = total === 0 && count > 0 ? `${count} ${count === 1 ? 'finding' : 'findings'}` : `${total} debt`
  return label + suffix
}

export function formatChangedEvidence(report: SlopDisplay, separator: string): string {
  const evidence = formatEvidence(report)
  if (report.filesCount === null || (report.filesCount === 0 && isCleanEvidence(report))) return evidence
  return `diff ${report.filesCount}f${separator}${evidence}`
}
