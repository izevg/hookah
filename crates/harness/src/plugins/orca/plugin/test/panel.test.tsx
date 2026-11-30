// Mounts src/panel.tsx over a mock worker.
import { assert, mockHost, mount, test } from 'orca/testing'
import * as panel from '../src/panel'
import type { WorktreeList, WorktreeRow } from '../src/protocol'

const row = (over: Partial<WorktreeRow> = {}): WorktreeRow => ({
  workspaceId: 'w1',
  name: 'feat',
  branch: 'feat',
  path: '/repo/feat',
  overall: 'fail',
  problems: 2,
  atMs: 1000,
  running: false,
  statusError: null,
  checkError: null,
  projects: [
    { root: '/repo/feat/src', status: { phase: 'stop', standing: 'fail', problems: 2, detail: null, atMs: 1000, lines: ['a.rs:1: x'] } }
  ],
  ...over
})

const unchecked = (workspaceId: string, name: string): WorktreeRow => row({
  workspaceId, name, branch: name, path: `/repo/${name}`,
  overall: null, problems: 0, atMs: null, projects: [{ root: `/repo/${name}`, status: null }]
})

test('offers a check for the focused worktree even before its first result', async () => {
  const worktrees = [unchecked('w1', 'feat'), unchecked('w2', 'fix')]
  const started: string[] = []
  const host = mockHost({
    requests: {
      'hookah.list': () => ({ worktrees, focusedWorkspaceId: 'w1', error: null }),
      'hookah.check': ({ workspaceId }) => {
        started.push(workspaceId)
        return { started: true, error: null }
      }
    }
  })
  const view = await mount(panel, { host })
  assert.ok(view.find({ text: /No checks recorded yet/ }))
  assert.equal(view.find({ type: 'Table' }), null)
  await view.press({ text: 'Check now' })
  assert.deepEqual(started, ['w1'])

  await view.press({ text: 'Show 1 without results' })
  assert.deepEqual(view.rowsOf({ type: 'Table' }), ['w2'])
  assert.deepEqual(view.errors, [])
  assert.deepEqual(view.refusals, [])
  await view.unmount()
})

test('shows project scope, age and findings for a selected result', async () => {
  const worktrees = [unchecked('w2', 'fix'), row()]
  let focusedWorkspaceId = 'w2'
  const host = mockHost({
    requests: { 'hookah.list': () => ({ worktrees, focusedWorkspaceId, error: null }) }
  })
  const view = await mount(panel, { host })
  assert.deepEqual(view.rowsOf({ type: 'Table' }), ['w1'])
  await view.selectRows({ type: 'Table' }, ['w1'])
  assert.ok(view.find({ text: /Changed files check/ }))
  assert.ok(view.find({ text: 'src' }))
  assert.ok(view.find({ type: 'RelativeTime' }))
  assert.ok(view.find({ text: /a\.rs:1: x/ }))
  await view.press({ text: 'Back to focused worktree' })
  assert.ok(view.find({ text: /No checks recorded yet/ }))

  // A focus change moves the details to the newly focused worktree.
  focusedWorkspaceId = 'w1'
  await view.post('hookah.changed', { workspaceId: null })
  assert.ok(view.find({ text: /a\.rs:1: x/ }))
  assert.deepEqual(view.errors, [])
  assert.deepEqual(view.refusals, [])
  await view.unmount()
})

test('manual refresh and worker events replace the visible results', async () => {
  let worktree = row()
  const host = mockHost({
    requests: { 'hookah.list': () => ({ worktrees: [worktree], focusedWorkspaceId: 'w1', error: null }) }
  })
  const view = await mount(panel, { host })
  assert.ok(view.find({ text: /a\.rs:1: x/ }))
  worktree = row({ overall: 'degraded', problems: 0, projects: [{
    root: '/repo/feat', status: { phase: 'edit', standing: 'degraded', problems: 0, atMs: 2000, detail: 'tool timed out', lines: [] }
  }] })
  await view.press({ text: 'Refresh' })
  assert.ok(view.find({ text: /Edit check/ }))
  assert.ok(view.find({ text: 'tool timed out' }))
  assert.equal(view.find({ text: /a\.rs:1: x/ }), null)
  worktree = row({ overall: 'pass', problems: 0, projects: [{
    root: '/repo/feat', status: { phase: 'stop', standing: 'pass', problems: 0, atMs: 3000, detail: null, lines: [] }
  }] })
  await view.post('hookah.changed', { workspaceId: 'w1' })
  assert.ok(view.find({ text: 'Passed' }))
  assert.equal(view.find({ text: 'tool timed out' }), null)
  assert.deepEqual(view.errors, [])
  await view.unmount()
})

test('distinguishes a missing executable, a failed status read and a failed check', async () => {
  let data: WorktreeList = {
    worktrees: [unchecked('w1', 'feat')], focusedWorkspaceId: 'w1', error: 'cannot run `hookah`'
  }
  const host = mockHost({ requests: { 'hookah.list': () => data } })
  const view = await mount(panel, { host })
  assert.ok(view.find({ text: /cannot run `hookah`/ }))
  assert.equal(view.find({ text: /No checks recorded yet/ }), null)

  data = {
    worktrees: [row({ overall: null, projects: [], statusError: 'could not read status' })],
    focusedWorkspaceId: 'w1', error: null
  }
  await view.post('hookah.changed', { workspaceId: 'w1' })
  assert.ok(view.find({ text: /could not read status/ }))
  assert.equal(view.find({ text: /cannot run `hookah`/ }), null)
  assert.equal(view.find({ text: /No checks recorded yet/ }), null)

  data = {
    worktrees: [row({ checkError: 'check timed out' })],
    focusedWorkspaceId: 'w1', error: null
  }
  await view.post('hookah.changed', { workspaceId: 'w1' })
  assert.ok(view.find({ text: /check timed out/ }))
  assert.ok(view.find({ text: /a\.rs:1: x/ }))
  assert.deepEqual(view.errors, [])
  assert.deepEqual(view.refusals, [])
  await view.unmount()
})
