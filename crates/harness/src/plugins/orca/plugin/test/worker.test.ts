// Runs src/worker.ts's activate(orca) over a mock Orca host and a fake hookah.
import { assert, test } from 'orca/testing'
import type { Exec, ExecResult } from '../src/hookah'
import * as main from '../src/worker'
import { mountHookahWorker, nativeEvidence, okResult, slopFile, slopJson, tick, workspaceCtx } from './fixtures/hookah'

const WORKTREES = {
  workspaces: [
    { id: 'outside', kind: 'worktree', name: 'other', projectId: 'q', path: '/other/main', branch: 'main', hostId: null },
    { id: 'w2', kind: 'worktree', name: 'fix', projectId: 'p', path: '/repo/fix', branch: 'fix', hostId: 'local' },
    { id: 'w1', kind: 'worktree', name: 'feat', projectId: 'p', path: '/repo/feat', branch: 'feat', hostId: 'local' },
    { id: 'w3', kind: 'worktree', name: 'far', projectId: 'p', path: '/srv/far', branch: 'far', hostId: 'ssh:box' },
    { id: 'orphan', kind: 'worktree', name: 'orphan', projectId: null, path: '/orphan/one', branch: 'orphan', hostId: null },
    { id: 'orphan2', kind: 'worktree', name: 'orphan2', projectId: null, path: '/orphan/two', branch: 'orphan2', hostId: null },
    { id: 'f1', kind: 'folder', name: 'notes', projectId: 'p', path: '/repo/notes', branch: null, hostId: 'local' }
  ],
  truncated: false
}

const FAILING = {
  v: 1,
  root: '/repo/feat',
  overall: 'fail',
  projects: [
    { root: '/repo/feat', status: { phase: 'stop', standing: 'fail', problems: 2, detail: null, at_ms: 5, lines: ['a.rs:1: x'] } },
    { root: '/repo/feat/lib', status: null }
  ]
}
const NEVER = { v: 1, root: '/repo/fix', overall: null, projects: [{ root: '/repo/fix', status: null }] }

const DETECT_MISSING =
  'claude: installed (binary /bin/claude); project: not configured; user: not configured\n' +
  'antigravity: installed (binary /bin/agy); project: not configured; user: not configured\n' +
  'zcode: installed (binary /bin/zcode); project: configured; user: not configured\n' +
  'kimi: installed (binary /bin/kimi); project: no project config; user: not configured\n' +
  'codex: installed (binary /bin/codex); project: not configured; user: configured\n'

const STATUS_BY_PATH = new Map<string, unknown>([
  ['/repo/feat', FAILING], ['/orphan/one', { v: 1, projects: [] }], ['/orphan/two', { v: 1, projects: [] }]
])
const changedFile = slopFile('src/a.rs', 18)
const SLOP_CHANGED = slopJson('/', 18, { files: [changedFile], changedOnly: true })
const SLOP_OVERALL = slopJson('/', 36, { files: [slopFile('src/a.rs', 36)] })
const FAIL_CHECK: ExecResult = { code: 1, stdout: 'FAIL .\n  a.rs:1: x\n', stderr: '', failed: null }

function worktreeEntries(path: string, detection: string): [string, ExecResult][] {
  const status = JSON.stringify(STATUS_BY_PATH.get(path) ?? NEVER)
  const detect = `project: ${path}\necosystem: rust\ncache: hit\ntools:\n  lint clippy: cargo clippy\n`
  return [
    [`hookah status --json --root ${path} ${path}`, okResult(status)],
    [`hookah slop --changed --json --root ${path} ${path}`, okResult(SLOP_CHANGED)],
    [`hookah slop --json --root ${path} ${path}`, okResult(SLOP_OVERALL)],
    [`hookah detect ${path} ${path}`, okResult(detect)],
    [`hookah setup --detect ${path}`, okResult(detection)],
    [`hookah setup claude --scope project ${path}`, okResult('created settings\n')],
    [`hookah setup antigravity --scope project ${path}`, okResult('created settings\n')],
    [`hookah check --changed --root ${path} ${path}`, FAIL_CHECK]
  ]
}

