import { assert, test } from 'orca/testing'
import { parseSlopBranch } from '../../../src/hookah'
import type { BranchRequest, BranchResponse, WorktreeList } from '../../../src/protocol'
import { slopDocument, slopFile, tick } from '../../fixtures/hookah'
import {
  branchLink, deferred, empty, listing, mountBranch, request, response, root, sibling, tabs, verifyRender, workspaceId,
  type RefAnswer, type RefEntry
} from '../fixture'

function mountCase(
  entries: [BranchRequest, BranchResponse | Promise<BranchResponse>][],
  refsByWorkspace: Map<string, RefEntry> = new Map([[workspaceId, { refs: ['main', 'old'], error: null }]])
) {
  return mountBranch(entries, { worktree: sibling, error: null }, refsByWorkspace)
}

function roleBranchResponse(
  beforeFiles: ReturnType<typeof slopFile>[],
  afterFiles: ReturnType<typeof slopFile>[],
  afterFindings: string[]
): BranchResponse {
  const opts = { scope: 'branch' as const, peerUniverse: 'branch' as const, partial: false }
  const before = slopDocument(root, 0, {
    ...opts, files: beforeFiles, selectedPaths: beforeFiles.map((file) => file.path)
  })
  const after = slopDocument(root, 0, {
    ...opts, files: afterFiles, selectedPaths: afterFiles.map((file) => file.path), findings: afterFindings
  })
  const raw = {
    v: 2, schema_version: '2.0.0-evidence', scope: 'branch', root, partial: false,
    branch: {
      requested_base: 'main', resolved_base: 'main', merge_base: 'abcdef1234567890',
      target: 'head', include_uncommitted: false, before, after,
      touched_files: {
        before: beforeFiles.length, after: afterFiles.length, shared: beforeFiles.length,
        added: afterFiles.length - beforeFiles.length, modified: beforeFiles.length, renamed: 0, deleted: 0
      },
      changed_lines: {}
    }
  }
  return { ...empty, baseOverride: 'main', report: parseSlopBranch(JSON.stringify(raw)) }
}

for (const [label, order] of [
  ['current then sibling', [workspaceId, sibling.workspaceId]],
  ['sibling then current', [sibling.workspaceId, workspaceId]]
] as const) {
  test(`hookah.changed for ${label} still drains the active workspace refresh`, async () => {
    const refresh = { ...request, refresh: true }
    const { view, requests } = await mountCase([[request, response('old')], [refresh, response('updated')]])
    await view.press(branchLink)

    const first = view.post('hookah.changed', { workspaceId: order[0] })
    const second = view.post('hookah.changed', { workspaceId: order[1] })
    await Promise.all([first, second])
    await tick()
    const heading = view.find({ text: 'Resolved base updated (abcdef123456)' })

    assert.deepEqual(requests, [request, refresh])
    assert.ok(heading)
    assert.deepEqual(view.errors, [])
    assert.deepEqual(view.warnings, [])
    await view.unmount()
  })
}

test('manual Refresh while busy queues one follow-up refresh and renders the updated result', async () => {
  const pending = deferred<BranchResponse>()
  const refresh = { ...request, refresh: true }
  const { view, requests } = await mountCase([[request, pending.promise], [refresh, response('updated')]])
  const opening = view.press(branchLink)
  await tick()

  const refreshing = view.press({ type: 'IconButton', label: 'Refresh' })
  await tick()
  const whileBusy = [...requests]
  pending.resolve(response('old'))
  await Promise.all([opening, refreshing])
  await tick()
  const heading = view.find({ text: 'Resolved base updated (abcdef123456)' })

  assert.deepEqual(whileBusy, [request])
  assert.deepEqual(requests, [request, refresh])
  assert.ok(heading)
  await verifyRender(view)
})

test('selecting a branch from the picker during an in-flight refresh keeps the chosen ref', async () => {
  const pendingRefresh = deferred<BranchResponse>()
  const refresh = { ...request, refresh: true }
  const field = { type: 'Input', label: 'Base ref override' }
  const { view } = await mountCase(
    [[request, response('old')], [refresh, pendingRefresh.promise]],
    new Map([[workspaceId, { refs: ['main', 'old'], error: null }]])
  )
  await view.press(branchLink)
  await view.press({ type: 'Button', text: 'Browse branches' })

  const changing = view.post('hookah.changed', { workspaceId })
  await tick()
  const picking = view.press({ type: 'ListItem', label: 'main' })
  await tick()
  const pickedWhileBusy = view.find(field)?.props.value
  pendingRefresh.resolve(response('old'))
  await Promise.all([changing, picking])
  await tick()
  const valueAfterRefresh = view.valueOf(field)

  assert.equal(pickedWhileBusy, 'main')
  assert.equal(valueAfterRefresh, 'main')
  await verifyRender(view)
})

