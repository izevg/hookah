// Mounts src/panel.tsx over a mock worker.
import { assert, mockHost, mount, test } from 'orca/testing'
import * as panel from '../src/panel'
import type { SlopSummary, WorktreeList, WorktreeRow } from '../src/protocol'

const scores: SlopSummary = {
  index: 68, partial: true, scoringVersion: '1', findingsCount: 3,
  dimensions: [
    { dimension: 'complexity_erosion', points: 18, normalized: 80, degraded: false, summary: '' },
    { dimension: 'duplication', points: 22, normalized: 85, degraded: false, summary: '' },
    { dimension: 'ai_hygiene', points: 17, normalized: 70, degraded: true, summary: '' },
    { dimension: 'safety_escapes', points: 11, normalized: 60, degraded: false, summary: '' }
  ],
  topFiles: [{ path: 'src/hot.rs', score: 24, sloc: 200, maxCc: 13, findings: 3 }]
}

const row = (over: Partial<WorktreeRow> = {}): WorktreeRow => ({
  workspaceId: 'w1',
  name: 'feat',
  branch: 'feature/feat',
  path: '/repo/feat',
  overall: 'fail',
  problems: 2,
  atMs: 1000,
  running: false,
  statusError: null,
  checkError: null,
  projects: [{
    root: '/repo/feat/src',
    status: { phase: 'stop', standing: 'fail', problems: 2, detail: null, atMs: 1000, lines: ['a.rs:1: x'] },
    toolchain: {
      project: '/repo/feat/src', ecosystem: 'rust', cache: 'hit',
      tools: [{ kind: 'lint', name: 'clippy' }],
      missing: [{ kind: 'mutation', name: 'cargo-mutants', hint: 'cargo install cargo-mutants' }]
    },
    health: [
      { kind: 'lint', name: 'clippy', state: 'fail', count: 2, hint: null },
      { kind: 'mutation', name: 'cargo-mutants', state: 'missing', count: 0, hint: 'cargo install cargo-mutants' }
    ]
  }],
  agentHooks: [{ harness: 'claude', scope: null }, { harness: 'codex', scope: 'project' }],
  slop: { overall: scores, changed: { ...scores, index: 12, partial: false } },
  ...over
})

const unchecked = (workspaceId: string, name: string): WorktreeRow => row({
  workspaceId, name, branch: name, path: `/repo/${name}`,
  overall: null, problems: 0, atMs: null, projects: [],
  agentHooks: [], slop: { overall: null, changed: null }
})

function listing(worktrees: WorktreeRow[], focusedWorkspaceId = 'w1'): WorktreeList {
  return { worktrees, focusedWorkspaceId, projectId: 'p', error: null }
}

type View = Awaited<ReturnType<typeof mount>>

async function verifyRender(view: View) {
  assert.deepEqual(view.errors, [])
  assert.deepEqual(view.refusals, [])
  await view.unmount()
}

test('shows the KPI strip, tools, installed hooks, sloppiness and active findings', async () => {
  let worktree = row()
  const setups: string[] = []
  const host = mockHost({
    requests: {
      'hookah.list': () => listing([worktree]),
      'hookah.setup': ({ workspaceId }) => {
        setups.push(workspaceId)
        worktree = row({
          agentHooks: [{ harness: 'claude', scope: null }, { harness: 'codex', scope: null }, { harness: 'kimi', scope: 'user' }]
        })
        return { ok: true, message: 'Restart the agent so it reads the new hooks.' }
      }
    }
  })
  const view = await mount(panel, { host })
  assert.ok(view.find({ type: 'Grid', text: /Checks.*Tools.*Sloppiness/ }))
  assert.ok(view.find({ type: 'Badge', text: '2 problems' }))
  assert.ok(view.find({ type: 'Badge', text: 'rust' }))
  assert.ok(view.find({ text: 'feature/feat' }))
  assert.ok(view.find({ type: 'RelativeTime' }))
  assert.ok(view.find({ text: '1 active' }))
  assert.ok(view.find({ text: '1 missing' }))
  assert.equal(view.find({ type: 'Table', label: 'Tool health' })?.text.includes('2 issues'), true)
  assert.equal(view.find({ type: 'Table', label: 'Tool health' })?.text.includes('cargo-mutants'), true)
  assert.ok(view.find({ label: 'Install hints' }))
  assert.ok(view.find({ text: 'claude ok' }))
  assert.ok(view.find({ text: 'codex missing' }))
  assert.equal(view.find({ type: 'Progress', label: 'Sloppiness index' })?.props.value, 68)
  assert.ok(view.find({ type: 'Badge', text: 'partial' }))
  assert.ok(view.find({ text: 'Changed files: 12/100' }))
  assert.match(view.find({ type: 'KeyValue', label: 'Dimensions' })?.text ?? '', /Complexity & Erosion.*18 pts.*Duplication.*AI Hygiene.*Safety Escapes/)
  assert.deepEqual(view.rowsOf({ type: 'Table', label: 'Hotspot files' }), ['src/hot.rs'])
  assert.ok(view.find({ type: 'Card', label: 'Active findings', text: /a\.rs:1: x/ }))
  assert.equal(view.find({ type: 'Table', label: 'Project worktrees' }), null)

  await view.press({ text: 'Setup hooks' })
  assert.deepEqual(setups, ['w1'])
  assert.ok(view.find({ text: 'codex ok' }))
  assert.ok(view.find({ text: 'kimi needs user hooks' }))
  assert.equal(view.find({ text: 'Setup hooks' }), null)
  await verifyRender(view)
})

