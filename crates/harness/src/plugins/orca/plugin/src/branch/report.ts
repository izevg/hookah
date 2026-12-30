import type { BranchReport, FindingLocation, LineInterval } from '../protocol'
import { EVIDENCE_SCHEMA, readEvidence } from '../slop/parse'

const countNames = ['before', 'after', 'shared', 'added', 'modified', 'renamed', 'deleted'] as const

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function isCount(value: unknown): value is number {
  return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0
}

export function isPosition(value: unknown): value is number {
  return isCount(value) && value > 0 && value <= 0xffffffff
}

function isRange(value: unknown): value is LineInterval {
  return Array.isArray(value) && value.length === 2
    && isPosition(value[0]) && isPosition(value[1]) && value[0] <= value[1]
}

function nonEmpty(value: unknown): value is string {
  return typeof value === 'string' && value.trim() !== ''
}

function readCounts(touchedFiles: unknown, invalid: () => Error): BranchReport['touchedFiles'] {
  if (!isRecord(touchedFiles)) throw invalid()
  const counts = countNames.map((key) => {
    const count = touchedFiles[key]
    if (!isCount(count)) throw invalid()
    return [key, count]
  })
  const files: BranchReport['touchedFiles'] = Object.fromEntries(counts)
  const { before, after, shared, added, modified, renamed, deleted } = files
  if (shared !== modified + renamed || before !== shared + deleted || after !== shared + added) throw invalid()
  return files
}

function readLines(changedLines: unknown, invalid: () => Error): BranchReport['changedLines'] {
  if (!isRecord(changedLines)) throw invalid()
  const lines = Object.entries(changedLines).map(([path, ranges]) => {
    if (!nonEmpty(path) || !Array.isArray(ranges) || !ranges.every(isRange)) throw invalid()
    return [path, ranges]
  })
  return Object.fromEntries(lines)
}

function side(raw: unknown, root: unknown, invalid: () => Error) {
  if (!isRecord(raw) || raw.v !== 2 || raw.schema_version !== EVIDENCE_SCHEMA
    || raw.scope !== 'branch' || raw.root !== root) throw invalid()
  const report = readEvidence(raw, invalid)
  if (report.selection.mode !== 'branch' || report.selection.peerUniverse !== 'branch') throw invalid()
  if (report.partial !== report.summary.partial) throw invalid()
  return report
}

function branchData(doc: Record<string, unknown>, invalid: () => Error) {
  if (doc.v !== 2 || doc.schema_version !== EVIDENCE_SCHEMA || doc.scope !== 'branch'
    || typeof doc.partial !== 'boolean' || !isRecord(doc.branch)) throw invalid()
  return doc.branch
}

export type BranchTarget = { base: string; includeUncommitted: boolean }

export function readBranch(doc: Record<string, unknown>, invalid: () => Error, expected?: BranchTarget): BranchReport {
  const branch = branchData(doc, invalid)
  const { requested_base, resolved_base, merge_base, target, include_uncommitted } = branch
  if (!nonEmpty(requested_base) || !nonEmpty(resolved_base) || !nonEmpty(merge_base)
    || (target !== 'head' && target !== 'working_tree') || include_uncommitted !== (target === 'working_tree')) throw invalid()
  if (expected && (requested_base !== expected.base || include_uncommitted !== expected.includeUncommitted)) throw invalid()
  const before = side(branch.before, doc.root, invalid)
  const after = side(branch.after, doc.root, invalid)
  if (doc.partial !== (before.partial || after.partial)) throw invalid()
  return {
    requestedBase: requested_base, resolvedBase: resolved_base, mergeBase: merge_base,
    target, includeUncommitted: include_uncommitted,
    before, after,
    touchedFiles: readCounts(branch.touched_files, invalid), changedLines: readLines(branch.changed_lines, invalid)
  }
}

export function parseFinding(text: string, selectedPaths: ReadonlySet<string>): {
  location: FindingLocation; message: string
} | null {
  for (const match of text.matchAll(/:(\d+)(?::(\d+))?: /g)) {
    const index = match.index ?? 0
    const path = text.slice(0, index)
    if (!selectedPaths.has(path)) continue
    const line = Number(match[1])
    const column = match[2] === undefined ? null : Number(match[2])
    if (!isPosition(line) || (column !== null && !isPosition(column))) return null
    return { location: { path, line, column }, message: text.slice(index + match[0].length) }
  }
  return null
}

export function safeLocation(location: FindingLocation): boolean {
  if (typeof location.path !== 'string' || /[\\:\x00-\x1f\x7f]/.test(location.path)) return false
  return location.path.split('/').every((part) => part !== '' && part !== '.' && part !== '..')
    && isPosition(location.line) && (location.column === null || isPosition(location.column))
}

export function onChangedLine(location: FindingLocation, changedLines: BranchReport['changedLines']): boolean {
  const ranges = Object.hasOwn(changedLines, location.path) ? changedLines[location.path] : []
  return ranges.some(([start, end]) => start <= location.line && location.line <= end)
}