test('reopening the branch picker reloads newly created Git refs', async () => {
  const field = { type: 'Input', label: 'Base ref override' }
  const { view, refs, refRequests } = await mountCase(
    [[request, empty]],
    new Map([[workspaceId, { refs: ['main'], error: null }]])
  )
  await view.press(branchLink)
  await view.press({ type: 'Button', text: 'Browse branches' })
  await view.press({ type: 'Button', text: 'Hide branches' })

  refs.set(workspaceId, { refs: ['main', 'newly-created'], error: null })
  await view.press({ type: 'Button', text: 'Browse branches' })
  await view.type(field, 'newly')
  const match = view.find({ type: 'ListItem', label: 'newly-created' })

  assert.ok(match)
  assert.deepEqual(refRequests, [{ workspaceId, hostId: 'local' }, { workspaceId, hostId: 'local' }])
  await verifyRender(view)
})

test('refreshing while the branch picker is open reloads refs and preserves the search query', async () => {
  const field = { type: 'Input', label: 'Base ref override' }
  const refresh = { ...request, refresh: true }
  const { view, refs, refRequests } = await mountCase(
    [[request, response('old')], [refresh, response('old')]],
    new Map([[workspaceId, { refs: ['main'], error: null }]])
  )
  await view.press(branchLink)
  await view.press({ type: 'Button', text: 'Browse branches' })
  await view.type(field, 'newly', { replace: true })
  const missingBeforeRefresh = view.find({ type: 'ListItem', label: 'newly-created' })

  refs.set(workspaceId, { refs: ['main', 'newly-created'], error: null })
  await view.press({ type: 'IconButton', label: 'Refresh' })
  await tick()
  const matchAfterRefresh = view.find({ type: 'ListItem', label: 'newly-created' })
  const otherRefFilteredOut = view.find({ type: 'ListItem', label: 'main' })

  assert.equal(missingBeforeRefresh, null)
  assert.ok(matchAfterRefresh)
  assert.equal(otherRefFilteredOut, null)
  assert.deepEqual(refRequests, [{ workspaceId, hostId: 'local' }, { workspaceId, hostId: 'local' }])
  await verifyRender(view)
})

test('a delayed first branch refs reply does not replace fresher refs in the same session', async () => {
  const pendingFirst = deferred<RefAnswer>()
  const refresh = { ...request, refresh: true }
  const { view, refs, refRequests } = await mountCase(
    [[request, response('old')], [refresh, response('old')]],
    new Map([[workspaceId, pendingFirst.promise]])
  )
  await view.press(branchLink)
  const opening = view.press({ type: 'Button', text: 'Browse branches' })
  await tick()

  refs.set(workspaceId, { refs: ['fresh-ref'], error: null })
  const refreshing = view.press({ type: 'IconButton', label: 'Refresh' })
  await tick()
  const freshBeforeStale = view.find({ type: 'ListItem', label: 'fresh-ref' })

  pendingFirst.resolve({ refs: ['stale-ref'], error: null })
  await Promise.all([opening, refreshing])
  await tick()

  assert.ok(freshBeforeStale)
  assert.ok(view.find({ type: 'ListItem', label: 'fresh-ref' }))
  assert.equal(view.find({ type: 'ListItem', label: 'stale-ref' }), null)
  assert.deepEqual(refRequests, [{ workspaceId, hostId: 'local' }, { workspaceId, hostId: 'local' }])
  await verifyRender(view)
})

test('branch picker surfaces the error reason and recovers when retried', async () => {
  const { view, refs, refRequests } = await mountCase(
    [[request, empty]],
    new Map([[workspaceId, { refs: [], error: 'fatal: not a git repository' }]])
  )
  await view.press(branchLink)

  await view.press({ type: 'Button', text: 'Browse branches' })
  const errorMessage = view.find({ text: /fatal: not a git repository/ })
  refs.set(workspaceId, { refs: ['main'], error: null })
  await view.press({ type: 'Button', text: 'Retry branches' })
  const recoveredRef = view.find({ type: 'ListItem', label: 'main' })

  assert.ok(errorMessage)
  assert.ok(recoveredRef)
  assert.deepEqual(refRequests, [{ workspaceId, hostId: 'local' }, { workspaceId, hostId: 'local' }])
  await verifyRender(view)
})