/** Records [file, ...args, cwd] and answers strictly via an exact keyed map with no fallback. */
function fakeHookah(detection: string, paths: readonly string[]): { calls: string[]; exec: Exec } {
  const calls: string[] = []
  const table = new Map<string, ExecResult>([
    ['orca host list --json .', okResult(JSON.stringify({ ok: true, result: { hosts: [] } }))],
    ['hookah --version .', okResult('hookah 0.2.0\n')],
    ...[...new Set([...paths, '/repo/feat/lib'])].flatMap((path) => worktreeEntries(path, detection))
  ])
  const exec: Exec = async (file, args, options) => {
    const key = [file, ...args, options.cwd].join(' ')
    calls.push(key)
    return table.get(key) ?? { code: 2, stdout: '', stderr: `unexpected: ${key}\n`, failed: null }
  }
  return { calls, exec }
}

async function setupWorker(
  settings: Record<string, string | number> = {}, focused: string | null = 'w1', detection = DETECT_MISSING,
  listing = WORKTREES
) {
  const localPaths = listing.workspaces
    .filter((w) => w.kind === 'worktree' && (w.hostId === null || w.hostId === 'local'))
    .map((w) => w.path)
  const fake = fakeHookah(detection, localPaths)
  const mounted = await mountHookahWorker({
    exec: fake.exec,
    listing,
    readContext: focused === null ? null : workspaceCtx(focused, 'feat', 'feat'),
    settings
  })
  return { ...mounted, fake }
}

function launch(agent: string, overrides: Record<string, unknown> = {}) {
  return { agent, workspaceId: 'w1', workspaceKind: 'worktree' as const, command: agent, env: {}, ...overrides }
}

function notices(host: { callsOf(method: string): unknown[] }): string[] {
  return host.callsOf('notifications.show').map((p) => (p as { title: string }).title)
}

test('the status bar shows the focused worktree', async () => {
  const { worker, host } = await setupWorker()
  const updates = host.callsOf('statusBar.update') as { text?: string; tone?: string; tooltip?: string }[]
  const last = updates[updates.length - 1]
  assert.equal(last.text, 'hookah: 2 problems')
  assert.equal(last.tone, 'danger')
  assert.match(String(last.tooltip), /^\* feat: 2 prob, diff 1f 18 excess/)
  assert.match(String(last.tooltip), /other: unchecked, diff 1f 18 excess/)
  assert.equal(String(last.tooltip).includes('far:'), false)
  assert.ok(String(last.tooltip).length <= 256)
  assert.deepEqual(worker.refusals, [])
  await worker.deactivate()
})

test('without a focused worktree the status bar stays neutral', async () => {
  const { worker, host } = await setupWorker({}, null)
  const updates = host.callsOf('statusBar.update') as { text?: string }[]
  assert.equal(updates[updates.length - 1].text, 'hookah')
  await worker.deactivate()
})

test('the hover scan caps worktrees and includes the focused project before other projects', async () => {
  const others = Array.from({ length: 20 }, (_, i) => ({
    ...WORKTREES.workspaces[0], id: `other-${i}`, path: `/other/${i}`, name: `other-${i}-` + 'branch'.repeat(7)
  }))
  const { worker, host, fake } = await setupWorker({}, 'w1', DETECT_MISSING, {
    workspaces: [...others, ...WORKTREES.workspaces], truncated: false
  })
  const slopCalls = fake.calls.filter((call) => call.startsWith('hookah slop --changed'))
  assert.equal(new Set(slopCalls).size, 12)
  assert.ok(slopCalls.some((call) => call.endsWith('/repo/feat')))
  assert.ok(slopCalls.some((call) => call.endsWith('/repo/fix')))
  const tooltip = (host.callsOf('statusBar.update') as { tooltip: string }[]).at(-1)?.tooltip ?? ''
  assert.ok(tooltip.length <= 256)
  assert.match(tooltip, /\+\d+ more$/)

  const report = String(await worker.command('hookah.status'))
  assert.match(report, /other-19-/)
  assert.deepEqual(worker.refusals, [])
  await worker.deactivate()
})

