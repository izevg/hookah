import { assert, test } from 'orca/testing'
import { nativeEvidence, okResult, slopDocument, sshKey, workspaceCtx } from '../../fixtures/hookah'
import { listOnce, mountRemoteWorker, remoteTable, REMOTE_FIX, REMOTE_MAIN } from '../../fixtures/remote'

test('focused SSH worktree loads status, slop, siblings, SSH badge, and real status bar standing', async () => {
  const table = remoteTable('strana-immers', [
    { path: REMOTE_MAIN, standing: 'fail', problems: 2, lines: ['src/app.ts:4: boom'], changedDebt: 14, overallDebt: 31 },
    { path: REMOTE_FIX, standing: 'pass', changedDebt: 3 }
  ])
  const { answer, host } = await listOnce({ table, readContext: workspaceCtx('rem-1') })
  const lastBar = (host.callsOf('statusBar.update') as { text?: string; tone?: string; tooltip?: string }[]).at(-1)

  assert.deepEqual([answer.error, answer.unsupportedWorkspace, answer.focusedWorkspaceId, nativeEvidence(answer.worktrees[0].slop.overall).summary.structuralExcess], [null, null, 'rem-1', 31])
  assert.deepEqual(answer.worktrees.map((w) => [w.workspaceId, w.hostLabel, w.overall, w.problems]),
    [['rem-1', 'SSH: strana-immers', 'fail', 2], ['rem-2', 'SSH: strana-immers', 'pass', 0]])
  assert.deepEqual([lastBar?.text, lastBar?.tone], ['hookah: 2 problems', 'danger'])
  assert.match(String(lastBar?.tooltip), /diff 1f 14 excess/)
  assert.equal(String(lastBar?.tooltip).includes('/100'), false)
  assert.equal(String(lastBar?.tooltip).includes('debt'), false)
})

test('an older SSH binary keeps its labeled v1 index in the status tooltip and command', async () => {
  const legacy = { v: 1, root: REMOTE_MAIN, index: 37, files: [] }
  const table = remoteTable('strana-immers', [{ path: REMOTE_MAIN }, { path: REMOTE_FIX }], [
    [sshKey('strana-immers', REMOTE_MAIN, 'hookah', 'slop', '--json', '--root', REMOTE_MAIN), okResult(JSON.stringify(legacy))],
    [sshKey('strana-immers', REMOTE_MAIN, 'hookah', 'slop', '--changed', '--json', '--root', REMOTE_MAIN), okResult(JSON.stringify(legacy))]
  ])
  const { worker, host } = await mountRemoteWorker({ table, readContext: workspaceCtx('rem-1') })
  const answer = await worker.request('hookah.list')
  const report = String(await worker.command('hookah.status'))
  const lastBar = host.callsOf('statusBar.update').at(-1) as { tooltip?: string }

  assert.deepEqual(answer.worktrees[0].slop.changed, { version: 1, legacy: true, index: 37, partial: false, filesCount: 0 })
  assert.match(String(lastBar.tooltip), /37\/100 \(v1\)/)
  assert.match(report, /37\/100 \(v1\)/)
  await worker.deactivate()
})

test('unknown SSH evidence schemas leave check status available', async () => {
  const native = slopDocument(REMOTE_MAIN, 12)
  const table = remoteTable('strana-immers', [{ path: REMOTE_MAIN }, { path: REMOTE_FIX }], [
    [sshKey('strana-immers', REMOTE_MAIN, 'hookah', 'slop', '--json', '--root', REMOTE_MAIN),
      okResult(JSON.stringify({ ...native, schema_version: '3.0.0-evidence' }))],
    [sshKey('strana-immers', REMOTE_MAIN, 'hookah', 'slop', '--changed', '--json', '--root', REMOTE_MAIN),
      okResult(JSON.stringify({ ...native, v: 99, index: 12 }))]
  ])
  const { answer } = await listOnce({ table, readContext: workspaceCtx('rem-1') })

  assert.equal(answer.error, null)
  assert.equal(answer.worktrees[0].overall, 'pass')
  assert.deepEqual(answer.worktrees[0].slop, { overall: null, changed: null })
})
