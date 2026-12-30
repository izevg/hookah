// Unit and worker integration tests for the opt-in WSL paired-server bridge.
import { assert, test } from 'orca/testing'
import type { Exec, ExecResult } from '../src/hookah'
import {
  listWslWorktrees, matchWslWorktree, normalizePosixRoot, parseServerWorktrees, parseWslMapping,
  resolveWslDistro, verifyRootMatch, wslCandidates, wslExec, type ServerWorktree
} from '../src/wsl/bridge'
import {
  hookahStubEntries, keyedExec, mountHookahWorker, nativeEvidence, okResult, slopJson, statusJson, tick, workspaceCtx,
  type SlopFileStub, type TestContext, type WorktreeStub
} from './fixtures/hookah'

const SH_WRAPPER = 'PATH="$HOME/.local/bin:$PATH"; exec "$@"'
const serverJson = (worktrees: Record<string, unknown>[]) => JSON.stringify({ ok: true, result: { worktrees } })
const formatWslCall = (key: string, cwd: string) => `${key} [cwd=${cwd}]`

const LOCAL_WORKTREE = { id: 'local-1', kind: 'worktree', name: 'local-app', projectId: 'loc', path: '/local/app', branch: 'dev', hostId: 'local' }
const ENOENT: ExecResult = { code: null, stdout: '', stderr: '', failed: 'spawn hookah ENOENT' }

const serverRow = (name: string, extra: Record<string, unknown> = {}, repo = 'r', path = `/w/${name}`, branch = 'main') =>
  ({ id: `${repo}::${path}`, repoId: repo, displayName: name, branch, path, ...extra })

const REPO_A_MAIN = '/home/dev/work/repo-a/main'
const REPO_A_FIX = '/home/dev/work/repo-a/fix'
const REPO_B_MAIN = '/home/dev/work/repo-b/main'
const REPO_A_ID = `repo-a::${REPO_A_MAIN}`
const REPO_A_FIX_ID = `repo-a::${REPO_A_FIX}`
const REPO_B_ID = `repo-b::${REPO_B_MAIN}`
const CLAUDE_MISSING = 'claude: installed (binary /usr/bin/claude); project: not configured; user: not configured\n'

const SERVER_WORKTREES_JSON = serverJson([
  serverRow('main', { hostId: 'local' }, 'repo-a', REPO_A_MAIN, 'refs/heads/main'),
  serverRow('fix', { hostId: 'local', baseRef: 'refs/heads/main' }, 'repo-a', REPO_A_FIX, 'refs/heads/fix'),
  serverRow('main', { hostId: 'local' }, 'repo-b', REPO_B_MAIN, 'refs/heads/main')
])

const localWorktreeCommands = (path: string, changedDebt: number, files?: SlopFileStub[]): [string, ExecResult][] => [
  ['hookah --version', okResult('hookah 0.7.2\n')],
  [`hookah status --json --root ${path}`, okResult(statusJson(path, 'pass', 0, []))],
  [`hookah slop --changed --json --root ${path}`, okResult(slopJson(path, changedDebt, { files, changedOnly: true }))]
]

const wslListArgv = (distro: string, ...command: string[]) =>
  ['wsl.exe', '-d', distro, '--exec', 'sh', '-lc', SH_WRAPPER, '_', ...command].join(' ')

const wslCdArgv = (distro: string, cwd: string, ...command: string[]) =>
  ['wsl.exe', '-d', distro, '--cd', cwd, '--exec', 'sh', '-lc', SH_WRAPPER, '_', ...command].join(' ')

const CHECK_B_KEY = wslCdArgv('Ubuntu', REPO_B_MAIN, 'hookah', 'check', '--changed', '--root', REPO_B_MAIN)
const SETUP_A_KEY = wslCdArgv('Ubuntu', REPO_A_MAIN, 'hookah', 'setup', 'claude', '--scope', 'project')

