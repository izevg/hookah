import { assert, mockHost, mount, test } from 'orca/testing'
import * as panel from '../../src/panel'
import { parseSlop } from '../../src/hookah'
import { slopDocument, slopFile, slopJson } from '../fixtures/hookah'
import { listing, row, tabs, verifyRender } from '../fixtures/panel'

test('Slop switches between project and changed reports and expands findings', async () => {
  const host = mockHost({ requests: { 'hookah.list': () => listing([row()]) } })
  const view = await mount(panel, { host })
  await view.press({ text: 'Details' })
  assert.equal(view.valueOf(tabs), 'slop')
  assert.ok(view.find({ type: 'Text', text: '42' }))
  assert.ok(view.find({ type: 'Text', text: '1 file \u00b7 project peers' }))
  assert.ok(view.find({ type: 'Badge', text: 'Partial' }))
  assert.ok(view.find({ text: 'Structural' }))
  assert.ok(view.find({ text: 'Duplication' }))
  assert.ok(view.find({ text: 'Review' }))
  assert.ok(view.find({ type: 'Text', text: '24' }))
  assert.ok(view.find({ type: 'Text', text: '2' }))
  assert.ok(view.find({ text: 'Clone search budget exhausted' }))
  assert.ok(view.find({ type: 'Badge', text: 'incomplete' }))
  assert.equal(view.find({ type: 'Progress', label: 'Duplicated eligible lines' })?.props.value, 12)
  assert.equal(view.find({ text: /\/100/ }), null)
  assert.equal(view.find({ text: /debt/ }), null)
  const hotspots = { type: 'Table', label: 'Hotspot files' }
  assert.deepEqual(view.rowsOf(hotspots), ['src/hot.rs'])
  assert.deepEqual(view.columnsOf(hotspots, { width: 300 }), ['file', 'excess', 'findings'])
  const findings = { type: 'Collapsible', label: 'Findings (1)' }
  assert.equal(view.find(findings)?.props.defaultOpen, false)
  await view.toggle(findings)
  assert.ok(view.find({ type: 'Code', text: 'src/hot.rs:10: repeated block' }))
  await view.press({ text: 'Changed' })
  assert.ok(view.find({ type: 'Text', text: '12' }))
  assert.equal(view.find({ text: 'Clone search budget exhausted' }), null)
  assert.equal(view.find({ type: 'Progress', label: 'Duplicated eligible lines' })?.props.value, 0)
  await verifyRender(view)
})

test('Slop shows external analyzer health and listed rule counts', async () => {
  const doc = slopDocument('/repo/feat', 0)
  const external = [
    {
      engine: 'polyscan', status: 'fail', health_score: 72, findings_count: 2, detail: null,
      findings: ['src/app.rs:1: check result [polyscan/check]', 'src/app.rs:2: check result [polyscan/check]']
    },
    { engine: 'other', status: 'skipped', health_score: null, findings_count: 0, findings: [], detail: 'Tool missing' }
  ]
  const overall = parseSlop(JSON.stringify({ ...doc, external }))
  const host = mockHost({ requests: { 'hookah.list': () => listing([row({ slop: { overall, changed: null } })]) } })
  const view = await mount(panel, { host })

  await view.press({ text: 'Details' })
  assert.ok(view.find({ type: 'Heading', text: 'External analyzers' }))
  assert.equal(view.find({ type: 'Progress', label: 'polyscan health score' })?.props.value, 72)
  assert.equal(view.find({ type: 'Progress', label: 'other health score' }), null)
  assert.ok(view.find({ type: 'Badge', text: 'polyscan/check (2)' }))
  assert.ok(view.find({ type: 'Text', text: 'Tool missing' }))
  await view.toggle({ type: 'Collapsible', label: 'polyscan findings' })
  assert.ok(view.find({ type: 'Code', text: /src\/app\.rs:2/ }))
  await verifyRender(view)
})

test('Slop renders test-only findings, truncated test buckets, and N/A max CC without labeling clean', async () => {
  const testOnly = parseSlop(slopJson('/repo/feat', 0, {
    scope: 'path',
    peerUniverse: 'local',
    partial: true,
    buckets: [{
      role: 'test', language: 'node', status: 'truncated', clone_search_truncated: true,
      truncation_reason: 'Clone token budget exhausted', peers: ['a.test.ts'], unavailable_peers: [],
      eligible_tokens: 10, eligible_lines: 1, exact_tokens: 0, exact_lines: 0,
      parameterized_tokens: 0, parameterized_lines: 0, union_tokens: 0, union_lines: 0
    }],
    files: [slopFile('a.test.ts', 3, { is_test: true, language: 'node', max_cc: null, findings: 1 })],
    findings: ['a.test.ts:1: [slop] warning: high complexity']
  }))
  const worktree = row({ slop: { overall: testOnly, changed: null } })
  const host = mockHost({ requests: { 'hookah.list': () => listing([worktree]) } })
  const view = await mount(panel, { host, persisted: { workspace: { 'hookah.activeTab': 'slop' } } })

  assert.ok(view.find({ type: 'Badge', text: 'Partial' }))
  assert.ok(view.find({ type: 'Text', text: '1 file \u00b7 local peers' }))
  assert.ok(view.find({ type: 'Text', text: 'test (node): truncated - Clone token budget exhausted' }))
  assert.ok(view.find({ type: 'Collapsible', label: 'Findings (1)' }))
  assert.equal(view.find({ type: 'Collapsible', label: 'Findings (0)' }), null)
  assert.equal(view.find({ type: 'Text', text: 'clean' }), null)
  assert.match(view.find({ type: 'Table', label: 'Hotspot files' })?.text ?? '', /a\.test\.ts.*3.*N\/A/)
  await verifyRender(view)
})

test('a clean changed-files report remains visible when project evidence is unavailable', async () => {
  const changed = parseSlop(slopJson('/repo/feat', 0, { changedOnly: true, files: [] }))
  const worktree = row({ slop: { overall: null, changed } })
  const host = mockHost({ requests: { 'hookah.list': () => listing([worktree]) } })
  const view = await mount(panel, { host })
  assert.ok(view.find({ type: 'Text', text: 'Changed: no changes' }))
  await view.select(tabs, 'slop')
  assert.ok(view.find({ type: 'Badge', text: 'Working tree clean' }))
  assert.ok(view.find({ type: 'EmptyState', text: /No changed files/ }))
  assert.equal(view.find({ text: /\/100/ }), null)
  assert.equal(view.find({ type: 'Progress' }), null)
  await verifyRender(view)
})

test('restores the active tab from the workspace', async () => {
  const host = mockHost({ requests: { 'hookah.list': () => listing([row()]) } })
  const view = await mount(panel, {
    host, persisted: { workspace: { 'hookah.activeTab': 'slop' } }
  })
  assert.equal(view.valueOf(tabs), 'slop')
  assert.ok(view.find({ type: 'Text', text: '42' }))
  await verifyRender(view)
})
