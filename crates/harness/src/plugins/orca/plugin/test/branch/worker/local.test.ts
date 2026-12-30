import { assert, test } from 'orca/testing'
import type { ExecResult } from '../../../src/hookah'
import { hookahStubEntries, keyedExec, mountHookahWorker, okResult, tick, workspaceCtx } from '../../fixtures/hookah'
import { branchDocument, branchFlags, deferred } from '../fixture'

const desktop = {
  id: 'w1', projectId: 'repo', kind: 'worktree', name: 'feature', branch: 'feature',
  path: '/worktree/one', hostId: 'local'
}
const branchCmd = (base: string, path = desktop.path) => ['hookah', ...branchFlags(path, base)].join(' ')
const branchReply = (base: string, path = desktop.path) => okResult(JSON.stringify(branchDocument(path, base)))

test('the local branch request loads Orca metadata, persists an override per worktree, and resets it', async () => {
  const sibling = { ...desktop, id: 'w2', path: '/worktree/two' }
  const calls: string[] = []
  const command = (...args: string[]) => args.join(' ')
  const stack = command('hookah', ...branchFlags(desktop.path, 'stack', true))
  const metadata = 'orca worktree list --environment local --repo id:repo --json'
  const table = new Map([
    ...[desktop, sibling].flatMap(({ path }) => hookahStubEntries((_cwd, ...args) => command(...args), { path })),
    ['hookah --version', okResult('hookah 0.9.0')],
    [metadata, okResult(JSON.stringify({ result: { worktrees: [{ ...desktop, baseRef: 'orca-base' }] } }))],
    [branchCmd('orca-base'), branchReply('orca-base')],
    [branchCmd('stack'), branchReply('stack')],
    [stack, okResult(JSON.stringify(branchDocument(desktop.path, 'stack', true)))]
  ] as const)
  const { worker } = await mountHookahWorker({
    exec: keyedExec(table, calls, (key, cwd) => `${key} @ ${cwd}`), listing: { truncated: false, workspaces: [desktop, sibling] },
    readContext: workspaceCtx(desktop.id, desktop.branch, desktop.name)
  })
  const request = { workspaceId: desktop.id, includeUncommitted: false }

  await worker.request('hookah.list')
  const listCalls = [...calls]
  const automatic = await worker.request('hookah.slop.branch', request)
  const manual = await worker.request('hookah.slop.branch', { ...request, baseOverride: 'stack', includeUncommitted: true })
  const saved = await worker.request('hookah.slop.branch', request)
  const other = await worker.request('hookah.slop.branch', { ...request, workspaceId: sibling.id })
  const reset = await worker.request('hookah.slop.branch', { ...request, baseOverride: null })

  assert.equal(listCalls.some((args) => args.includes('--base')), false)
  assert.equal(listCalls.some((call) => call.startsWith('orca worktree list')), false)
  assert.deepEqual([automatic.detectedBase, automatic.report?.resolvedBase, automatic.error], ['orca-base', 'orca-base', null])
  assert.deepEqual([manual.baseOverride, manual.report?.target], ['stack', 'working_tree'])
  assert.equal(saved.report?.requestedBase, 'stack')
  assert.deepEqual([other.detectedBase, other.baseOverride, other.report, other.error], [null, null, null, null])
  assert.equal(reset.report?.requestedBase, 'orca-base')
  assert.deepEqual(calls.filter((call) => call.startsWith('orca worktree list')), [`${metadata} @ .`])
  assert.ok(calls.includes(`${stack} @ ${desktop.path}`))
  await worker.deactivate()
})

test('invalid branch overrides leave the saved ref intact', async () => {
  const calls: string[] = []
  const branch = branchCmd('saved')
  const table = new Map([['hookah --version', okResult('hookah 0.9.0')], [branch, branchReply('saved')]])
  const { worker } = await mountHookahWorker({
    exec: keyedExec(table, calls), listing: { truncated: false, workspaces: [{ ...desktop, baseRef: 'main' }] },
    readContext: workspaceCtx(desktop.id)
  })
  const request = { workspaceId: desktop.id, includeUncommitted: false }
  await worker.request('hookah.slop.branch', { ...request, baseOverride: 'saved' })

  const invalid = await worker.request('hookah.slop.branch', { ...request, baseOverride: '--upload-pack' })
  const saved = await worker.request('hookah.slop.branch', request)

  assert.match(invalid.error ?? '', /without spaces or a leading dash/)
  assert.equal(invalid.baseOverride, 'saved')
  assert.equal(invalid.report, null)
  assert.equal(saved.baseOverride, 'saved')
  assert.deepEqual(calls.filter((call) => call.includes('--base')), [branch, branch])
  await worker.deactivate()
})

test('a slower Apply completing after a newer Apply does not overwrite the saved base', async () => {
  const pendingSlow = deferred<ExecResult>()
  const table = new Map<string, ExecResult | Promise<ExecResult>>([
    ['hookah --version', okResult('hookah 0.9.0')],
    [branchCmd('slow'), pendingSlow.promise],
    [branchCmd('b'), branchReply('b')]
  ])
  const { worker } = await mountHookahWorker({
    exec: keyedExec(table, []), listing: { truncated: false, workspaces: [{ ...desktop, baseRef: 'main' }] },
    readContext: workspaceCtx(desktop.id)
  })
  const request = { workspaceId: desktop.id, includeUncommitted: false }

  const slowApply = worker.request('hookah.slop.branch', { ...request, baseOverride: 'slow' })
  await tick()
  const freshApply = await worker.request('hookah.slop.branch', { ...request, baseOverride: 'b' })
  const beforeRelease = await worker.request('hookah.slop.branch', request)
  pendingSlow.resolve(branchReply('slow'))
  const lateResult = await slowApply
  const afterRelease = await worker.request('hookah.slop.branch', request)

  assert.equal(freshApply.baseOverride, 'b')
  assert.equal(beforeRelease.baseOverride, 'b')
  assert.equal(lateResult.baseOverride, 'b')
  assert.equal(afterRelease.baseOverride, 'b')
  assert.equal(afterRelease.report?.requestedBase, 'b')
  await worker.deactivate()
})

test('a slower Apply completing after Reset does not restore the discarded base', async () => {
  const pendingSlow = deferred<ExecResult>()
  const metadata = 'orca worktree list --environment local --repo id:repo --json'
  const table = new Map<string, ExecResult | Promise<ExecResult>>([
    ['hookah --version', okResult('hookah 0.9.0')],
    [metadata, okResult(JSON.stringify({ result: { worktrees: [{ ...desktop, baseRef: 'main' }] } }))],
    [branchCmd('slow'), pendingSlow.promise],
    [branchCmd('main'), branchReply('main')]
  ])
  const { worker } = await mountHookahWorker({
    exec: keyedExec(table, []), listing: { truncated: false, workspaces: [desktop] },
    readContext: workspaceCtx(desktop.id)
  })
  const request = { workspaceId: desktop.id, includeUncommitted: false }

  const slowApply = worker.request('hookah.slop.branch', { ...request, baseOverride: 'slow' })
  await tick()
  const resetResult = await worker.request('hookah.slop.branch', { ...request, baseOverride: null })
  pendingSlow.resolve(branchReply('slow'))
  const lateResult = await slowApply
  const afterRelease = await worker.request('hookah.slop.branch', request)

  assert.equal(resetResult.baseOverride, null)
  assert.equal(lateResult.baseOverride, null)
  assert.equal(afterRelease.baseOverride, null)
  assert.equal(afterRelease.report?.requestedBase, 'main')
  await worker.deactivate()
})