test('focused and sibling branch pickers request their own workspaceId and render distinct ref lists', async () => {
  const siblingRequest = { ...request, workspaceId: sibling.workspaceId }
  const { view, refRequests } = await mountCase(
    [[request, response('old')], [siblingRequest, response('sibling-base', sibling.path)]],
    new Map([
      [workspaceId, { refs: ['focused-only', 'main'], error: null }],
      [sibling.workspaceId, { refs: ['sibling-only', 'release/0.9.0'], error: null }]
    ])
  )
  await view.press(branchLink)
  await view.press({ type: 'Button', text: 'Browse branches' })
  const focusedItem = view.find({ type: 'ListItem', label: 'focused-only' })
  const siblingInFocused = view.find({ type: 'ListItem', label: 'sibling-only' })

  await view.select(tabs, 'worktrees')
  await view.press({ type: 'ListItem', label: sibling.name })
  await view.select(tabs, 'slop')
  await view.press({ type: 'Button', text: 'Browse branches' })
  const siblingItem = view.find({ type: 'ListItem', label: 'sibling-only' })
  const focusedInSibling = view.find({ type: 'ListItem', label: 'focused-only' })

  assert.ok(focusedItem)
  assert.equal(siblingInFocused, null)
  assert.ok(siblingItem)
  assert.equal(focusedInSibling, null)
  assert.deepEqual(refRequests, [
    { workspaceId, hostId: 'local' },
    { workspaceId: sibling.workspaceId, hostId: 'local' }
  ])
  await verifyRender(view)
})

test('manual Refresh survives a sibling-only hookah.changed while hookah.list is pending', async () => {
  const pendingList = deferred<WorktreeList>()
  const refresh = { ...request, refresh: true }
  const { view, requests, setList } = await mountCase([[request, response('old')], [refresh, response('updated')]])
  await view.press(branchLink)

  setList(pendingList.promise)
  const refreshing = view.press({ type: 'IconButton', label: 'Refresh' })
  await tick()
  setList(listing)
  const siblingEvent = view.post('hookah.changed', { workspaceId: sibling.workspaceId })
  pendingList.resolve(listing)
  await Promise.all([refreshing, siblingEvent])
  await tick()
  const heading = view.find({ text: 'Resolved base updated (abcdef123456)' })

  assert.deepEqual(requests, [request, refresh])
  assert.ok(heading)
  await verifyRender(view)
})

test('manual Refresh drains on re-entry when leaving Slop before hookah.list resolves', async () => {
  const pendingList = deferred<WorktreeList>()
  const refresh = { ...request, refresh: true }
  const { view, requests, setList } = await mountCase([[request, response('old')], [refresh, response('updated')]])
  await view.press(branchLink)

  setList(pendingList.promise)
  const refreshing = view.press({ type: 'IconButton', label: 'Refresh' })
  await tick()
  const leaving = view.select(tabs, 'overview')
  await tick()
  pendingList.resolve(listing)
  await Promise.all([refreshing, leaving])
  await tick()
  const whileHidden = [...requests]

  await view.select(tabs, 'slop')
  await tick()
  const heading = view.find({ text: 'Resolved base updated (abcdef123456)' })

  assert.deepEqual(whileHidden, [request])
  assert.deepEqual(requests, [request, refresh])
  assert.ok(heading)
  await verifyRender(view)
})

test('manual Refresh while hidden on Overview loads a fresh comparison when returning to Branch', async () => {
  const refresh = { ...request, refresh: true }
  const { view, requests } = await mountCase([[request, response('old')], [refresh, response('updated')]])
  await view.press(branchLink)
  await view.select(tabs, 'overview')

  await view.press({ type: 'IconButton', label: 'Refresh' })
  const whileHidden = [...requests]
  await view.select(tabs, 'slop')
  const heading = view.find({ text: 'Resolved base updated (abcdef123456)' })

  assert.deepEqual(whileHidden, [request])
  assert.deepEqual(requests, [request, refresh])
  assert.ok(heading)
  await verifyRender(view)
})