const wslWorktreeTable = (distro: string, stubs: WorktreeStub[], listJson = SERVER_WORKTREES_JSON) => new Map<string, ExecResult>([
  [wslListArgv(distro, 'orca', 'worktree', 'list', '--json'), okResult(listJson)],
  [wslCdArgv(distro, '/', 'hookah', '--version'), okResult('hookah 0.7.2\n')],
  ...stubs.flatMap((stub) => hookahStubEntries((cwd, file, ...args) => wslCdArgv(distro, cwd, file, ...args), stub))
])

const repoASetupTable = () => wslWorktreeTable('Ubuntu', [
  { path: REPO_A_MAIN, setupDetect: CLAUDE_MISSING, extra: [[SETUP_A_KEY, okResult('wrote .claude/settings.json\n')]] },
  { path: REPO_A_FIX }
])
const repoBCheckTable = () => wslWorktreeTable('Ubuntu', [{ path: REPO_B_MAIN, extra: [[CHECK_B_KEY, okResult('PASS .\n')]] }])
const hasOnlyWslCall = (calls: string[], key: string) =>
  calls.includes(`${key} [cwd=.]`) && calls.every((call) => call.startsWith('wsl.exe '))

async function mountWslWorker(options: {
  table: Map<string, ExecResult>; wslDistro: string; readContext: TestContext | (() => TestContext)
  workspaces?: unknown[]; settings?: Record<string, string | number>
}) {
  const calls: string[] = []
  const mounted = await mountHookahWorker({
    exec: keyedExec(options.table, calls, formatWslCall),
    listing: { workspaces: options.workspaces ?? [], truncated: false },
    readContext: options.readContext,
    settings: { ...options.settings, wslDistro: options.wslDistro }
  })
  return { ...mounted, calls }
}

async function mountRepoASetup(settings?: Record<string, string | number>) {
  const mounted = await mountWslWorker({ table: repoASetupTable(), wslDistro: 'Ubuntu', settings, readContext: workspaceCtx(REPO_A_ID) })
  mounted.calls.length = 0
  return mounted
}

const mountMixedHostWorker = (table: Map<string, ExecResult>, local = LOCAL_WORKTREE) =>
  mountWslWorker({ table, wslDistro: 'Ubuntu', workspaces: [local], readContext: workspaceCtx(REPO_B_ID) })

test('parseWslMapping parses a single bare distribution name', () => {
  const parsed = parseWslMapping('  Ubuntu-24.04  ')

  assert.deepEqual(parsed, { defaultDistro: 'Ubuntu-24.04', byHost: {}, error: null })
})

test('parseWslMapping parses explicit hostId=Distro pairs', () => {
  const parsed = parseWslMapping('runtime:abc=Ubuntu, wsl:debian=Debian')

  assert.deepEqual(parsed, { defaultDistro: null, byHost: { 'runtime:abc': 'Ubuntu', 'wsl:debian': 'Debian' }, error: null })
})

test('parseWslMapping rejects a distribution name with a leading hyphen', () => {
  const parsed = parseWslMapping('-Ubuntu')

  assert.equal(parsed.defaultDistro, null)
  assert.match(parsed.error ?? '', /Invalid WSL distribution name/)
})

test('parseWslMapping rejects shell metacharacters in distribution names', () => {
  const parsed = parseWslMapping('runtime:abc=Ubuntu$(whoami)')

  assert.deepEqual(parsed.byHost, {})
  assert.match(parsed.error ?? '', /Invalid WSL distribution name/)
})

test('parseWslMapping rejects whitespace inside a distribution name', () => {
  const parsed = parseWslMapping('Ubuntu 24')

  assert.equal(parsed.defaultDistro, null)
  assert.match(parsed.error ?? '', /Invalid WSL distribution name/)
})

test('resolveWslDistro prefers an explicit hostId mapping over the default distribution', () => {
  const mapping = parseWslMapping('Ubuntu, runtime:deb=Debian')

  const distro = resolveWslDistro(mapping, 'runtime:deb')

  assert.equal(distro, 'Debian')
})

