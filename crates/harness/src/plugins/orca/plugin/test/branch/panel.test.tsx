import { assert, mockHost, mount, test } from 'orca/testing'
import * as panel from '../../src/panel'
import { parseSlopBranch } from '../../src/hookah'
import type { BranchRequest, FindingLocation, WorktreeList } from '../../src/protocol'
import { branchDocument } from './fixture'

const workspaceId = 'branch-workspace'
const root = '/branch-workspace'
const listing: WorktreeList = {
  focusedWorkspaceId: workspaceId, projectId: 'p', error: null, unsupportedWorkspace: null,
  worktrees: [{
    workspaceId, path: root, name: 'feature', branch: 'feature', overall: null, problems: 0, atMs: null,
    running: false, statusError: null, checkError: null, projects: [], agentHooks: [],
    slop: { overall: null, changed: null }
  }]
}

test('Overview opens Branch directly and offers the missing-base prompt, override, filter, and exact link', async () => {
  let baseOverride: string | null = null
  const requests: BranchRequest[] = []
  const opened: FindingLocation[] = []
  const view = await mount(panel, { host: mockHost({ requests: {
    'hookah.list': () => listing,
    'hookah.slop.branch': (request) => {
      requests.push(request)
      if (request.baseOverride !== undefined) baseOverride = request.baseOverride
      const report = baseOverride === null ? null : parseSlopBranch(JSON.stringify(
        branchDocument(root, baseOverride, request.includeUncommitted)
      ))
      return { detectedBase: null, baseOverride, canOpen: true, report, error: null }
    },
    'hookah.openFile': ({ workspaceId: id, ...location }) => {
      assert.equal(id, workspaceId)
      opened.push(location)
      return { error: null }
    }
  } }) })

  await view.press({ type: 'Link', text: 'Branch diff' })
  assert.equal(view.valueOf({ type: 'Tabs', label: 'Sections' }), 'slop')
  assert.ok(view.find({ type: 'Callout', label: 'Choose a branch base' }) ?? view.find({ text: /Enter a Git base ref/ }))
  assert.deepEqual(requests[0], { workspaceId, includeUncommitted: false })

  await view.type({ type: 'Input', label: 'Base ref override' }, 'stack')
  await view.press({ type: 'Button', text: 'Apply' })
  assert.ok(view.find({ text: 'Resolved base stack (abcdef123456)' }))
  assert.ok(view.find({ text: 'Partial report' }))
  assert.equal(view.find({ text: 'unchanged declaration' }), null)
  assert.ok(view.find({ type: 'Button', text: 'On changed lines (1)' }))
  await view.press({ type: 'Link', text: 'src/app.rs:5:7' })
  assert.deepEqual(opened, [{ path: 'src/app.rs', line: 5, column: 7 }])
  await view.press({ type: 'Button', text: 'All findings (2)' })
  assert.ok(view.find({ text: 'unchanged declaration' }))
  await view.toggle({ type: 'Checkbox', label: 'Include uncommitted changes' })
  assert.equal(requests.at(-1)?.includeUncommitted, true)
  await view.press({ type: 'IconButton', label: 'Refresh' })
  assert.equal(requests.at(-1)?.refresh, true)
  await view.press({ type: 'Button', text: 'Reset' })
  assert.equal(requests.at(-1)?.baseOverride, null)
  assert.ok(view.find({ text: /Enter a Git base ref/ }))
  assert.deepEqual(view.errors, [])
  assert.deepEqual(view.warnings, [])
  await view.unmount()
})
