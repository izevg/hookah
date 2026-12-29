import { assert, test } from 'orca/testing'
import { parseSlop } from '../../src/hookah'
import { slopDocument } from '../fixtures/hookah'

const SLOP = slopDocument('/w', 27)

function parseFailure(text: string): unknown {
  try {
    parseSlop(text)
  } catch (error) {
    return error
  }
  return null
}

const malformedDocuments: [string, unknown][] = [
  ['null document', null],
  ['unknown v, even with an index', { ...SLOP, v: 99, index: 42 }],
  ['unknown schema_version, even with an index', { ...SLOP, schema_version: '1', index: 42 }],
  ['non-numeric legacy index', { v: 1, index: '42' }],
  ['null root', { ...SLOP, root: null }],
  ['non-boolean partial', { ...SLOP, partial: 'true' }],
  ['non-string reason', { ...SLOP, reasons: [1] }],
  ['non-string finding', { ...SLOP, findings: [1] }],
  ['missing selection', { ...SLOP, selection: undefined }],
  ['unknown peer_universe', { ...SLOP, selection: { ...SLOP.selection, peer_universe: 'global' } }],
  ['displayed_files exceeding total_files', { ...SLOP, selection: { ...SLOP.selection, total_files: 0, displayed_files: 1 } }],
  ['displayed_files mismatching files length', { ...SLOP, selection: { ...SLOP.selection, total_files: 2, displayed_files: 2 } }],
  ['missing buckets', { ...SLOP, buckets: undefined }],
  ['invalid bucket role', { ...SLOP, buckets: [{ role: 'other' }] }],
  ['missing total_findings', { ...SLOP, total_findings: undefined }],
  ['non-boolean findings_truncated', { ...SLOP, findings_truncated: 0 }],
  ['null summary', { ...SLOP, summary: null }],
  ['missing summary.production', { ...SLOP, summary: { ...SLOP.summary, production: undefined } }],
  ['missing summary.test', { ...SLOP, summary: { ...SLOP.summary, test: undefined } }],
  ['negative structural_excess', { ...SLOP, summary: { ...SLOP.summary, structural_excess: -1 } }],
  ['fractional duplicated_lines', { ...SLOP, summary: { ...SLOP.summary, duplicated_lines: 1.5 } }],
  ['overflowing review_sites', { ...SLOP, summary: { ...SLOP.summary, review_sites: 0x100000000 } }],
  ['null file', { ...SLOP, files: [null] }],
  ['non-boolean is_test', { ...SLOP, files: [{ ...SLOP.files[0], is_test: 0 }] }],
  ['negative decision_load', { ...SLOP, files: [{ ...SLOP.files[0], decision_load: -1 }] }],
  ['string max_cc', { ...SLOP, files: [{ ...SLOP.files[0], max_cc: '4' }] }],
  ['negative max_cc', { ...SLOP, files: [{ ...SLOP.files[0], max_cc: -1 }] }],
  ['fractional max_cc', { ...SLOP, files: [{ ...SLOP.files[0], max_cc: 1.5 }] }],
  ['numeric language', { ...SLOP, files: [{ ...SLOP.files[0], language: 42 }] }],
  ['empty language string', { ...SLOP, files: [{ ...SLOP.files[0], language: '' }] }],
  ['whitespace language string', { ...SLOP, files: [{ ...SLOP.files[0], language: '   ' }] }],
  ['null family', { ...SLOP, families: [null] }],
  ['missing extensive counters', { ...SLOP, families: [{ ...SLOP.families[0], extensive: {} }] }],
  ['missing structural metrics', { ...SLOP, families: [{ ...SLOP.families[0], context: { ...SLOP.families[0].context, metrics: undefined } }] }],
  ['non-numeric cc_p50', { ...SLOP, families: [{ ...SLOP.families[0], context: { ...SLOP.families[0].context, cc_p50: '4' } }] }],
  ['duplicate structural family', { ...SLOP, families: [...SLOP.families, SLOP.families[0]] }],
  ['unknown scope', { ...SLOP, scope: 'workspace' }],
  ['missing scope', { ...SLOP, scope: undefined }],
  ['non-boolean changed_only', { ...SLOP, changed_only: 'false' }],
  ['missing changed_only', { ...SLOP, changed_only: undefined }]
]

for (const [name, doc] of malformedDocuments) {
  test(`rejects slop evidence with ${name}`, () => {
    const text = JSON.stringify(doc)

    const error = parseFailure(text)

    assert.deepEqual(error, new Error('unexpected `hookah slop` output'))
  })
}

test('rejects syntactically invalid slop JSON', () => {
  const error = parseFailure('not json')

  assert.ok(error instanceof SyntaxError)
})