test('resolveWslDistro falls back to the default distribution for an unmapped remote host', () => {
  const mapping = parseWslMapping('Ubuntu, runtime:deb=Debian')

  const distro = resolveWslDistro(mapping, 'runtime:other')

  assert.equal(distro, 'Ubuntu')
})

test('resolveWslDistro returns null for local workspaces even when a default distribution is set', () => {
  const mapping = parseWslMapping('Ubuntu')

  const distro = resolveWslDistro(mapping, 'local')

  assert.equal(distro, null)
})

test('normalizePosixRoot strips trailing slashes from a POSIX path', () => {
  const normalized = normalizePosixRoot('/home/dev/repo///')

  assert.equal(normalized, '/home/dev/repo')
})

test('normalizePosixRoot preserves the POSIX root slash', () => {
  const normalized = normalizePosixRoot('///')

  assert.equal(normalized, '/')
})

test('verifyRootMatch accepts equivalent normalized roots', () => {
  const matched = verifyRootMatch('/home/dev/repo', '/home/dev/repo/')

  assert.equal(matched, true)
})

test('verifyRootMatch rejects mismatched roots', () => {
  const matched = verifyRootMatch('/home/dev/repo-a', '/home/dev/repo-b')

  assert.equal(matched, false)
})

test('verifyRootMatch rejects a null reported root', () => {
  const matched = verifyRootMatch('/home/dev/repo', null)

  assert.equal(matched, false)
})

test('parseServerWorktrees normalizes wrapped orca worktree list JSON', () => {
  const entries = parseServerWorktrees(SERVER_WORKTREES_JSON)

  assert.deepEqual(entries, [
    { id: 'repo-a::/home/dev/work/repo-a/main', repoId: 'repo-a', projectId: null, name: 'main', branch: 'main', baseRef: null, path: '/home/dev/work/repo-a/main' },
    { id: 'repo-a::/home/dev/work/repo-a/fix', repoId: 'repo-a', projectId: null, name: 'fix', branch: 'fix', baseRef: 'refs/heads/main', path: '/home/dev/work/repo-a/fix' },
    { id: 'repo-b::/home/dev/work/repo-b/main', repoId: 'repo-b', projectId: null, name: 'main', branch: 'main', baseRef: null, path: '/home/dev/work/repo-b/main' }
  ])
})

test('parseServerWorktrees accepts rows with hostId local', () => {
  const json = serverJson([serverRow('a', { hostId: 'local' })])

  const entries = parseServerWorktrees(json)

  assert.deepEqual(entries.map((entry) => entry.id), ['r::/w/a'])
})

test('parseServerWorktrees filters out rows with non-local hostId', () => {
  const json = serverJson([serverRow('local', { hostId: 'local' }), serverRow('ssh', { hostId: 'ssh:box' }), serverRow('rt', { hostId: 'runtime:other' })])

  const entries = parseServerWorktrees(json)

  assert.deepEqual(entries.map((entry) => entry.id), ['r::/w/local'])
})

test('parseServerWorktrees filters out rows with non-local host or remote flag', () => {
  const json = serverJson([
    serverRow('local', { host: 'local' }), serverRow('host', { host: 'ssh:box' }),
    serverRow('r1', { isRemote: true }), serverRow('r2', { remote: true })
  ])

  const entries = parseServerWorktrees(json)

  assert.deepEqual(entries.map((entry) => entry.id), ['r::/w/local'])
})

test('matchWslWorktree matches strictly by exact ID and isolates same-name repos', () => {
  const entries: ServerWorktree[] = parseServerWorktrees(SERVER_WORKTREES_JSON)

  const match = matchWslWorktree(entries, 'repo-b::/home/dev/work/repo-b/main')

  assert.deepEqual(match, { focus: entries[2], siblings: [] })
})

