import { assert, test } from 'orca/testing'
import { parseSlopBranch } from '../../../src/hookah'
import type { BranchRequest, BranchResponse } from '../../../src/protocol'
import { slopDocument, slopFile, tick } from '../../fixtures/hookah'
import {
  branchLink, empty, mountBranch, request, response, root, sibling, verifyRender, workspaceId, type RefAnswer
} from '../fixture'

function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((finish) => { resolve = finish })
  return { promise, resolve }
}

function mountCase(
  entries: [BranchRequest, BranchResponse | Promise<BranchResponse>][],
  refQueue: RefAnswer[] = [{ refs: ['main', 'old'], error: null }]
) {
  return mountBranch(entries, { worktree: sibling, error: null }, refQueue)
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
    [{ refs: ['main', 'old'], error: null }]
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
  const { view } = await mountCase(
    [[request, empty]],
    [{ refs: ['main'], error: null }, { refs: ['main', 'newly-created'], error: null }]
  )
  await view.press(branchLink)
  await view.press({ type: 'Button', text: 'Browse branches' })
  await view.press({ type: 'Button', text: 'Hide branches' })

  await view.press({ type: 'Button', text: 'Browse branches' })
  await view.type(field, 'newly')
  const match = view.find({ type: 'ListItem', label: 'newly-created' })

  assert.ok(match)
  await verifyRender(view)
})

test('refreshing while the branch picker is open reloads refs and preserves the search query', async () => {
  const field = { type: 'Input', label: 'Base ref override' }
  const refresh = { ...request, refresh: true }
  const { view } = await mountCase(
    [[request, response('old')], [refresh, response('old')]],
    [{ refs: ['main'], error: null }, { refs: ['main', 'newly-created'], error: null }]
  )
  await view.press(branchLink)
  await view.press({ type: 'Button', text: 'Browse branches' })
  await view.type(field, 'newly', { replace: true })
  const missingBeforeRefresh = view.find({ type: 'ListItem', label: 'newly-created' })

  await view.press({ type: 'IconButton', label: 'Refresh' })
  await tick()
  const matchAfterRefresh = view.find({ type: 'ListItem', label: 'newly-created' })
  const otherRefFilteredOut = view.find({ type: 'ListItem', label: 'main' })

  assert.equal(missingBeforeRefresh, null)
  assert.ok(matchAfterRefresh)
  assert.equal(otherRefFilteredOut, null)
  await verifyRender(view)
})

test('branch picker surfaces the error reason and recovers when retried', async () => {
  const { view } = await mountCase(
    [[request, empty]],
    [{ refs: [], error: 'fatal: not a git repository' }, { refs: ['main'], error: null }]
  )
  await view.press(branchLink)

  await view.press({ type: 'Button', text: 'Browse branches' })
  const errorMessage = view.find({ text: /fatal: not a git repository/ })
  await view.press({ type: 'Button', text: 'Retry branches' })
  const recoveredRef = view.find({ type: 'ListItem', label: 'main' })

  assert.ok(errorMessage)
  assert.ok(recoveredRef)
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
  const testLine = view.find({ text: /Test files: Excess \+2 \(1 \u2192 3\)/ })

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
