import type {
  CloneBucket, DecisionBin, DuplicationContext, EvidenceFamily, EvidenceSummary, ExternalAnalyzer, FamilyStatus,
  MetricPopulation, ReviewContext, ReviewSitesContext, RoleEvidenceSummary, SlopEvidence,
  SlopFileRow, SlopSelection, StructuralContext
} from '../protocol'
import { topFiles } from './evidence'

export const EVIDENCE_SCHEMA = '2.0.0-evidence'

const familyStatuses = ['complete', 'empty', 'disabled', 'unsupported', 'incomplete', 'unavailable'] as const
const fileStatuses = ['complete', 'incomplete', 'unsupported', 'not_applicable'] as const
const bucketStatuses = ['complete', 'disabled', 'incomplete_peer', 'truncated'] as const
const bucketRoles = ['production', 'test'] as const
const externalStatuses = ['pass', 'ok', 'fail', 'skipped', 'timeout', 'error', 'unavailable'] as const
const scopes = ['project', 'changed', 'path', 'branch'] as const
const peerUniverses = ['project', 'local', 'branch'] as const
const metricNames = ['cc', 'nesting', 'arity', 'function_sloc', 'file_sloc'] as const
const fileCounters = ['sloc', 'decision_load', 'structural_excess', 'duplicated_lines', 'review_sites', 'findings'] as const
const bucketCounters = [
  'eligible_tokens', 'eligible_lines', 'exact_tokens', 'exact_lines',
  'parameterized_tokens', 'parameterized_lines', 'union_tokens', 'union_lines'
] as const
const structuralExtensive = [
  'cc_excess', 'nesting_excess', 'arity_excess', 'function_sloc_excess',
  'file_sloc_excess', 'over_limit_entities', 'decision_load', 'decision_events'
] as const
const duplicationExtensive = [
  'duplicated_lines', 'duplicated_tokens', 'exact_lines', 'exact_tokens',
  'parameterized_lines', 'parameterized_tokens', 'clone_groups'
] as const
const reviewExtensive = [
  'review_sites', 'handlers', 'placeholders', 'suppressions', 'comment_spans', 'suppression_affected_lines'
] as const

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function isNonEmptyString(value: unknown): value is string {
  return typeof value === 'string' && value.trim() !== ''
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

function isNullableCount(value: unknown): value is number | null {
  return value === null || isCount(value)
}

function isRate(value: unknown): value is number | null {
  return value === null || (typeof value === 'number' && Number.isFinite(value) && value >= 0)
}

function isFraction(value: unknown): value is number | null {
  return isRate(value) && (value === null || value <= 1)
}

function isHealthScore(value: unknown): value is number | null {
  return isNullableCount(value) && (value === null || value <= 100)
}

function isBoolean(value: unknown): value is boolean {
  return typeof value === 'boolean'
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

function readRoleSummary(value: unknown, invalid: () => Error): RoleEvidenceSummary {
  if (!isRecord(value)) throw invalid()
  const fields = readFields(value, [
    'files', 'measured_files', 'structural_excess', 'over_limit_entities',
    'duplicated_lines', 'review_sites', 'findings_count'
  ], isU32, invalid)
  return {
    files: fields.files, measuredFiles: fields.measured_files,
    structuralExcess: fields.structural_excess, overLimitEntities: fields.over_limit_entities,
    duplicatedLines: fields.duplicated_lines, reviewSites: fields.review_sites, findingsCount: fields.findings_count
  }
}

function readSummary(value: unknown, invalid: () => Error): EvidenceSummary {
  if (!isRecord(value) || !isBoolean(value.partial)) throw invalid()
  const fields = readFields(value, [
    'structural_excess', 'over_limit_entities', 'duplicated_lines', 'review_sites',
    'findings_count', 'total_findings', 'measured_production_files', 'measured_test_files'
  ], isU32, invalid)
  return {
    structuralExcess: fields.structural_excess, overLimitEntities: fields.over_limit_entities,
    duplicatedLines: fields.duplicated_lines, reviewSites: fields.review_sites,
    findingsCount: fields.findings_count, totalFindings: fields.total_findings,
    measuredProductionFiles: fields.measured_production_files, measuredTestFiles: fields.measured_test_files,
    production: readRoleSummary(value.production, invalid),
    test: readRoleSummary(value.test, invalid),
    partial: value.partial
  }
}

function readSelection(value: unknown, invalid: () => Error): SlopSelection {
  if (!isRecord(value)) throw invalid()
  const { mode, selected_paths, peer_universe, total_files, displayed_files } = value
  if (!isOneOf(mode, scopes) || !isStringList(selected_paths) || !isOneOf(peer_universe, peerUniverses)) throw invalid()
  if (!isCount(total_files) || !isCount(displayed_files) || displayed_files > total_files) throw invalid()
  return {
    mode, selectedPaths: selected_paths, peerUniverse: peer_universe,
    totalFiles: total_files, displayedFiles: displayed_files
  }
}

function validBucketHeader(value: Record<string, unknown>): boolean {
  const { role, language, status, clone_search_truncated, truncation_reason } = value
  return isOneOf(role, bucketRoles) && isNonEmptyString(language) && isOneOf(status, bucketStatuses)
    && isBoolean(clone_search_truncated) && (truncation_reason === null || typeof truncation_reason === 'string')
}

function readBucket(value: unknown, invalid: () => Error): CloneBucket {
  if (!isRecord(value) || !validBucketHeader(value)) throw invalid()
  const { peers, unavailable_peers } = value
  if (!isStringList(peers) || !Array.isArray(unavailable_peers) || !unavailable_peers.every(isCount)) throw invalid()
  const c = readFields(value, bucketCounters, isCount, invalid)
  return {
    role: value.role as CloneBucket['role'],
    language: value.language as string,
    status: value.status as CloneBucket['status'],
    cloneSearchTruncated: value.clone_search_truncated as boolean,
    truncationReason: value.truncation_reason as string | null,
    peers, unavailablePeers: unavailable_peers,
    eligibleTokens: c.eligible_tokens, eligibleLines: c.eligible_lines,
    exactTokens: c.exact_tokens, exactLines: c.exact_lines,
    parameterizedTokens: c.parameterized_tokens, parameterizedLines: c.parameterized_lines,
    unionTokens: c.union_tokens, unionLines: c.union_lines
  }
}

function readMetricPopulation(value: unknown, invalid: () => Error): MetricPopulation {
  if (!isRecord(value)) throw invalid()
  const c = readFields(value, ['excess', 'over_limit', 'n'], isCount, invalid)
  const q = readFields(value, ['p50', 'p90', 'max'], isNullableCount, invalid)
  return { excess: c.excess, over_limit: c.over_limit, n: c.n, p50: q.p50, p90: q.p90, max: q.max }
}

function readDecisionBin(value: unknown, invalid: () => Error): DecisionBin {
  if (!isRecord(value) || !isCount(value.depth) || !isNonEmptyString(value.kind) || !isCount(value.count)) throw invalid()
  return { depth: value.depth, kind: value.kind, count: value.count }
}

function readStructuralContext(context: Record<string, unknown>, invalid: () => Error): StructuralContext {
  const counts = readFields(context, ['functions', 'files', 'sloc'], isCount, invalid)
  const rates = readFields(context, ['cc_p50', 'cc_p90', 'cc_max', 'excess_per_ksloc'], isRate, invalid)
  if (!isFraction(context.over_limit_fraction)) throw invalid()
  if (!isRecord(context.metrics) || !Array.isArray(context.decision_histogram)) throw invalid()
  const metrics = Object.fromEntries(
    metricNames.map((name) => [name, readMetricPopulation((context.metrics as Record<string, unknown>)[name], invalid)])
  ) as StructuralContext['metrics']
  return {
    functions: counts.functions, files: counts.files, sloc: counts.sloc,
    cc_p50: rates.cc_p50, cc_p90: rates.cc_p90, cc_max: rates.cc_max,
    over_limit_fraction: context.over_limit_fraction, excess_per_ksloc: rates.excess_per_ksloc,
    metrics, decision_histogram: context.decision_histogram.map((bin) => readDecisionBin(bin, invalid))
  }
}

function readDuplicationContext(context: Record<string, unknown>, invalid: () => Error): DuplicationContext {
  const counts = readFields(context, ['eligible_lines', 'eligible_tokens'], isCount, invalid)
  if (!isFraction(context.duplicated_fraction) || !isBoolean(context.clone_search_truncated)) throw invalid()
  return {
    eligible_lines: counts.eligible_lines, eligible_tokens: counts.eligible_tokens,
    duplicated_fraction: context.duplicated_fraction, clone_search_truncated: context.clone_search_truncated
  }
}

function readReviewSites(value: unknown, invalid: () => Error): ReviewSitesContext {
  if (!isRecord(value) || !isCount(value.omitted)) throw invalid()
  const arrays = ['handlers', 'placeholders', 'suppressions', 'comment_spans', 'comment_regions'] as const
  const lists = Object.fromEntries(arrays.map((key) => {
    const entry = value[key]
    if (!Array.isArray(entry) || !entry.every(isRecord)) throw invalid()
    return [key, entry]
  })) as Omit<ReviewSitesContext, 'omitted'>
  return { ...lists, omitted: value.omitted }
}

function readReviewContext(context: Record<string, unknown>, invalid: () => Error): ReviewContext {
  const counts = readFields(context, ['sloc', 'advisory_comments'], isCount, invalid)
  if (!isRate(context.sites_per_ksloc)) throw invalid()
  return {
    sloc: counts.sloc, sites_per_ksloc: context.sites_per_ksloc,
    advisory_comments: counts.advisory_comments, sites: readReviewSites(context.sites, invalid)
  }
}

function readFamily(value: unknown, invalid: () => Error): EvidenceFamily {
  if (!isRecord(value)) throw invalid()
  const { family, status, reasons, extensive, context, summary } = value
  if (!isOneOf(status, familyStatuses) || !isStringList(reasons) || typeof summary !== 'string') throw invalid()
  if (!isRecord(extensive) || !isRecord(context)) throw invalid()
  const base = { status: status as FamilyStatus, reasons, summary }
  if (family === 'structural') {
    return { family, ...base, extensive: readFields(extensive, structuralExtensive, isCount, invalid), context: readStructuralContext(context, invalid) }
  }
  if (family === 'duplication') {
    return { family, ...base, extensive: readFields(extensive, duplicationExtensive, isCount, invalid), context: readDuplicationContext(context, invalid) }
  }
  if (family === 'review') {
    return { family, ...base, extensive: readFields(extensive, reviewExtensive, isCount, invalid), context: readReviewContext(context, invalid) }
  }
  throw invalid()
}

function readFamilies(values: unknown[], invalid: () => Error): EvidenceFamily[] {
  const families = values.map((family) => readFamily(family, invalid))
  if (new Set(families.map(({ family }) => family)).size !== families.length) throw invalid()
  return families
}

function readFile(value: unknown, invalid: () => Error): SlopFileRow {
  if (!isRecord(value)) throw invalid()
  const { path, language, status, is_test, max_cc } = value
  if (typeof path !== 'string' || !isOneOf(status, fileStatuses) || !isBoolean(is_test)) throw invalid()
  if ((language !== null && !isNonEmptyString(language)) || !isNullableCount(max_cc)) throw invalid()
  const c = readFields(value, fileCounters, isCount, invalid)
  return {
    path, language, status, isTest: is_test, sloc: c.sloc, maxCc: max_cc, decisionLoad: c.decision_load,
    structuralExcess: c.structural_excess, duplicatedLines: c.duplicated_lines,
    reviewSites: c.review_sites, findings: c.findings
  }
}

function validEnvelopeFields(doc: Record<string, unknown>): boolean {
  return isOneOf(doc.scope, scopes) && isBoolean(doc.changed_only) && isNonEmptyString(doc.root) && isBoolean(doc.partial)
    && isU32(doc.total_findings) && isBoolean(doc.findings_truncated)
}

function validEnvelopeLists(doc: Record<string, unknown>): boolean {
  return Array.isArray(doc.families) && Array.isArray(doc.files) && Array.isArray(doc.buckets)
    && isStringList(doc.findings) && isStringList(doc.reasons)
}

function readExternal(value: unknown, invalid: () => Error): ExternalAnalyzer[] {
  if (value === undefined) return []
  if (!Array.isArray(value)) throw invalid()
  return value.map((entry: unknown) => readAnalyzer(entry, invalid))
}

function readAnalyzer(value: unknown, invalid: () => Error): ExternalAnalyzer {
  if (!isRecord(value)) throw invalid()
  const { engine, status, health_score, findings_count, findings, detail } = value
  if (!isNonEmptyString(engine) || !isOneOf(status, externalStatuses)) throw invalid()
  if (!isHealthScore(health_score)) throw invalid()
  if (!isCount(findings_count) || !isStringList(findings)) throw invalid()
  if (detail !== null && typeof detail !== 'string') throw invalid()
  return { engine, status, healthScore: health_score, findingsCount: findings_count, findings, detail }
}

export function readEvidence(doc: Record<string, unknown>, invalid: () => Error): SlopEvidence {
  if (!validEnvelopeFields(doc) || !validEnvelopeLists(doc)) throw invalid()
  const selection = readSelection(doc.selection, invalid)
  const summary = readSummary(doc.summary, invalid)
  const rows = (doc.files as unknown[]).map((file) => readFile(file, invalid))
  if (selection.displayedFiles !== rows.length) throw invalid()
  return {
    version: 2, schemaVersion: EVIDENCE_SCHEMA, legacy: false, selection, partial: doc.partial as boolean, summary,
    buckets: (doc.buckets as unknown[]).map((bucket) => readBucket(bucket, invalid)),
    families: readFamilies(doc.families as unknown[], invalid),
    reasons: doc.reasons as string[], topFiles: topFiles(rows),
    filesCount: selection.totalFiles, totalFindings: doc.total_findings as number,
    findingsTruncated: doc.findings_truncated as boolean, findings: doc.findings as string[],
    external: readExternal(doc.external, invalid)
  }
}