test('matchWslWorktree preserves same-repo siblings for an exact ID match', () => {
  const entries: ServerWorktree[] = parseServerWorktrees(SERVER_WORKTREES_JSON)

  const matched = matchWslWorktree(entries, 'repo-a::/home/dev/work/repo-a/main')

  assert.deepEqual(matched, { focus: entries[0], siblings: [entries[1]] })
})

test('matchWslWorktree rejects branch or name-only identifiers', () => {
  const entries: ServerWorktree[] = parseServerWorktrees(SERVER_WORKTREES_JSON)

  const matched = matchWslWorktree(entries, 'main')

  assert.equal(matched, null)
})

test('a canonical project match keeps only siblings in the owning repo', () => {
  const projectId = 'github:izevg/hookah'
  const entries = parseServerWorktrees(serverJson([
    serverRow('current', { projectId }, 'repo-a'),
    serverRow('sibling', { projectId }, 'repo-a'),
    serverRow('other', { projectId }, 'repo-b')
  ]))

  const matched = matchWslWorktree(entries, 'desktop', { projectId, path: '/w/current' })

  assert.deepEqual(matched, { focus: entries[0], siblings: [entries[1]] })
})

test('a canonical project match rejects ambiguous rows at the same path', () => {
  const projectId = 'github:izevg/hookah'
  const path = '/w/shared'
  const entries = parseServerWorktrees(serverJson([
    serverRow('a', { projectId }, 'repo-a', path),
    serverRow('b', { projectId }, 'repo-b', path)
  ]))

  const matched = matchWslWorktree(entries, 'desktop', { projectId, path })

  assert.equal(matched, null)
})

test('listWslWorktrees invokes wsl.exe with --exec argv array and parses entries', async () => {
  const calls: string[] = []
  const listKey = wslListArgv('Ubuntu', 'orca', 'worktree', 'list', '--json')
  const exec = keyedExec(new Map([[listKey, okResult(SERVER_WORKTREES_JSON)]]), calls, formatWslCall)

  const entries = await listWslWorktrees(exec, 'Ubuntu')

  assert.equal(entries.length, 3)
  assert.deepEqual(calls, [`${listKey} [cwd=.]`])
})

test('wslExec forwards cwd and arguments to wsl.exe via --exec without shell interpolation', async () => {
  const recorded: { file: string; args: string[]; cwd: string; timeoutMs: number }[] = []
  const baseExec: Exec = async (file, args, options) => {
    recorded.push({ file, args, cwd: options.cwd, timeoutMs: options.timeoutMs })
    return okResult('ok\n')
  }
  const exec = wslExec(baseExec, 'Ubuntu')

  await exec('hookah', ['status', '--json', '--root', '/home/dev/my repo'], { cwd: '/home/dev/my repo', timeoutMs: 9000 })

  assert.deepEqual(recorded, [{ file: 'wsl.exe', cwd: '.', timeoutMs: 9000,
    args: ['-d', 'Ubuntu', '--cd', '/home/dev/my repo', '--exec', 'sh', '-lc', SH_WRAPPER, '_', 'hookah', 'status', '--json', '--root', '/home/dev/my repo'] }])
})

test('wslCandidates ignores Windows executable paths', () => {
  const bins = wslCandidates('C:\\Users\\dev\\AppData\\Local\\hookah\\bin\\hookah.exe')

  assert.deepEqual(bins, ['hookah'])
})

test('wslCandidates preserves explicit Linux paths ahead of PATH lookup', () => {
  const bins = wslCandidates('/opt/bin/hookah')

  assert.deepEqual(bins, ['/opt/bin/hookah', 'hookah'])
})

