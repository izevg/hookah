import { assert, test } from 'orca/testing'
import { parseSlop } from '../../src/hookah'
import { compareFiles, formatChangedEvidence, formatEvidence, isCleanEvidence } from '../../src/slop/evidence'
import { captureThrow, nativeEvidence, slopDocument, slopFile, type BucketStub } from '../fixtures/hookah'

const TEST_TRUNCATED_BUCKET: BucketStub = {
  role: 'test',
  language: 'node',
  status: 'truncated',
  clone_search_truncated: true,
  truncation_reason: 'Clone token budget exhausted',
  peers: ['a.test.ts'],
  unavailable_peers: [],
  eligible_tokens: 10,
  eligible_lines: 1,
  exact_tokens: 0,
  exact_lines: 0,
  parameterized_tokens: 0,
  parameterized_lines: 0,
  union_tokens: 0,
  union_lines: 0
}

const externalBase = slopDocument('/w', 0)
const validExternal = {
  engine: 'polyscan', status: 'timeout', health_score: 85, findings_count: 1,
  findings: ['a.rs:1: [slop] check [polyscan/check]'], detail: 'Timed out'
}

test('accepts absent and valid optional external reports', () => {
  const withoutExternal = nativeEvidence(parseSlop(JSON.stringify(externalBase), '/w'))
  const withExternal = nativeEvidence(parseSlop(JSON.stringify({ ...externalBase, external: [validExternal] }), '/w'))

  assert.deepEqual(withoutExternal.external, [])
  assert.deepEqual(withExternal.external, [{
    engine: validExternal.engine, status: validExternal.status, healthScore: 85,
    findingsCount: 1, findings: validExternal.findings, detail: validExternal.detail
  }])
})

const invalidExternalCases: readonly [string, unknown][] = [
  ['health_score above 100', [{ ...validExternal, health_score: 101 }]],
  ['string health_score', [{ ...validExternal, health_score: '85' }]],
  ['negative findings_count', [{ ...validExternal, findings_count: -1 }]],
  ['non-string finding entry', [{ ...validExternal, findings: [4] }]],
  ['unknown analyzer status', [{ ...validExternal, status: 'unknown' }]],
  ['non-string detail', [{ ...validExternal, detail: 1 }]],
  ['null external list', null]
]

for (const [name, external] of invalidExternalCases) {
  test(`rejects external report with ${name}`, () => {
    const error = captureThrow(() => parseSlop(JSON.stringify({ ...externalBase, external }), '/w'))

    assert.ok(error instanceof Error)
    assert.match(error.message, /unexpected/)
  })
}

test('accepts nullable max_cc and nullable language on file rows (B08)', () => {
  const doc = slopDocument('/w', 0, {
    files: [
      slopFile('src/protocol.ts', 0, { language: 'node', max_cc: null, sloc: 125 }),
      slopFile('notes.txt', 0, { language: null, status: 'unsupported', max_cc: null, sloc: 0 })
    ]
  })

  const report = nativeEvidence(parseSlop(JSON.stringify(doc), '/w'))

  assert.equal(report.topFiles[0].maxCc, null)
  assert.equal(report.topFiles[0].language, 'node')
  assert.equal(report.topFiles[1].language, null)
  assert.equal(report.topFiles[1].maxCc, null)
})

test('preserves selection peer_universe, truncated test buckets, and uncapped total_findings (M04)', () => {
  const doc = slopDocument('/w', 0, {
    scope: 'path',
    peerUniverse: 'local',
    selectedPaths: ['a.test.ts'],
    partial: true,
    buckets: [TEST_TRUNCATED_BUCKET],
    files: [slopFile('a.test.ts', 3, { is_test: true, language: 'node', max_cc: 13, findings: 1 })],
    findings: ['a.test.ts:1: [slop] warning: f has cyclomatic complexity 13 (limit 10) [slop/complexity]'],
    totalFindings: 1,
    findingsTruncated: false
  })

  const report = nativeEvidence(parseSlop(JSON.stringify(doc), '/w'))

  assert.deepEqual(report.selection, {
    mode: 'path', selectedPaths: ['a.test.ts'], peerUniverse: 'local', totalFiles: 1, displayedFiles: 1
  })
  assert.equal(report.buckets.length, 1)
  assert.equal(report.buckets[0].role, 'test')
  assert.equal(report.buckets[0].cloneSearchTruncated, true)
  assert.equal(report.buckets[0].truncationReason, 'Clone token budget exhausted')
  assert.equal(report.totalFindings, 1)
  assert.equal(report.findingsTruncated, false)
})