test('Retry after a failed Apply replays the failed candidate instead of the saved base', async () => {
  const field = { type: 'Input', label: 'Base ref override' }
  const applyStack = { ...request, baseOverride: 'stack' }
  const retryStack = { ...request, baseOverride: 'stack', refresh: true }
  const { view, requests } = await mountCase([
    [request, response('main')],
    [applyStack, { ...empty, baseOverride: 'main', error: 'Comparison timed out' }],
    [retryStack, response('stack')],
    [{ ...request, refresh: true }, response('main')]
  ])
  await view.press(branchLink)
  await view.type(field, 'stack', { replace: true })
  await view.press({ type: 'Button', text: 'Apply' })
  const errorCallout = view.find({ text: /Comparison timed out/ })

  await view.press({ type: 'Button', text: 'Retry' })
  const heading = view.find({ text: 'Resolved base stack (abcdef123456)' })

  assert.ok(errorCallout)
  assert.deepEqual(requests, [request, applyStack, retryStack])
  assert.ok(heading)
  assert.equal(view.valueOf(field), 'stack')
  await verifyRender(view)
})

test('manual Refresh after a failed Apply reloads the stored base without replaying the failed candidate', async () => {
  const field = { type: 'Input', label: 'Base ref override' }
  const applyStack = { ...request, baseOverride: 'stack' }
  const reloadSaved = { ...request, refresh: true }
  const { view, requests } = await mountCase([
    [request, response('main')],
    [applyStack, { ...empty, baseOverride: 'main', error: 'Comparison timed out' }],
    [reloadSaved, response('main')]
  ])
  await view.press(branchLink)
  await view.type(field, 'stack', { replace: true })
  await view.press({ type: 'Button', text: 'Apply' })

  await view.press({ type: 'IconButton', label: 'Refresh' })
  const heading = view.find({ text: 'Resolved base main (abcdef123456)' })

  assert.deepEqual(requests, [request, applyStack, reloadSaved])
  assert.ok(heading)
  assert.equal(view.valueOf(field), 'stack')
  await verifyRender(view)
})

test('Branch summary reports Regressed with test deltas for a measured test-only regression', async () => {
  const beforeTest = [slopFile('calc.test.ts', 1, { is_test: true, language: 'node', findings: 1 })]
  const afterTest = [slopFile('calc.test.ts', 3, { is_test: true, language: 'node', findings: 1 })]
  const { view } = await mountCase([[request, roleBranchResponse(beforeTest, afterTest, ['calc.test.ts:1: cc'])]])

  await view.press(branchLink)
  const badge = view.find({ type: 'Badge', text: 'Regressed' })
  const noChange = view.find({ type: 'Badge', text: 'No change' })
  const roleCaption = view.find({ type: 'Text', text: 'Test files' })
  const deltaText = view.find({ type: 'Text', text: '+2' })
  const rangeText = view.find({ type: 'Text', text: '1 \u2192 3' })

  assert.ok(badge)
  assert.equal(noChange, null)
  assert.ok(roleCaption)
  assert.ok(deltaText)
  assert.ok(rangeText)
  await verifyRender(view)
})

test('Branch summary surfaces test regressions in a mixed scope even when production is unchanged', async () => {
  const beforeFiles = [
    slopFile('src/app.ts', 0, { language: 'node', findings: 0 }),
    slopFile('calc.test.ts', 1, { is_test: true, language: 'node', findings: 1 })
  ]
  const afterFiles = [
    slopFile('src/app.ts', 0, { language: 'node', findings: 0 }),
    slopFile('calc.test.ts', 3, { is_test: true, language: 'node', findings: 1 })
  ]
  const { view } = await mountCase([[request, roleBranchResponse(beforeFiles, afterFiles, ['calc.test.ts:1: cc'])]])

  await view.press(branchLink)
  const badge = view.find({ type: 'Badge', text: 'Regressed' })
  const roleCaption = view.find({ type: 'Text', text: 'Production and test files' })
  const testLine = view.find({ text: /Test files: Complexity excess \+2 \(1 \u2192 3\)/ })

  assert.ok(badge)
  assert.ok(roleCaption)
  assert.ok(testLine)
  await verifyRender(view)
})

test('Branch summary reports Unmeasured when neither production nor test files are measured', async () => {
  const { view } = await mountCase([[request, roleBranchResponse([], [], [])]])

  await view.press(branchLink)
  const badge = view.find({ type: 'Badge', text: 'Unmeasured' })
  const noChange = view.find({ type: 'Badge', text: 'No change' })
  const roleCaption = view.find({ type: 'Text', text: 'No measured files' })

  assert.ok(badge)
  assert.equal(noChange, null)
  assert.ok(roleCaption)
  await verifyRender(view)
})
