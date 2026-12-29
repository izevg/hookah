import { assert, mockHost, mount, test } from 'orca/testing'
import * as panel from '../../src/panel'
import { parseSlopBranch } from '../../src/hookah'
import type { BranchRequest, BranchResponse, FindingLocation, WorktreeList, WorktreeRow } from '../../src/protocol'
import { tick } from '../fixtures/hookah'
import { branchDocument } from './fixture'

const workspaceId = 'branch-workspace'
const root = '/branch-workspace'
const focused: WorktreeRow = {
  workspaceId, path: root, name: 'feature', branch: 'feature', overall: null, problems: 0, atMs: null,
  running: false, statusError: null, checkError: null, projects: [], agentHooks: [],
  slop: { overall: null, changed: null }
}
const sibling = { ...focused, workspaceId: 'sibling', path: '/sibling', name: 'sibling' }
const listing: WorktreeList = {
  focusedWorkspaceId: workspaceId, projectId: 'p', error: null, unsupportedWorkspace: null,
  worktrees: [focused, sibling]
}
const tabs = { type: 'Tabs', label: 'Sections' }
const branchLink = { type: 'Link', text: 'Branch diff' }
const request = { workspaceId, includeUncommitted: false }
const empty: BranchResponse = { detectedBase: null, baseOverride: null, canOpen: true, report: null, error: null }

function response(base: string, path = root, working = false): BranchResponse {
  return { ...empty, baseOverride: base, report: parseSlopBranch(JSON.stringify(branchDocument(path, base, working))) }
}

function requestKey(input: BranchRequest): string {
  return JSON.stringify([input.workspaceId, input.includeUncommitted, input.baseOverride ?? null,
    input.baseOverride === null, input.refresh === true])
}

async function mountBranch(
  entries: [BranchRequest, BranchResponse | Promise<BranchResponse>][],
  inspection: { worktree: WorktreeRow; error: null } | Promise<{ worktree: WorktreeRow; error: null }> =
    { worktree: sibling, error: null }
) {
  const table = new Map(entries.map(([input, result]) => [requestKey(input), result]))
  const inspections = new Map([[sibling.workspaceId, inspection]])
  const requests: BranchRequest[] = []
  const opened: { workspaceId: string; location: FindingLocation }[] = []
  const view = await mount(panel, { host: mockHost({ requests: {
    'hookah.list': () => listing,
    'hookah.inspect': ({ workspaceId }) => required(inspections, workspaceId),
    'hookah.slop.branch': (input) => {
      requests.push(input)
      return required(table, requestKey(input))
    },
    'hookah.slop.refs': () => ({ refs: ['main', 'origin/release/0.9.0', 'topic/fix'], error: null }),
    'hookah.openFile': ({ workspaceId, ...location }) => {
      opened.push({ workspaceId, location })
      return { error: null }
    },
    'hookah.settings.get': () => ({
      hookahPath: 'hookah', setup: 'suggest', checkTimeoutSeconds: 300, wslDistro: '', remoteHosts: ''
    })
  } }) })
  return { view, requests, opened }
}

function required<T>(table: Map<string, T>, key: string): T {
  const value = table.get(key)
  if (value === undefined) throw new Error(`No test response for ${key}`)
  return value
}

type View = Awaited<ReturnType<typeof mount>>

async function verifyRender(view: View): Promise<void> {
  assert.deepEqual(view.errors, [])
  assert.deepEqual(view.warnings, [])
  await view.unmount()
}

async function selectSibling(view: View): Promise<void> {
  await view.select(tabs, 'worktrees')
  await view.press({ type: 'ListItem', label: sibling.name })
}

test('the Overview Branch link shows the missing-base prompt', async () => {
  const { view, requests } = await mountBranch([[request, empty]])

  await view.press(branchLink)

  assert.equal(view.valueOf(tabs), 'slop')
  assert.ok(view.find({ text: /Enter a Git base ref/ }))
  assert.deepEqual(requests, [request])
  await verifyRender(view)
})

test('applying an override displays its comparison and coverage', async () => {
  const { view } = await mountBranch([[request, empty], [{ ...request, baseOverride: 'stack' }, response('stack')]])
  await view.press(branchLink)
  await view.type({ type: 'Input', label: 'Base ref override' }, 'stack')

  await view.press({ type: 'Button', text: 'Apply' })

  assert.ok(view.find({ text: 'Resolved base stack (abcdef123456)' }))
  assert.ok(view.find({ text: 'Partial report' }))
  await verifyRender(view)
})

