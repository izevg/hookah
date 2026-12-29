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
  ['null summary', { ...SLOP, summary: null }],
  ['negative structural_excess', { ...SLOP, summary: { ...SLOP.summary, structural_excess: -1 } }],
  ['fractional duplicated_lines', { ...SLOP, summary: { ...SLOP.summary, duplicated_lines: 1.5 } }],
  ['overflowing review_sites', { ...SLOP, summary: { ...SLOP.summary, review_sites: 0x100000000 } }],
  ['null file', { ...SLOP, files: [null] }],
  ['non-boolean is_test', { ...SLOP, files: [{ ...SLOP.files[0], is_test: 0 }] }],
  ['negative decision_load', { ...SLOP, files: [{ ...SLOP.files[0], decision_load: -1 }] }],
  ['null family', { ...SLOP, families: [null] }],
  ['missing extensive counters', { ...SLOP, families: [{ ...SLOP.families[0], extensive: {} }] }],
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