test('configured wslDistro resolves a server workspace absent from Desktop workspace.list', async () => {
  const table = wslWorktreeTable('Ubuntu', [
    { path: REPO_A_MAIN, standing: 'fail', problems: 1, lines: ['src/lib.rs:5: fail'], changedDebt: 12, overallDebt: 28,
      setupDetect: 'claude: installed (binary /usr/bin/claude); project: configured; user: not configured\n',
      detectOut: `project: ${REPO_A_MAIN}\necosystem: rust\ncache: hit\ntools:\n  lint clippy: cargo clippy\n` },
    { path: REPO_A_FIX, standing: 'pass', changedDebt: 4 }
  ])
  const { worker } = await mountWslWorker({ table, wslDistro: 'Ubuntu', readContext: workspaceCtx(REPO_A_ID) })

  const answer = await worker.request('hookah.list')

  assert.deepEqual([answer.error, answer.unsupportedWorkspace, answer.focusedWorkspaceId, answer.projectId, nativeEvidence(answer.worktrees[0].slop.overall).summary.structuralExcess],
    [null, null, REPO_A_ID, 'repo-a', 28])
  assert.deepEqual(answer.worktrees.map((w) => [w.workspaceId, w.hostLabel, w.overall, w.problems, nativeEvidence(w.slop.changed).summary.structuralExcess]),
    [[REPO_A_ID, 'WSL: Ubuntu', 'fail', 1, 12], [REPO_A_FIX_ID, 'WSL: Ubuntu', 'pass', 0, 4]])
  await worker.deactivate()
})

test('switching workspace.changed between two same-name WSL repos emits focusChanged and returns target repo', async () => {
  const ctxA = workspaceCtx(REPO_A_ID)
  const ctxB = workspaceCtx(REPO_B_ID)
  let currentContext = ctxA
  const table = wslWorktreeTable('Ubuntu', [
    { path: REPO_A_MAIN, standing: 'fail', problems: 1, lines: ['a.rs:1: fail'], changedDebt: 12, overallDebt: 28 },
    { path: REPO_A_FIX, standing: 'pass', changedDebt: 4 }, { path: REPO_B_MAIN, standing: 'pass', changedDebt: 3, overallDebt: 9 }
  ])
  const { worker } = await mountWslWorker({ table, wslDistro: 'Ubuntu', readContext: () => currentContext })
  await worker.emit('workspace.changed', { context: ctxA })
  await tick()
  const postsBefore = worker.posts.length

  currentContext = ctxB
  await worker.emit('workspace.changed', { context: ctxB })
  const answer = await worker.request('hookah.list')

  assert.deepEqual(worker.posts.slice(postsBefore).map(({ event, payload }) => ({ event, payload })),
    [{ event: 'hookah.changed', payload: { workspaceId: null, focusChanged: true } }])
  assert.deepEqual([answer.focusedWorkspaceId, answer.projectId], [REPO_B_ID, 'repo-b'])
  assert.deepEqual(answer.worktrees.map((w) => [w.workspaceId, w.overall, nativeEvidence(w.slop.overall).summary.structuralExcess]), [[REPO_B_ID, 'pass', 9]])
  await worker.deactivate()
})

test('host-specific hostId=Distro mapping routes commands to the mapped WSL distribution', async () => {
  const debPath = '/home/dev/work/deb/main'
  const debId = `repo-deb::${debPath}`
  const debJson = serverJson([{ id: debId, repoId: 'repo-deb', displayName: 'main', branch: 'main', path: debPath, hostId: 'local' }])
  const table = wslWorktreeTable('Debian', [{ path: debPath, standing: 'pass', changedDebt: 2, overallDebt: 6 }], debJson)
  const { worker, calls } = await mountWslWorker({
    table, wslDistro: 'Ubuntu, runtime:deb=Debian', readContext: workspaceCtx(debId),
    workspaces: [{ id: debId, kind: 'worktree', name: 'main', projectId: 'repo-deb', path: debPath, branch: 'main', hostId: 'runtime:deb' }]
  })

  const answer = await worker.request('hookah.list')

  assert.deepEqual([answer.error, answer.focusedWorkspaceId, answer.worktrees[0].hostLabel], [null, debId, 'WSL: Debian'])
  assert.equal(calls.some((call) => call.includes('-d Debian --exec')), true)
  assert.equal(calls.some((call) => call.includes('-d Ubuntu')), false)
  await worker.deactivate()
})