test('the panel queries only local worktrees of the focused project, with focus first', async () => {
  const { worker, fake } = await setupWorker()
  fake.calls.length = 0
  const answer = await worker.request('hookah.list')
  assert.equal(answer.error, null)
  assert.equal(answer.focusedWorkspaceId, 'w1')
  assert.equal(answer.projectId, 'p')
  assert.deepEqual(
    answer.worktrees.map((w) => [w.workspaceId, w.overall, w.problems, w.running]),
    [
      ['w1', 'fail', 2, false],
      ['w2', null, 0, false]
    ]
  )
  assert.deepEqual(fake.calls.filter((call) => call.startsWith('hookah status')).sort(), [
    'hookah status --json --root /repo/feat /repo/feat', 'hookah status --json --root /repo/fix /repo/fix'
  ])
  assert.equal(fake.calls.some((call) => /\/(other|orphan|srv)\//.test(call)), false)
  assert.equal(answer.worktrees[1].slop.changed?.filesCount, 1)
  assert.equal(nativeEvidence(answer.worktrees[1].slop.changed).summary.structuralExcess, 18)
  assert.deepEqual(fake.calls.filter((call) => /^hookah slop .*\/repo\/fix/.test(call)), [
    'hookah slop --changed --json --root /repo/fix /repo/fix'
  ])
  assert.equal(fake.calls.some((call) => /^hookah (detect|setup) .*\/repo\/fix/.test(call)), false)
  await worker.deactivate()
})

test('without a valid focus the list is empty and runs no commands', async () => {
  const { worker, fake } = await setupWorker({}, null)

  const answer = await worker.request('hookah.list')

  assert.deepEqual(answer, {
    worktrees: [], focusedWorkspaceId: null, projectId: null, error: null, unsupportedWorkspace: null
  })
  assert.deepEqual(fake.calls, [])
  await worker.deactivate()
})

test('a focus without a project ID stays isolated and detects tools at the worktree root', async () => {
  const { worker, fake } = await setupWorker({}, 'orphan')
  fake.calls.length = 0
  const answer = await worker.request('hookah.list')
  assert.equal(answer.projectId, null)
  assert.deepEqual(answer.worktrees.map((w) => w.workspaceId), ['orphan'])
  assert.equal(answer.worktrees[0].projects[0].toolchain?.project, '/orphan/one')
  assert.equal(fake.calls.some((call) => call.endsWith('/orphan/two')), false)
  await worker.deactivate()
})

test('tool health, agent hooks and both slop evidence reports follow the inspected worktree', async () => {
  const { worker, fake } = await setupWorker()
  const answer = await worker.request('hookah.list')
  const focus = answer.worktrees[0]
  assert.deepEqual(focus.projects.map((p) => [p.toolchain?.project, p.health[0].state]), [
    ['/repo/feat', 'fail'], ['/repo/feat/lib', 'idle']
  ])
  assert.deepEqual(focus.agentHooks.map((h) => [h.harness, h.scope]), [
    ['claude', 'project'], ['antigravity', 'project'], ['zcode', 'user'], ['kimi', 'user'], ['codex', null]
  ])
  assert.deepEqual([nativeEvidence(focus.slop.overall).summary.structuralExcess, nativeEvidence(focus.slop.changed).summary.structuralExcess], [36, 18])

  fake.calls.length = 0
  const { worktree: sibling, error } = await worker.request('hookah.inspect', { workspaceId: 'w2' })
  assert.equal(error, null)
  assert.equal(sibling?.projects[0].health[0].state, 'idle')
  assert.equal(nativeEvidence(sibling?.slop.changed).summary.structuralExcess, 18)
  assert.ok(fake.calls.includes('hookah setup --detect /repo/fix'))
  assert.ok(fake.calls.includes('hookah slop --changed --json --root /repo/fix /repo/fix'))
  assert.equal(fake.calls.some((call) => call.endsWith('/repo/feat')), false)
  await worker.deactivate()
})

test('panel requests cannot query or modify a worktree outside the current project', async () => {
  const { worker, fake } = await setupWorker()
  fake.calls.length = 0
  const input = { workspaceId: 'outside' }
  assert.equal((await worker.request('hookah.inspect', input)).worktree, null)
  assert.equal((await worker.request('hookah.check', input)).started, false)
  assert.equal((await worker.request('hookah.setup', input)).ok, false)
  assert.deepEqual(fake.calls, [])
  await worker.deactivate()
})

test('a binary without slop still supplies the focused worktree health', async () => {
  const { worker, fake } = await setupWorker()
  main.runner.exec = async (file, args, options) => args[0] === 'slop'
    ? { code: 2, stdout: '', stderr: "error: unrecognized subcommand 'slop'", failed: null }
    : fake.exec(file, args, options)
  const answer = await worker.request('hookah.list')
  assert.equal(answer.error, null)
  assert.deepEqual(answer.worktrees[0].slop, { overall: null, changed: null })
  assert.equal(answer.worktrees[0].projects[0].health[0].state, 'fail')
  assert.ok(answer.worktrees[0].agentHooks.length > 0)
  await worker.deactivate()
})

test('panel setup writes missing project hooks in the selected sibling and posts a refresh', async () => {
  const { worker, fake } = await setupWorker()
  const before = worker.posts.length
  const answer = await worker.request('hookah.setup', { workspaceId: 'w2' })
  assert.equal(answer.ok, true)
  assert.match(answer.message, /claude: wrote its project config in fix/)
  assert.deepEqual(fake.calls.filter((call) => call.startsWith('hookah setup ') && !call.startsWith('hookah setup --detect')), [
    'hookah setup claude --scope project /repo/fix', 'hookah setup antigravity --scope project /repo/fix'
  ])
  assert.deepEqual(worker.posts.slice(before).filter((post) => post.event === 'hookah.changed').map((post) => post.payload), [
    { workspaceId: 'w2' }
  ])
  await worker.deactivate()
})

test('a missing hookah is reported, not thrown', async () => {
  const { worker } = await setupWorker()
  main.runner.exec = async () => ({ code: null, stdout: '', stderr: '', failed: 'spawn hookah ENOENT' })
  const answer = await worker.request('hookah.list')
  assert.equal(answer.focusedWorkspaceId, 'w1')
  assert.deepEqual(answer.worktrees.map((w) => w.workspaceId), ['w1', 'w2'])
  assert.match(String(answer.error), /cannot run `hookah`/)
  await worker.deactivate()
})

test('a failed status read is distinct from a worktree without a result', async () => {
  const { worker, fake } = await setupWorker()
  main.runner.exec = async (file, args, options) => {
    if (args[0] === 'status' && options.cwd === '/repo/feat') {
      return { code: 2, stdout: '', stderr: "error: unrecognized subcommand 'status'", failed: null }
    }
    return fake.exec(file, args, options)
  }
  const answer = await worker.request('hookah.list')
  assert.equal(answer.error, null)
  assert.deepEqual(
    answer.worktrees.map((w) => [w.workspaceId, w.overall, w.statusError]),
    [['w1', null, 'this hookah is too old: update it'], ['w2', null, null]]
  )
  await worker.deactivate()
})

test('an explicit non-local focus never substitutes a matching local name or branch', async () => {
  // setupWorker supplies "feat" as the context name and branch even for this remote ID.
  const { worker } = await setupWorker({}, 'w3')

  const listed = await worker.request('hookah.list')

  assert.equal(listed.focusedWorkspaceId, null)
  assert.equal(listed.unsupportedWorkspace?.workspaceId, 'w3')
  assert.equal(listed.unsupportedWorkspace?.hostId, 'ssh:box')
  await worker.deactivate()
})

test('hookah.check reports unbridged guidance without running check for an explicit non-local focus', async () => {
  const { worker, fake } = await setupWorker({}, 'w3')

  const message = String(await worker.command('hookah.check'))

  assert.match(message, /unbridged paired or remote server/)
  assert.equal(fake.calls.some((call) => call.startsWith('hookah check')), false)
  await worker.deactivate()
})

test('hookah.setup reports unbridged guidance without running setup for an explicit non-local focus', async () => {
  const { worker, fake } = await setupWorker({}, 'w3')

  const result = String(await worker.command('hookah.setup'))

  assert.match(result, /unbridged paired or remote server/)
  assert.equal(fake.calls.some((call) => call.startsWith('hookah setup')), false)
  await worker.deactivate()
})

test('a panel check that cannot launch exposes its error alongside the saved result', async () => {
  const { worker, fake } = await setupWorker()
  main.runner.exec = async (file, args, options) => {
    if (args[0] === 'check') return { code: null, stdout: '', stderr: '', failed: 'check timed out' }
    return fake.exec(file, args, options)
  }

  const started = await worker.request('hookah.check', { workspaceId: 'w1' })
  await tick()
  const answer = await worker.request('hookah.list')

  assert.equal(started.started, true)
  assert.deepEqual(
    answer.worktrees.map((w) => [w.workspaceId, w.overall, w.checkError]),
    [['w1', 'fail', 'check timed out'], ['w2', null, null]]
  )
  await worker.deactivate()
})

test('the status command reports local worktrees across projects', async () => {
  const { worker } = await setupWorker()
  const text = String(await worker.command('hookah.status'))
  assert.match(text, /^\* feat \(feat\): 2 problems, diff 1f, 18 excess\n  a\.rs:1: x/)
  assert.match(text, /other \(main\): Unchecked, diff 1f, 18 excess/)
  assert.equal(text.includes('far ('), false)
  await worker.deactivate()
})

test('an unavailable binary with a long path still fits the tooltip limit', async () => {
  const { worker, host } = await setupWorker({ hookahPath: 'missing-'.repeat(70) })
  main.runner.exec = async () => ({ code: null, stdout: '', stderr: '', failed: 'spawn hookah ENOENT' })
  await worker.emit('workspace.changed', { context: { workspaceId: 'w1', branch: 'feature/feat', displayName: 'feat', terminals: [] } })
  await tick()
  const update = (host.callsOf('statusBar.update') as { text: string; tooltip: string }[]).at(-1)
  assert.deepEqual(worker.refusals, [])
  assert.equal(update?.text, 'hookah: unavailable')
  assert.equal(update?.tooltip.length, 256)
  assert.match(update?.tooltip ?? '', /\.\.\.$/)
  await worker.deactivate()
})

test('settings default to expected values', async () => {
  const { worker } = await setupWorker()

  const initial = await worker.request('hookah.settings.get')

  assert.deepEqual(initial, { hookahPath: 'hookah', setup: 'suggest', checkTimeoutSeconds: 300, wslDistro: '', remoteHosts: '' })
  await worker.deactivate()
})

test('settings reject invalid modes without persisting or posting a refresh', async () => {
  const { worker } = await setupWorker()
  const before = worker.posts.length

  const invalid = await worker.request('hookah.settings.set', { setup: 'invalid' as 'suggest', hookahPath: '/bin/bad' })

  assert.match(invalid.error ?? '', /suggest, auto, or off/)
  assert.deepEqual(invalid.settings, { hookahPath: 'hookah', setup: 'suggest', checkTimeoutSeconds: 300, wslDistro: '', remoteHosts: '' })
  assert.equal(worker.posts.length, before)
  await worker.deactivate()
})

test('settings persist normalized values and refresh the panel and status bar', async () => {
  const { worker, host } = await setupWorker()
  const before = worker.posts.length
  const barBefore = host.callsOf('statusBar.update').length

  const updated = await worker.request('hookah.settings.set', {
    hookahPath: '  /bin/custom  ', setup: 'off', checkTimeoutSeconds: 2500
  })
  const stored = await worker.request('hookah.settings.get')
  await tick()

  const expected = { hookahPath: '/bin/custom', setup: 'off', checkTimeoutSeconds: 1800, wslDistro: '', remoteHosts: '' }
  assert.deepEqual(updated, { settings: expected, error: null })
  assert.deepEqual(stored, expected)
  assert.deepEqual(host.data().settings, { hookahPath: '/bin/custom', setup: 'off', checkTimeoutSeconds: 1800 })
  assert.equal(worker.posts.slice(before).some((post) => post.event === 'hookah.changed'), true)
  assert.equal(host.callsOf('statusBar.update').length > barBefore, true)
  await worker.deactivate()
})

test('settings clamp low check timeouts to the minimum', async () => {
  const { worker } = await setupWorker()

  const low = await worker.request('hookah.settings.set', { checkTimeoutSeconds: 3 })

  assert.equal(low.settings.checkTimeoutSeconds, 10)
  await worker.deactivate()
})

test('native setting changes refresh the panel and status bar', async () => {
  const { worker, host, writeSetting } = await setupWorker()
  const before = worker.posts.length
  const barBefore = host.callsOf('statusBar.update').length
  await writeSetting('setup', 'off')
  assert.equal((await worker.request('hookah.settings.get')).setup, 'off')
  assert.deepEqual(worker.posts.slice(before).map((post) => post.payload), [{ workspaceId: null }])
  await tick()
  assert.ok(host.callsOf('statusBar.update').length > barBefore)
  assert.deepEqual(worker.refusals, [])
  await worker.deactivate()
})

test('the check command runs in the background and notifies', async () => {
  const { worker, host, fake } = await setupWorker()
  let finishCheck!: () => void
  const checkInProgress = new Promise<void>((resolve) => { finishCheck = resolve })
  main.runner.exec = async (file, args, options) => {
    if (args[0] === 'check') await checkInProgress
    return fake.exec(file, args, options)
  }
  try {
    const first = String(await worker.command('hookah.check'))
    assert.match(first, /checking feat/)
    assert.match(String(await worker.command('hookah.check')), /already running/)
  } finally {
    finishCheck()
  }
  await tick()
  assert.ok(fake.calls.includes('hookah check --changed --root /repo/feat /repo/feat'))
  assert.deepEqual(notices(host), ['hookah: feat'])
  assert.equal(worker.posts.some((p) => p.event === 'hookah.changed'), true)
  await worker.deactivate()
})

test('the setup command installs project hooks where supported and prints user setup commands', async () => {
  const { worker, fake } = await setupWorker()
  const text = String(await worker.command('hookah.setup'))
  assert.match(text, /claude: wrote its project config in feat/)
  assert.match(text, /antigravity: wrote its project config in feat/)
  assert.match(text, /zcode:.*hookah setup zcode --scope user/)
  assert.match(text, /kimi: has no project config/)
  assert.equal(text.includes('codex'), false)
  assert.deepEqual(
    fake.calls.filter((c) => c.startsWith('hookah setup ') && !c.startsWith('hookah setup --detect')),
    ['hookah setup claude --scope project /repo/feat', 'hookah setup antigravity --scope project /repo/feat']
  )
  await worker.deactivate()
})

test('suggest mode only notifies, once per worktree and agent', async () => {
  const { worker, host, fake } = await setupWorker()
  for (let i = 0; i < 2; i++) {
    const decision = await worker.hooks.fire('agent.launch.before', launch('claude'))
    assert.equal(decision.kind, 'continue')
  }
  await tick()
  assert.deepEqual(notices(host), ['hookah is not set up for claude'])
  assert.equal(fake.calls.some((c) => c.startsWith('hookah setup claude')), false)
  await worker.deactivate()
})

test('auto mode sets up the agent before it starts, and tells the user', async () => {
  const { worker, host, fake } = await setupWorker({ setup: 'auto' })
  const decision = await worker.hooks.fire('agent.launch.before', launch('claude'))
  assert.deepEqual(decision, { kind: 'continue', event: launch('claude') })
  assert.ok(fake.calls.includes('hookah setup claude --scope project /repo/feat'))
  await tick()
  assert.deepEqual(notices(host), ['hookah: set up for claude'])
  await worker.deactivate()
})

test('auto mode resolves the launch hook worktree ID to the workspace list entry', async () => {
  const { worker, fake } = await setupWorker({ setup: 'auto' })
  const otherProject = launch('claude', { workspaceId: 'other-project::/repo/feat' })
  assert.deepEqual(await worker.hooks.fire('agent.launch.before', otherProject), { kind: 'continue', event: otherProject })
  assert.equal(fake.calls.some((c) => c.startsWith('hookah setup claude')), false)

  const event = launch('claude', { workspaceId: 'p::/repo/feat' })
  assert.deepEqual(await worker.hooks.fire('agent.launch.before', event), { kind: 'continue', event })
  assert.ok(fake.calls.includes('hookah setup claude --scope project /repo/feat'))
  await worker.deactivate()
})

test('auto mode never writes the user config for an agent without a project config', async () => {
  const { worker, host, fake } = await setupWorker({ setup: 'auto' })
  await worker.hooks.fire('agent.launch.before', launch('kimi'))
  await tick()
  assert.equal(fake.calls.some((c) => c.startsWith('hookah setup kimi')), false)
  assert.deepEqual(notices(host), ['hookah is not set up for kimi'])
  await worker.deactivate()
})

test('ZCode launch suggests user setup once in both modes even with project hooks', async () => {
  for (const setup of ['suggest', 'auto']) {
    const { worker, host, fake } = await setupWorker({ setup })
    const event = launch('zcode')
    for (let i = 0; i < 2; i++) {
      assert.deepEqual(await worker.hooks.fire('agent.launch.before', event), { kind: 'continue', event })
    }
    await tick()
    const notifications = host.callsOf('notifications.show') as { title: string; body: string }[]
    assert.equal(notifications.length, 1)
    assert.match(notifications[0].body, /hookah setup zcode --scope user/)
    assert.equal(fake.calls.some((c) => c.startsWith('hookah setup zcode')), false)
    await worker.deactivate()
  }
})

test('ZCode with user hooks needs no launch suggestion or palette setup', async () => {
  const detection = 'zcode: installed (binary /bin/zcode); project: not configured; user: configured\n'
  const { worker, host, fake } = await setupWorker({ setup: 'auto' }, 'w1', detection)
  const event = launch('zcode')
  assert.deepEqual(await worker.hooks.fire('agent.launch.before', event), { kind: 'continue', event })
  assert.match(String(await worker.command('hookah.setup')), /nothing to set up/)
  await tick()
  assert.deepEqual(notices(host), [])
  assert.equal(fake.calls.some((c) => c.startsWith('hookah setup zcode')), false)
  await worker.deactivate()
})

test('nothing happens when it is off, configured, unknown, or not a worktree', async () => {
  const off = await setupWorker({ setup: 'off' })
  await off.worker.hooks.fire('agent.launch.before', launch('claude'))
  assert.equal(off.fake.calls.some((c) => c.startsWith('hookah setup')), false)
  await off.worker.deactivate()

  const { worker, host, fake } = await setupWorker({ setup: 'auto' })
  for (const event of [launch('codex'), launch('gemini'), launch('claude', { workspaceKind: 'folder' }), launch('claude', { workspaceId: null })]) {
    assert.equal((await worker.hooks.fire('agent.launch.before', event)).kind, 'continue')
  }
  await tick()
  assert.equal(fake.calls.some((c) => c.startsWith('hookah setup codex') || c.startsWith('hookah setup claude')), false)
  assert.deepEqual(notices(host), [])
  await worker.deactivate()
})

test('the launch hook passes when hookah fails', async () => {
  const { worker } = await setupWorker({ setup: 'auto' })
  main.runner.exec = async () => ({ code: null, stdout: '', stderr: '', failed: 'spawn hookah ENOENT' })
  const decision = await worker.hooks.fire('agent.launch.before', launch('claude'))
  assert.equal(decision.kind, 'continue')
  assert.ok(worker.logs.some((l) => l.includes('agent.launch.before')))
  await worker.deactivate()
})

test('an agent that finishes makes the panel look again', async () => {
  const { worker } = await setupWorker()
  const before = worker.posts.length
  await worker.emit('agent.status.changed', {
    workspaceId: 'w1',
    workspaceListId: 'w1',
    paneKey: 'pane',
    state: 'done',
    receivedAt: 1
  })
  assert.ok(worker.posts.length > before)
  const quiet = worker.posts.length
  await worker.emit('agent.status.changed', {
    workspaceId: 'w1',
    workspaceListId: 'w1',
    paneKey: 'pane',
    state: 'working',
    receivedAt: 2
  })
  assert.equal(worker.posts.length, quiet)
  await worker.deactivate()
})

test('a focus change refreshes the panel once, even as the terminal list changes', async () => {
  const { worker } = await setupWorker()
  const before = worker.posts.length
  const first = { workspaceId: 'w2', branch: 'fix', displayName: 'fix', terminals: [] }
  await worker.emit('workspace.changed', { context: first })
  assert.equal(worker.posts.length, before + 1)

  await worker.emit('workspace.changed', { context: { ...first, terminals: [{ id: 't1' }] } })
  assert.equal(worker.posts.length, before + 1)

  await worker.emit('workspace.changed', {
    context: { workspaceId: 'w1', branch: 'feat', displayName: 'feat', terminals: [] }
  })
  assert.equal(worker.posts.length, before + 2)
  await worker.deactivate()
})

test('unbridged remote focus sets status bar to hookah: remote with actionable tooltip', async () => {
  const { worker, host } = await setupWorker({}, 'w3')

  const last = (host.callsOf('statusBar.update') as { text?: string; tone?: string; icon?: string; tooltip?: string }[]).at(-1)

  assert.equal(last?.text, 'hookah: remote')
  assert.equal(last?.tone, 'neutral')
  assert.equal(last?.icon, 'info')
  assert.match(last?.tooltip ?? '', /^far: Set WSL distribution in Settings or run hookah ui on the server\.$/)
  await worker.deactivate()
})

test('settings reject invalid wslDistro values without persisting', async () => {
  const { worker } = await setupWorker()

  const rejected = await worker.request('hookah.settings.set', { wslDistro: '-bad;id' })

  assert.match(rejected.error ?? '', /Invalid WSL distribution name/)
  assert.equal(rejected.settings.wslDistro, '')
  await worker.deactivate()
})

test('settings persist trimmed valid wslDistro values and refresh the panel', async () => {
  const { worker } = await setupWorker()
  const before = worker.posts.length

  const saved = await worker.request('hookah.settings.set', { wslDistro: '  runtime:a=Ubuntu, wsl:d=Debian  ' })

  assert.equal(saved.error, null)
  assert.equal(saved.settings.wslDistro, 'runtime:a=Ubuntu, wsl:d=Debian')
  assert.equal(worker.posts.slice(before).some((post) => post.event === 'hookah.changed'), true)
  await worker.deactivate()
})

test('agent.launch.before stays local-only and never runs setup on a remote workspace ID', async () => {
  const { worker, fake } = await setupWorker({ setup: 'auto', wslDistro: 'Ubuntu' }, 'w1')
  const remoteEvent = launch('claude', { workspaceId: 'w3' })

  const decision = await worker.hooks.fire('agent.launch.before', remoteEvent)

  assert.deepEqual(decision, { kind: 'continue', event: remoteEvent })
  assert.equal(fake.calls.some((call) => call.startsWith('hookah setup claude')), false)
  await worker.deactivate()
})