test('never labels test-only CC 13 finding as clean and shows test scope (M05)', () => {
  const doc = slopDocument('/w', 0, {
    files: [slopFile('a.test.ts', 3, { is_test: true, language: 'node', max_cc: 13, findings: 1 })],
    findings: ['a.test.ts:1: [slop] warning: calc has cyclomatic complexity 13 (limit 10) [slop/complexity]']
  })

  const report = nativeEvidence(parseSlop(JSON.stringify(doc), '/w'))

  assert.equal(isCleanEvidence(report), false)
  assert.equal(formatEvidence(report), 'test: 3 excess')
  assert.equal(report.totalFindings, 1)
  assert.equal(report.summary.findingsCount, 0)
  assert.equal(report.summary.test.findingsCount, 1)
})

test('distinguishes clean test-only scope from clean production and empty unmeasured scope (M05)', () => {
  const cleanTest = nativeEvidence(parseSlop(JSON.stringify(slopDocument('/w', 0, {
    files: [slopFile('a.test.ts', 0, { is_test: true, language: 'node' })]
  }))))
  const emptyScope = nativeEvidence(parseSlop(JSON.stringify(slopDocument('/w', 0, { files: [] }))))
  const cleanProd = nativeEvidence(parseSlop(JSON.stringify(slopDocument('/w', 0, {
    files: [slopFile('src/a.ts', 0, { language: 'node' })]
  }))))

  assert.equal(isCleanEvidence(cleanTest), false)
  assert.equal(formatEvidence(cleanTest), 'tests clean')
  assert.equal(isCleanEvidence(emptyScope), false)
  assert.equal(formatEvidence(emptyScope), 'unmeasured')
  assert.equal(formatChangedEvidence(emptyScope, ' '), 'no changes')
  assert.equal(isCleanEvidence(cleanProd), true)
  assert.equal(formatEvidence(cleanProd), 'clean')
})

test('orders files lexicographically by structural excess, dup lines, review sites, findings, sloc, path without additive sum (M06)', () => {
  const higherExcess = {
    path: 'z.ts', language: 'node', status: 'complete' as const, sloc: 10, maxCc: 12,
    decisionLoad: 2, structuralExcess: 2, duplicatedLines: 0, reviewSites: 0, findings: 1, isTest: false
  }
  const higherAdditiveSum = {
    path: 'a.ts', language: 'node', status: 'complete' as const, sloc: 50, maxCc: 11,
    decisionLoad: 2, structuralExcess: 1, duplicatedLines: 10, reviewSites: 5, findings: 3, isTest: false
  }

  const order = compareFiles(higherExcess, higherAdditiveSum)

  assert.equal(order < 0, true)
})

test('formats individual units and never emits the retired debt label (M06)', () => {
  const rethrow = nativeEvidence(parseSlop(JSON.stringify(slopDocument('/w', 0, {
    files: [slopFile('src/a.ts', 0, { review_sites: 1 })]
  }))))
  const combined = nativeEvidence(parseSlop(JSON.stringify(slopDocument('/w', 0, {
    files: [slopFile('src/a.ts', 2, { duplicated_lines: 12, review_sites: 1 })]
  }))))

  assert.equal(formatEvidence(rethrow), '1 review')
  assert.equal(formatEvidence(combined), '2 excess, 12 dup, 1 review')
  assert.equal(formatEvidence(rethrow).includes('debt'), false)
  assert.equal(formatEvidence(combined).includes('debt'), false)
})

test('treats clean measured UI-only scans as clean while keeping all-disabled unmeasured (R3-N1)', () => {
  const disableAllFamilies = (doc: ReturnType<typeof slopDocument>) => {
    doc.families = doc.families.map((family) => ({ ...family, status: 'disabled' as const }))
    return doc
  }
  const uiOnlyDoc = disableAllFamilies(slopDocument('/w', 0, {
    files: [slopFile('src/Button.tsx', 0, { language: 'node' })]
  }))
  const allDisabledDoc = disableAllFamilies(slopDocument('/w', 0, {
    files: [slopFile('src/Button.tsx', 0, { language: 'node' })]
  }))
  allDisabledDoc.summary.measured_production_files = 0
  allDisabledDoc.summary.production.measured_files = 0

  const uiOnly = nativeEvidence(parseSlop(JSON.stringify(uiOnlyDoc), '/w'))
  const allDisabled = nativeEvidence(parseSlop(JSON.stringify(allDisabledDoc), '/w'))

  assert.equal(isCleanEvidence(uiOnly), true)
  assert.equal(formatEvidence(uiOnly), 'clean')
  assert.equal(isCleanEvidence(allDisabled), false)
  assert.equal(formatEvidence(allDisabled), 'disabled')
})