test('branch picker filters a substring and fills the chosen ref', async () => {
  const { view, requests } = await mountBranch([[request, empty]])
  const input = { type: 'Input', label: 'Base ref override' }
  await view.press(branchLink)
  await view.press({ type: 'Button', text: 'Browse branches' })
  assert.ok(view.find({ type: 'ListItem', label: 'main' }))

  await view.type(input, 'lease/0')
  assert.equal(view.find({ type: 'ListItem', label: 'main' }), null)
  await view.press({ type: 'ListItem', label: 'origin/release/0.9.0' })

  assert.equal(view.valueOf(input), 'origin/release/0.9.0')
  assert.deepEqual(requests, [request])
  await verifyRender(view)
})

test('resetting an override returns to the missing-base prompt', async () => {
  const { view, requests } = await mountBranch([[request, response('stack')], [{ ...request, baseOverride: null }, empty]])
  await view.press(branchLink)

  await view.press({ type: 'Button', text: 'Reset' })

  assert.deepEqual(requests.at(-1), { ...request, baseOverride: null })
  assert.ok(view.find({ text: /Enter a Git base ref/ }))
  await verifyRender(view)
})

test('the findings filter reveals declarations outside changed lines', async () => {
  const { view } = await mountBranch([[request, response('stack')]])
  await view.press(branchLink)
  assert.equal(view.find({ text: 'unchanged declaration' }), null)
  assert.ok(view.find({ type: 'Button', text: 'On changed lines (1)' }))

  await view.press({ type: 'Button', text: 'All findings (2)' })

  assert.ok(view.find({ text: 'unchanged declaration' }))
  await verifyRender(view)
})

test('the finding link opens its exact workspace, path, line, and column', async () => {
  const { view, opened } = await mountBranch([[request, response('stack')]])
  await view.press(branchLink)

  await view.press({ type: 'Link', text: 'src/app.rs:5:7' })

  assert.deepEqual(opened, [{ workspaceId, location: { path: 'src/app.rs', line: 5, column: 7 } }])
  await verifyRender(view)
})

test('including uncommitted changes requests the working tree comparison', async () => {
  const working = { ...request, includeUncommitted: true }
  const { view, requests } = await mountBranch([[request, response('stack')], [working, response('stack', root, true)]])
  await view.press(branchLink)

  await view.toggle({ type: 'Checkbox', label: 'Include uncommitted changes' })

  assert.deepEqual(requests.at(-1), working)
  assert.equal(view.valueOf({ type: 'Checkbox', label: 'Include uncommitted changes' }), true)
  await verifyRender(view)
})

test('manual refresh requests fresh branch metadata', async () => {
  const refresh = { ...request, refresh: true }
  const { view, requests } = await mountBranch([[request, response('stack')], [refresh, response('updated')]])
  await view.press(branchLink)

  await view.press({ type: 'IconButton', label: 'Refresh' })

  assert.deepEqual(requests.at(-1), refresh)
  assert.ok(view.find({ text: 'Resolved base updated (abcdef123456)' }))
  await verifyRender(view)
})

test('Back to focused loads the focused comparison from a sibling Branch view', async () => {
  const { view, requests } = await mountBranch([
    [request, response('focused-base')],
    [{ ...request, workspaceId: sibling.workspaceId }, response('sibling-base', sibling.path)]
  ])
  await selectSibling(view)
  await view.select(tabs, 'slop')
  await view.press({ type: 'Button', text: 'Branch' })
  assert.ok(view.find({ text: 'Resolved base sibling-base (abcdef123456)' }))

  await view.press({ type: 'Button', text: 'Back to focused' })

  assert.deepEqual(requests.at(-1), request)
  assert.ok(view.find({ text: 'Resolved base focused-base (abcdef123456)' }))
  await verifyRender(view)
})

test('an inspection that finishes on the Slop tab loads the selected Branch comparison', async () => {
  let finishInspection!: (value: { worktree: WorktreeRow; error: null }) => void
  const inspection = new Promise<{ worktree: WorktreeRow; error: null }>((resolve) => { finishInspection = resolve })
  const siblingRequest = { ...request, workspaceId: sibling.workspaceId }
  const { view, requests } = await mountBranch([
    [request, response('focused-base')], [siblingRequest, response('sibling-base', sibling.path)]
  ], inspection)
  await view.press(branchLink)
  await view.select(tabs, 'worktrees')
  const inspecting = view.press({ type: 'ListItem', label: sibling.name })
  await tick()
  const switching = view.select(tabs, 'slop')
  await tick()

  finishInspection({ worktree: sibling, error: null })
  await Promise.all([inspecting, switching])

  assert.deepEqual(requests, [request, siblingRequest])
  assert.ok(view.find({ text: 'Resolved base sibling-base (abcdef123456)' }))
  await verifyRender(view)
})