test('WSL bridge rejects status and slop JSON whose root does not match the verified worktree', async () => {
  const table = wslWorktreeTable('Ubuntu', [{ path: REPO_B_MAIN, reportedRoot: REPO_A_MAIN,
    standing: 'fail', problems: 9, lines: ['wrong.rs:1: bad'], changedDebt: 77, overallDebt: 88 }])
  const { worker } = await mountWslWorker({ table, wslDistro: 'Ubuntu', readContext: workspaceCtx(REPO_B_ID) })

  const answer = await worker.request('hookah.list')

  assert.match(answer.worktrees[0].statusError ?? '', /root mismatch/)
  assert.deepEqual([answer.error, answer.worktrees[0].overall, answer.worktrees[0].slop, answer.worktrees[0].projects[0].toolchain],
    [null, null, { overall: null, changed: null }, null])
  await worker.deactivate()
})

test('WSL bridge runs hookah check --changed inside WSL for the verified worktree', async () => {
  const { worker, calls } = await mountWslWorker({ table: repoBCheckTable(), wslDistro: 'Ubuntu', readContext: workspaceCtx(REPO_B_ID) })

  const started = await worker.request('hookah.check', { workspaceId: REPO_B_ID })
  await tick()

  assert.deepEqual(started, { started: true, error: null })
  assert.equal(calls.includes(`${CHECK_B_KEY} [cwd=.]`), true)
  await worker.deactivate()
})

test('hookah.check palette command runs hookah check inside WSL for bridged focus', async () => {
  const { worker, calls } = await mountWslWorker({ table: repoBCheckTable(), wslDistro: 'Ubuntu', readContext: workspaceCtx(REPO_B_ID) })
  calls.length = 0

  const message = String(await worker.command('hookah.check'))
  await tick()

  assert.match(message, /checking main/)
  assert.equal(calls.includes(`${CHECK_B_KEY} [cwd=.]`), true)
  await worker.deactivate()
})

test('WSL bridge reports unsupportedWorkspace when the focused ID is absent from the configured distro', async () => {
  const table = new Map([[wslListArgv('Ubuntu', 'orca', 'worktree', 'list', '--json'), okResult(SERVER_WORKTREES_JSON)]])
  const { worker, host } = await mountWslWorker({ table, wslDistro: 'Ubuntu', readContext: workspaceCtx('repo-c::/home/dev/work/repo-c/main') })

  const answer = await worker.request('hookah.list')
  const lastBar = (host.callsOf('statusBar.update') as { text?: string; tooltip?: string }[]).at(-1)

  assert.equal(answer.focusedWorkspaceId, null)
  assert.equal(answer.unsupportedWorkspace?.workspaceId, 'repo-c::/home/dev/work/repo-c/main')
  assert.match(answer.unsupportedWorkspace?.reason ?? '', /not found in WSL distribution Ubuntu/)
  assert.equal(lastBar?.text, 'hookah: remote')
  await worker.deactivate()
})

