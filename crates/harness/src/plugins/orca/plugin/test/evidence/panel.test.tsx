import { assert, mockHost, mount, test } from 'orca/testing'
import * as panel from '../../src/panel'
import { parseSlop } from '../../src/hookah'
import { slopDocument, slopFile, slopJson } from '../fixtures/hookah'
import { listing, row, tabs, verifyRender } from '../fixtures/panel'

test('Slop switches between project and changed reports and expands findings', async () => {
  const host = mockHost({ requests: { 'hookah.list': () => listing([row()]) } })
  const view = await mount(panel, { host })
  const hotspots = { type: 'Table', label: 'Hotspot files' }
  const findings = { type: 'Collapsible', label: 'Findings (1)' }

  await view.press({ text: 'Details' })
  const project = {
    tab: view.valueOf(tabs),
    excess: view.find({ type: 'Text', text: '42' }),
    peers: view.find({ type: 'Text', text: '1 file \u00b7 project peers' }),
    partial: view.find({ type: 'Badge', text: 'Partial' }),
    structural: view.find({ text: 'Structural' }),
    duplication: view.find({ text: 'Duplication' }),
    review: view.find({ text: 'Review' }),
    dupLines: view.find({ type: 'Text', text: '24' }),
    reviewSites: view.find({ type: 'Text', text: '2' }),
    reason: view.find({ text: 'Clone search budget exhausted' }),
    incomplete: view.find({ type: 'Badge', text: 'incomplete' }),
    dupProgress: view.find({ type: 'Progress', label: 'Duplicated eligible lines' })?.props.value,
    legacyScore: view.find({ text: /\/100/ }),
    debtText: view.find({ text: /debt/ }),
    rows: view.rowsOf(hotspots),
    cols: view.columnsOf(hotspots, { width: 300 }),
    findingsDefaultOpen: view.find(findings)?.props.defaultOpen
  }
  await view.toggle(findings)
  const expandedFinding = view.find({ type: 'Code', text: 'src/hot.rs:10: repeated block' })
  await view.press({ text: 'Changed' })
  const changed = {
    excess: view.find({ type: 'Text', text: '12' }),
    reason: view.find({ text: 'Clone search budget exhausted' }),
    dupProgress: view.find({ type: 'Progress', label: 'Duplicated eligible lines' })?.props.value
  }

  assert.equal(project.tab, 'slop')
  assert.ok(project.excess)
  assert.ok(project.peers)
  assert.ok(project.partial)
  assert.ok(project.structural)
  assert.ok(project.duplication)
  assert.ok(project.review)
  assert.ok(project.dupLines)
  assert.ok(project.reviewSites)
  assert.ok(project.reason)
  assert.ok(project.incomplete)
  assert.equal(project.dupProgress, 12)
  assert.equal(project.legacyScore, null)
  assert.equal(project.debtText, null)
  assert.deepEqual(project.rows, ['src/hot.rs'])
  assert.deepEqual(project.cols, ['file', 'excess', 'findings'])
  assert.equal(project.findingsDefaultOpen, false)
  assert.ok(expandedFinding)
  assert.ok(changed.excess)
  assert.equal(changed.reason, null)
  assert.equal(changed.dupProgress, 0)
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
  const heading = view.find({ type: 'Heading', text: 'External analyzers' })
  const polyscanScore = view.find({ type: 'Progress', label: 'polyscan health score' })?.props.value
  const otherScore = view.find({ type: 'Progress', label: 'other health score' })
  const ruleBadge = view.find({ type: 'Badge', text: 'polyscan/check (2)' })
  const missingDetail = view.find({ type: 'Text', text: 'Tool missing' })
  await view.toggle({ type: 'Collapsible', label: 'polyscan findings' })
  const findingLine = view.find({ type: 'Code', text: /src\/app\.rs:2/ })

  assert.ok(heading)
  assert.equal(polyscanScore, 72)
  assert.equal(otherScore, null)
  assert.ok(ruleBadge)
  assert.ok(missingDetail)
  assert.ok(findingLine)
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

  const overviewNotice = view.find({ type: 'Text', text: 'Changed: no changes' })
  await view.select(tabs, 'slop')
  const cleanBadge = view.find({ type: 'Badge', text: 'Working tree clean' })
  const emptyState = view.find({ type: 'EmptyState', text: /No changed files/ })
  const legacyScore = view.find({ text: /\/100/ })
  const progress = view.find({ type: 'Progress' })

  assert.ok(overviewNotice)
  assert.ok(cleanBadge)
  assert.ok(emptyState)
  assert.equal(legacyScore, null)
  assert.equal(progress, null)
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