test('a changed-files score remains visible when the overall score is unavailable', async () => {
  const worktree = row({ slop: { overall: null, changed: { ...scores, index: 0, partial: false } } })
  const host = mockHost({ requests: { 'hookah.list': () => listing([worktree]) } })
  const view = await mount(panel, { host })
  assert.equal(view.find({ type: 'Progress', label: 'Changed files sloppiness index' })?.props.value, 0)
  assert.ok(view.find({ type: 'Text', text: 'Changed files: 0/100' }))
  assert.equal(view.find({ type: 'Badge', text: 'partial' }), null)
  await verifyRender(view)
})

test('an unchecked worktree can be checked when sloppiness data is unavailable', async () => {
  const started: string[] = []
  const host = mockHost({
    requests: {
      'hookah.list': () => listing([unchecked('w1', 'feat')]),
      'hookah.check': ({ workspaceId }) => {
        started.push(workspaceId)
        return { started: true, error: null }
      }
    }
  })
  const view = await mount(panel, { host })
  assert.ok(view.find({ type: 'Badge', text: 'Unchecked' }))
  assert.ok(view.find({ type: 'Grid', text: /Sloppiness.*\u2014/ }))
  assert.equal(view.find({ type: 'Card', label: 'Sloppiness' }), null)
  assert.equal(view.find({ type: 'Card', label: 'Active findings' }), null)
  assert.equal(view.find({ type: 'Table', label: 'Project worktrees' }), null)
  await view.press({ text: 'Check now' })
  assert.deepEqual(started, ['w1'])
  await verifyRender(view)
})

test('inspects a same-project sibling and returns to the focused worktree', async () => {
  const sibling = unchecked('w2', 'fix')
  let data = listing([row(), sibling])
  const inspected: string[] = []
  const host = mockHost({
    requests: {
      'hookah.list': () => data,
      'hookah.inspect': ({ workspaceId }) => {
        inspected.push(workspaceId)
        return { worktree: sibling, error: null }
      }
    }
  })
  const view = await mount(panel, { host })
  const siblings = { type: 'Table', label: 'Project worktrees' }
  assert.deepEqual(view.rowsOf(siblings), ['w2'])
  await view.selectRows(siblings, ['w2'])
  assert.deepEqual(inspected, ['w2'])
  assert.ok(view.find({ type: 'Heading', text: 'fix' }))
  assert.equal(view.find({ text: /a\.rs:1: x/ }), null)
  await view.press({ text: 'Back to focused' })
  assert.ok(view.find({ type: 'Heading', text: 'feat' }))

  await view.selectRows(siblings, ['w2'])
  data = { ...listing([unchecked('w3', 'main')], 'w3'), projectId: 'new-project' }
  await view.post('hookah.changed', { workspaceId: null })
  assert.ok(view.find({ type: 'Heading', text: 'main' }))
  assert.equal(view.find(siblings), null)
  assert.equal(view.find({ text: 'Back to focused' }), null)
  await verifyRender(view)
})

test('manual refresh and worker events replace the visible results', async () => {
  let worktree = row()
  const host = mockHost({ requests: { 'hookah.list': () => listing([worktree]) } })
  const view = await mount(panel, { host })
  assert.ok(view.find({ text: /a\.rs:1: x/ }))
  worktree = row({ overall: 'degraded', problems: 0, projects: [{
    root: '/repo/feat', toolchain: null, health: [],
    status: { phase: 'edit', standing: 'degraded', problems: 0, atMs: 2000, detail: 'tool timed out', lines: [] }
  }] })
  await view.press({ label: 'Refresh' })
  assert.ok(view.find({ text: 'tool timed out' }))
  assert.equal(view.find({ text: /a\.rs:1: x/ }), null)

  worktree = row({ overall: 'pass', problems: 0, projects: [] })
  await view.post('hookah.changed', { workspaceId: 'w1' })
  assert.ok(view.find({ type: 'Badge', text: 'Passed' }))
  assert.equal(view.find({ type: 'Card', label: 'Active findings' }), null)
  await verifyRender(view)
})

test('distinguishes an unavailable executable, a failed status read and a failed check', async () => {
  let data: WorktreeList = { ...listing([unchecked('w1', 'feat')]), error: 'cannot run hookah' }
  const host = mockHost({ requests: { 'hookah.list': () => data } })
  const view = await mount(panel, { host })
  assert.ok(view.find({ type: 'Callout', text: /cannot run hookah/ }))

  data = listing([row({ overall: null, projects: [], statusError: 'could not read status' })])
  await view.post('hookah.changed', { workspaceId: 'w1' })
  assert.ok(view.find({ type: 'Callout', text: /could not read status/ }))
  assert.equal(view.find({ text: /cannot run hookah/ }), null)

  data = listing([row({ checkError: 'check timed out' })])
  await view.post('hookah.changed', { workspaceId: 'w1' })
  assert.ok(view.find({ type: 'Callout', text: /check timed out/ }))
  assert.ok(view.find({ type: 'Code', text: /a\.rs:1: x/ }))
  await verifyRender(view)
})