test('hookah.status reports both passing WSL focus and unavailable local worktree on local ENOENT', async () => {
  const table = wslWorktreeTable('Ubuntu', [{ path: REPO_B_MAIN, standing: 'pass', changedDebt: 3 }])
  table.set('hookah --version', ENOENT)
  const { worker } = await mountMixedHostWorker(table)

  const report = String(await worker.command('hookah.status'))

  assert.match(report, /^\* main \(main\): Passed, diff 1f, 3 excess/m)
  assert.equal(report.includes('/100'), false)
  assert.equal(report.includes('debt'), false)
  assert.match(report, /^local-app \(dev\): Status unavailable \(cannot run `hookah`/m)
  await worker.deactivate()
})

test('hookah.status reports both unavailable WSL focus and passing local worktree on WSL ENOENT', async () => {
  const table = new Map<string, ExecResult>([
    [wslListArgv('Ubuntu', 'orca', 'worktree', 'list', '--json'), okResult(SERVER_WORKTREES_JSON)],
    [wslCdArgv('Ubuntu', '/', 'hookah', '--version'), ENOENT], ...localWorktreeCommands('/local/app', 5)
  ])
  const { worker } = await mountMixedHostWorker(table)

  const report = String(await worker.command('hookah.status'))

  assert.match(report, /^\* main \(main\): Status unavailable \(cannot run `hookah` in WSL distribution Ubuntu/m)
  assert.match(report, /^local-app \(dev\): Passed, diff 1f, 5 excess/m)
  await worker.deactivate()
})

test('hookah.status reports both WSL discovery error and passing local worktree', async () => {
  const table = new Map<string, ExecResult>([
    [wslListArgv('Ubuntu', 'orca', 'worktree', 'list', '--json'), { code: 127, stdout: '', stderr: 'orca: not found\n', failed: null }],
    ...localWorktreeCommands('/local/app', 0, [])
  ])
  const { worker } = await mountMixedHostWorker(table, { ...LOCAL_WORKTREE, branch: 'main' })

  const report = String(await worker.command('hookah.status'))

  assert.match(report, /^\* main \(main\): Status unavailable \(Could not query WSL distribution Ubuntu: orca: not found\)/m)
  assert.match(report, /^local-app \(main\): Passed, no changes$/m)
  await worker.deactivate()
})

test('hookah.setup installs missing project hooks inside WSL for a bridged worktree', async () => {
  const { worker, calls } = await mountRepoASetup()

  const answer = await worker.request('hookah.setup', { workspaceId: REPO_A_ID })

  assert.equal(answer.ok, true)
  assert.match(answer.message, /claude: wrote its project config/)
  assert.equal(hasOnlyWslCall(calls, SETUP_A_KEY), true)
  await worker.deactivate()
})

test('hookah.setup palette command installs missing project hooks inside WSL for bridged focus', async () => {
  const { worker, calls } = await mountRepoASetup()

  const message = String(await worker.command('hookah.setup'))

  assert.match(message, /claude: wrote its project config in main/)
  assert.equal(hasOnlyWslCall(calls, SETUP_A_KEY), true)
  await worker.deactivate()
})

test('agent.launch.before in auto mode never runs setup or WSL commands on a bridged WSL workspace', async () => {
  const { worker, calls } = await mountRepoASetup({ setup: 'auto' })
  const event = { agent: 'claude', workspaceId: REPO_A_ID, workspaceKind: 'worktree' as const, command: 'claude', env: {} }

  const decision = await worker.hooks.fire('agent.launch.before', event)

  assert.deepEqual(decision, { kind: 'continue', event })
  assert.deepEqual(calls, [])
  await worker.deactivate()
})

test('hookah.inspect reads a bridged WSL sibling inside WSL', async () => {
  const detectOut = `project: ${REPO_A_FIX}\necosystem: python\ncache: hit\ntools:\n  lint ruff: ruff check\n`
  const table = wslWorktreeTable('Ubuntu', [{ path: REPO_A_MAIN }, { path: REPO_A_FIX, standing: 'pass', changedDebt: 6, overallDebt: 17, detectOut }])
  const { worker, calls } = await mountWslWorker({ table, wslDistro: 'Ubuntu', readContext: workspaceCtx(REPO_A_ID) })
  calls.length = 0

  const answer = await worker.request('hookah.inspect', { workspaceId: REPO_A_FIX_ID })

  assert.deepEqual([answer.error, answer.worktree?.workspaceId, answer.worktree?.hostLabel, nativeEvidence(answer.worktree?.slop.overall).summary.structuralExcess, answer.worktree?.projects[0]?.toolchain?.ecosystem],
    [null, REPO_A_FIX_ID, 'WSL: Ubuntu', 17, 'python'])
  assert.notEqual(calls.length, 0)
  assert.equal(calls.every((call) => call.startsWith('wsl.exe ')), true)
  await worker.deactivate()
})