test('hookah.changed refreshes the active Branch comparison', async () => {
  const refresh = { ...request, refresh: true }
  const { view, requests } = await mountBranch([[request, response('stack')], [refresh, response('updated')]])
  await view.press(branchLink)

  await view.post('hookah.changed', { workspaceId })

  assert.deepEqual(requests, [request, refresh])
  assert.ok(view.find({ text: 'Resolved base updated (abcdef123456)' }))
  await verifyRender(view)
})

test('a change while Branch is hidden refreshes it once when reopened', async () => {
  const refresh = { ...request, refresh: true }
  const { view, requests } = await mountBranch([[request, response('old')], [refresh, response('updated')]])
  await view.press(branchLink)
  await view.select(tabs, 'settings')

  await view.post('hookah.changed', { workspaceId })
  const whileHidden = [...requests]
  await view.select(tabs, 'slop')

  assert.deepEqual(whileHidden, [request])
  assert.deepEqual(requests, [request, refresh])
  assert.ok(view.find({ text: 'Resolved base updated (abcdef123456)' }))
  await verifyRender(view)
})

test('a sibling change keeps the dirty base draft and does not reload Branch', async () => {
  const field = { type: 'Input', label: 'Base ref override' }
  const { view, requests } = await mountBranch([[request, empty]])
  await view.press(branchLink)
  await view.type(field, 'stack')

  await view.post('hookah.changed', { workspaceId: sibling.workspaceId })

  assert.equal(view.valueOf(field), 'stack')
  assert.deepEqual(requests, [request])
  await verifyRender(view)
})

test('a refresh for the current workspace preserves a dirty base draft', async () => {
  const field = { type: 'Input', label: 'Base ref override' }
  const refresh = { ...request, refresh: true }
  const { view, requests } = await mountBranch([[request, empty], [refresh, response('updated')]])
  await view.press(branchLink)
  await view.type(field, 'stack')

  await view.post('hookah.changed', { workspaceId })

  assert.equal(view.valueOf(field), 'stack')
  assert.deepEqual(requests, [request, refresh])
  assert.ok(view.find({ text: 'Resolved base updated (abcdef123456)' }))
  await verifyRender(view)
})

test('a rejected override keeps the typed draft available for correction', async () => {
  const field = { type: 'Input', label: 'Base ref override' }
  const invalid = { ...request, baseOverride: 'main..HEAD' }
  const { view } = await mountBranch([[request, response('stack')], [
    invalid, { ...empty, baseOverride: 'stack', error: 'Cannot resolve base ref main..HEAD' }
  ]])
  await view.press(branchLink)
  await view.type(field, invalid.baseOverride, { replace: true })

  await view.press({ type: 'Button', text: 'Apply' })

  assert.equal(view.valueOf(field), invalid.baseOverride)
  assert.ok(view.find({ text: /Cannot resolve base ref/ }))
  await verifyRender(view)
})

test('changes received during a comparison queue exactly one refresh', async () => {
  let resolve!: (answer: BranchResponse) => void
  const promise = new Promise<BranchResponse>((finish) => { resolve = finish })
  const refresh = { ...request, refresh: true }
  const { view, requests } = await mountBranch([[request, promise], [refresh, response('updated')]])
  const opening = view.press(branchLink)
  await tick()

  const firstChange = view.post('hookah.changed', { workspaceId })
  const secondChange = view.post('hookah.changed', { workspaceId })
  await tick()
  const whileBusy = [...requests]
  resolve(response('old'))
  await Promise.all([opening, firstChange, secondChange])
  await tick()

  assert.deepEqual(whileBusy, [request])
  assert.deepEqual(requests, [request, refresh])
  assert.ok(view.find({ text: 'Resolved base updated (abcdef123456)' }))
  await verifyRender(view)
})

test('returning from Settings retries a transient branch error', async () => {
  const refresh = { ...request, refresh: true }
  const { view, requests } = await mountBranch([
    [request, { ...empty, error: 'Hookah unavailable' }], [refresh, response('recovered')]
  ])
  await view.press(branchLink)
  assert.ok(view.find({ text: /Hookah unavailable/ }))
  await view.select(tabs, 'settings')

  await view.select(tabs, 'slop')

  assert.deepEqual(requests, [request, refresh])
  assert.ok(view.find({ text: 'Resolved base recovered (abcdef123456)' }))
  await verifyRender(view)
})
