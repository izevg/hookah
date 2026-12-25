// Unit and worker integration tests for the opt-in WSL paired-server bridge.
import { assert, mockHost, mountWorker, test } from 'orca/testing'
import type { Exec, ExecResult } from '../src/hookah'
import * as main from '../src/worker'
import {
  listWslWorktrees, matchWslWorktree, normalizePosixRoot, parseServerWorktrees,
  parseWslMapping, resolveWslDistro, verifyRootMatch, wslCandidates, wslExec,
  type ServerWorktree
} from '../src/wsl/bridge'

type WslContext = { workspaceId: string; branch: string; displayName: string; terminals: { id: string; title?: string }[] }
type WorktreeStub = {
  path: string; reportedRoot?: string; standing?: 'pass' | 'fail'; problems?: number; lines?: string[]
  changedIndex?: number; overallIndex?: number; setupDetect?: string; detectOut?: string; extra?: [string, ExecResult][]
}

const SH_WRAPPER = 'PATH="$HOME/.local/bin:$PATH"; exec "$@"'
const tick = () => new Promise((resolve) => setTimeout(resolve, 20))
const OK = (stdout: string): ExecResult => ({ code: 0, stdout, stderr: '', failed: null })
const wslCtx = (workspaceId: string, branch = 'main', displayName = branch): WslContext => ({ workspaceId, branch, displayName, terminals: [] })
const serverJson = (worktrees: Record<string, unknown>[]) => JSON.stringify({ ok: true, result: { worktrees } })

const LOCAL_WORKTREE = {
  id: 'local-1', kind: 'worktree', name: 'local-app', projectId: 'loc', path: '/local/app', branch: 'dev', hostId: 'local'
}
const ENOENT: ExecResult = { code: null, stdout: '', stderr: '', failed: 'spawn hookah ENOENT' }

function serverRow(name: string, extra: Record<string, unknown> = {}, repo = 'r', path = `/w/${name}`, branch = 'main') {
  return { id: `${repo}::${path}`, repoId: repo, displayName: name, branch, path, ...extra }
}

const SERVER_WORKTREES_JSON = serverJson([
  serverRow('main', { hostId: 'local' }, 'repo-a', '/home/dev/work/repo-a/main', 'refs/heads/main'),
  serverRow('fix', { hostId: 'local' }, 'repo-a', '/home/dev/work/repo-a/fix', 'refs/heads/fix'),
  serverRow('main', { hostId: 'local' }, 'repo-b', '/home/dev/work/repo-b/main', 'refs/heads/main')
])

function statusJson(root: string, standing: 'pass' | 'fail', problems: number, lines: string[]): string {
  return JSON.stringify({
    v: 1, root, overall: standing,
    projects: [{ root, status: { phase: 'stop', standing, problems, detail: null, at_ms: 42, lines } }]
  })
}

function slopJson(root: string, index: number): string {
  return JSON.stringify({
    v: 1, root, index, partial: false, scoring_version: '1', dimensions: [],
    files: [{ path: 'src/lib.rs', score: index, sloc: 20, max_cc: 3, findings: 0, is_test: false }], findings: []
  })
}

function keyedExec(table: Map<string, ExecResult>, calls: string[]): Exec {
  return async (file, args, options) => {
    const key = [file, ...args].join(' ')
    calls.push(`${key} [cwd=${options.cwd}]`)
    return table.get(key) ?? { code: 2, stdout: '', stderr: `unmatched command: ${key}`, failed: null }
  }
}

function wslListArgv(distro: string, ...command: string[]): string {
  return ['wsl.exe', '-d', distro, '--exec', 'sh', '-lc', SH_WRAPPER, '_', ...command].join(' ')
}

function wslCdArgv(distro: string, cwd: string, ...command: string[]): string {
  return ['wsl.exe', '-d', distro, '--cd', cwd, '--exec', 'sh', '-lc', SH_WRAPPER, '_', ...command].join(' ')
}

function worktreeCommands(distro: string, {
  path, reportedRoot = path, standing = 'pass', problems = 0, lines = [], changedIndex = 0, overallIndex = 0,
  setupDetect = '', detectOut = `project: ${reportedRoot}\necosystem: rust\ncache: hit\ntools: none detected\n`, extra = []
}: WorktreeStub): [string, ExecResult][] {
  return [
    [wslCdArgv(distro, path, 'hookah', 'status', '--json', '--root', path), OK(statusJson(reportedRoot, standing, problems, lines))],
    [wslCdArgv(distro, path, 'hookah', 'slop', '--changed', '--json', '--root', path), OK(slopJson(reportedRoot, changedIndex))],
    [wslCdArgv(distro, path, 'hookah', 'slop', '--json', '--root', path), OK(slopJson(reportedRoot, overallIndex))],
    [wslCdArgv(distro, path, 'hookah', 'setup', '--detect'), OK(setupDetect)],
    [wslCdArgv(distro, path, 'hookah', 'detect', path), OK(detectOut)],
    ...extra
  ]
}

function wslWorktreeTable(distro: string, stubs: WorktreeStub[], listJson = SERVER_WORKTREES_JSON): Map<string, ExecResult> {
  return new Map<string, ExecResult>([
    [wslListArgv(distro, 'orca', 'worktree', 'list', '--json'), OK(listJson)],
    [wslCdArgv(distro, '/', 'hookah', '--version'), OK('hookah 0.7.2\n')],
    ...stubs.flatMap((stub) => worktreeCommands(distro, stub))
  ])
}

async function mountWslWorker(options: {
  table: Map<string, ExecResult>; wslDistro: string; readContext: WslContext | (() => WslContext); workspaces?: unknown[]
}) {
  const calls: string[] = []
  main.runner.exec = keyedExec(options.table, calls)
  const host = mockHost({
    settings: { wslDistro: options.wslDistro },
    results: {
      'workspace.list': { workspaces: options.workspaces ?? [], truncated: false },
      'workspace.readContext': options.readContext,
      'statusBar.update': { ok: true },
      'notifications.show': { delivered: true }
    }
  })
  const worker = await mountWorker(main, { host })
  await tick()
  return { worker, host, calls }
}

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
    { id: 'repo-a::/home/dev/work/repo-a/main', projectId: 'repo-a', name: 'main', branch: 'main', path: '/home/dev/work/repo-a/main' },
    { id: 'repo-a::/home/dev/work/repo-a/fix', projectId: 'repo-a', name: 'fix', branch: 'fix', path: '/home/dev/work/repo-a/fix' },
    { id: 'repo-b::/home/dev/work/repo-b/main', projectId: 'repo-b', name: 'main', branch: 'main', path: '/home/dev/work/repo-b/main' }
  ])
})

test('parseServerWorktrees accepts rows with hostId local', () => {
  const json = serverJson([serverRow('a', { hostId: 'local' })])

  const entries = parseServerWorktrees(json)

  assert.deepEqual(entries.map((entry) => entry.id), ['r::/w/a'])
})

test('parseServerWorktrees filters out rows with non-local hostId', () => {
  const json = serverJson([
    serverRow('local', { hostId: 'local' }),
    serverRow('ssh', { hostId: 'ssh:box' }),
    serverRow('rt', { hostId: 'runtime:other' })
  ])

  const entries = parseServerWorktrees(json)

  assert.deepEqual(entries.map((entry) => entry.id), ['r::/w/local'])
})

test('parseServerWorktrees filters out rows with non-local host or remote flag', () => {
  const json = serverJson([
    serverRow('local', { host: 'local' }),
    serverRow('host', { host: 'ssh:box' }),
    serverRow('r1', { isRemote: true }),
    serverRow('r2', { remote: true })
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

test('listWslWorktrees invokes wsl.exe with --exec argv array and parses entries', async () => {
  const calls: string[] = []
  const listKey = wslListArgv('Ubuntu', 'orca', 'worktree', 'list', '--json')
  const exec = keyedExec(new Map([[listKey, OK(SERVER_WORKTREES_JSON)]]), calls)

  const entries = await listWslWorktrees(exec, 'Ubuntu')

  assert.equal(entries.length, 3)
  assert.deepEqual(calls, [`${listKey} [cwd=.]`])
})

test('wslExec forwards cwd and arguments to wsl.exe via --exec without shell interpolation', async () => {
  const recorded: { file: string; args: string[]; cwd: string; timeoutMs: number }[] = []
  const baseExec: Exec = async (file, args, options) => {
    recorded.push({ file, args, cwd: options.cwd, timeoutMs: options.timeoutMs })
    return OK('ok\n')
  }
  const exec = wslExec(baseExec, 'Ubuntu')

  await exec('hookah', ['status', '--json', '--root', '/home/dev/my repo'], { cwd: '/home/dev/my repo', timeoutMs: 9000 })

  assert.deepEqual(recorded, [{
    file: 'wsl.exe',
    args: ['-d', 'Ubuntu', '--cd', '/home/dev/my repo', '--exec', 'sh', '-lc', SH_WRAPPER, '_', 'hookah', 'status', '--json', '--root', '/home/dev/my repo'],
    cwd: '.', timeoutMs: 9000
  }])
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
  const repoAMain = '/home/dev/work/repo-a/main'
  const table = wslWorktreeTable('Ubuntu', [
    {
      path: repoAMain, standing: 'fail', problems: 1, lines: ['src/lib.rs:5: fail'], changedIndex: 12, overallIndex: 28,
      setupDetect: 'claude: installed (binary /usr/bin/claude); project: configured; user: not configured\n',
      detectOut: `project: ${repoAMain}\necosystem: rust\ncache: hit\ntools:\n  lint clippy: cargo clippy\n`
    },
    { path: '/home/dev/work/repo-a/fix', standing: 'pass', changedIndex: 4 }
  ])
  const { worker } = await mountWslWorker({ table, wslDistro: 'Ubuntu', readContext: wslCtx('repo-a::/home/dev/work/repo-a/main') })

  const answer = await worker.request('hookah.list')

  assert.equal(answer.error, null)
  assert.equal(answer.unsupportedWorkspace, null)
  assert.equal(answer.focusedWorkspaceId, 'repo-a::/home/dev/work/repo-a/main')
  assert.equal(answer.projectId, 'repo-a')
  assert.deepEqual(answer.worktrees.map((w) => [w.workspaceId, w.hostLabel, w.overall, w.problems, w.slop.changed?.index]), [
    ['repo-a::/home/dev/work/repo-a/main', 'WSL: Ubuntu', 'fail', 1, 12],
    ['repo-a::/home/dev/work/repo-a/fix', 'WSL: Ubuntu', 'pass', 0, 4]
  ])
  assert.equal(answer.worktrees[0].slop.overall?.index, 28)
  await worker.deactivate()
})

test('switching workspace.changed between two same-name WSL repos emits focusChanged and returns target repo', async () => {
  const ctxA = wslCtx('repo-a::/home/dev/work/repo-a/main')
  const ctxB = wslCtx('repo-b::/home/dev/work/repo-b/main')
  let currentContext = ctxA
  const table = wslWorktreeTable('Ubuntu', [
    { path: '/home/dev/work/repo-a/main', standing: 'fail', problems: 1, lines: ['a.rs:1: fail'], changedIndex: 12, overallIndex: 28 },
    { path: '/home/dev/work/repo-a/fix', standing: 'pass', changedIndex: 4 },
    { path: '/home/dev/work/repo-b/main', standing: 'pass', changedIndex: 3, overallIndex: 9 }
  ])
  const { worker } = await mountWslWorker({ table, wslDistro: 'Ubuntu', readContext: () => currentContext })
  await worker.emit('workspace.changed', { context: ctxA })
  await tick()
  const postsBefore = worker.posts.length

  currentContext = ctxB
  await worker.emit('workspace.changed', { context: ctxB })
  const answer = await worker.request('hookah.list')

  assert.deepEqual(
    worker.posts.slice(postsBefore).map(({ event, payload }) => ({ event, payload })),
    [{ event: 'hookah.changed', payload: { workspaceId: null, focusChanged: true } }]
  )
  assert.equal(answer.focusedWorkspaceId, 'repo-b::/home/dev/work/repo-b/main')
  assert.equal(answer.projectId, 'repo-b')
  assert.deepEqual(answer.worktrees.map((w) => [w.workspaceId, w.overall, w.slop.overall?.index]), [
    ['repo-b::/home/dev/work/repo-b/main', 'pass', 9]
  ])
  await worker.deactivate()
})

test('host-specific hostId=Distro mapping routes commands to the mapped WSL distribution', async () => {
  const debPath = '/home/dev/work/deb/main'
  const debId = `repo-deb::${debPath}`
  const debJson = serverJson([{ id: debId, repoId: 'repo-deb', displayName: 'main', branch: 'main', path: debPath, hostId: 'local' }])
  const table = wslWorktreeTable('Debian', [{ path: debPath, standing: 'pass', changedIndex: 2, overallIndex: 6 }], debJson)
  const { worker, calls } = await mountWslWorker({
    table, wslDistro: 'Ubuntu, runtime:deb=Debian',
    workspaces: [{ id: debId, kind: 'worktree', name: 'main', projectId: 'repo-deb', path: debPath, branch: 'main', hostId: 'runtime:deb' }],
    readContext: wslCtx(debId)
  })

  const answer = await worker.request('hookah.list')

  assert.equal(answer.error, null)
  assert.equal(answer.focusedWorkspaceId, debId)
  assert.equal(answer.worktrees[0].hostLabel, 'WSL: Debian')
  assert.equal(calls.some((call) => call.includes('-d Debian --exec')), true)
  assert.equal(calls.some((call) => call.includes('-d Ubuntu')), false)
  await worker.deactivate()
})

test('WSL bridge rejects status and slop JSON whose root does not match the verified worktree', async () => {
  const table = wslWorktreeTable('Ubuntu', [{
    path: '/home/dev/work/repo-b/main', reportedRoot: '/home/dev/work/repo-a/main',
    standing: 'fail', problems: 9, lines: ['wrong.rs:1: bad'], changedIndex: 77, overallIndex: 88
  }])
  const { worker } = await mountWslWorker({ table, wslDistro: 'Ubuntu', readContext: wslCtx('repo-b::/home/dev/work/repo-b/main') })

  const answer = await worker.request('hookah.list')

  assert.equal(answer.error, null)
  assert.match(answer.worktrees[0].statusError ?? '', /root mismatch/)
  assert.equal(answer.worktrees[0].overall, null)
  assert.deepEqual(answer.worktrees[0].slop, { overall: null, changed: null })
  assert.equal(answer.worktrees[0].projects[0].toolchain, null)
  await worker.deactivate()
})

test('WSL bridge runs hookah check --changed inside WSL for the verified worktree', async () => {
  const repoBMain = '/home/dev/work/repo-b/main'
  const checkKey = wslCdArgv('Ubuntu', repoBMain, 'hookah', 'check', '--changed', '--root', repoBMain)
  const table = wslWorktreeTable('Ubuntu', [{ path: repoBMain, extra: [[checkKey, OK('PASS .\n')]] }])
  const { worker, calls } = await mountWslWorker({ table, wslDistro: 'Ubuntu', readContext: wslCtx('repo-b::/home/dev/work/repo-b/main') })

  const started = await worker.request('hookah.check', { workspaceId: 'repo-b::/home/dev/work/repo-b/main' })
  await tick()

  assert.deepEqual(started, { started: true, error: null })
  assert.equal(calls.includes(`${checkKey} [cwd=.]`), true)
  await worker.deactivate()
})

test('WSL bridge reports unsupportedWorkspace when the focused ID is absent from the configured distro', async () => {
  const table = new Map([[wslListArgv('Ubuntu', 'orca', 'worktree', 'list', '--json'), OK(SERVER_WORKTREES_JSON)]])
  const { worker, host } = await mountWslWorker({ table, wslDistro: 'Ubuntu', readContext: wslCtx('repo-c::/home/dev/work/repo-c/main') })

  const answer = await worker.request('hookah.list')
  const lastBar = (host.callsOf('statusBar.update') as { text?: string; tooltip?: string }[]).at(-1)

  assert.equal(answer.focusedWorkspaceId, null)
  assert.equal(answer.unsupportedWorkspace?.workspaceId, 'repo-c::/home/dev/work/repo-c/main')
  assert.match(answer.unsupportedWorkspace?.reason ?? '', /not found in WSL distribution Ubuntu/)
  assert.equal(lastBar?.text, 'hookah: remote')
  await worker.deactivate()
})

test('hookah.status reports both passing WSL focus and unavailable local worktree on local ENOENT', async () => {
  const table = wslWorktreeTable('Ubuntu', [{ path: '/home/dev/work/repo-b/main', standing: 'pass', changedIndex: 3 }])
  table.set('hookah --version', ENOENT)
  const { worker } = await mountWslWorker({
    table, wslDistro: 'Ubuntu', workspaces: [LOCAL_WORKTREE], readContext: wslCtx('repo-b::/home/dev/work/repo-b/main')
  })

  const report = String(await worker.command('hookah.status'))

  assert.match(report, /^\* main \(main\): Passed, diff 1f, slop 3\/100/m)
  assert.match(report, /^local-app \(dev\): Status unavailable \(cannot run `hookah`/m)
  await worker.deactivate()
})

test('hookah.status reports both unavailable WSL focus and passing local worktree on WSL ENOENT', async () => {
  const table = new Map<string, ExecResult>([
    [wslListArgv('Ubuntu', 'orca', 'worktree', 'list', '--json'), OK(SERVER_WORKTREES_JSON)],
    [wslCdArgv('Ubuntu', '/', 'hookah', '--version'), ENOENT],
    ['hookah --version', OK('hookah 0.7.2\n')],
    ['hookah status --json --root /local/app', OK(statusJson('/local/app', 'pass', 0, []))],
    ['hookah slop --changed --json --root /local/app', OK(slopJson('/local/app', 5))]
  ])
  const { worker } = await mountWslWorker({
    table, wslDistro: 'Ubuntu', workspaces: [LOCAL_WORKTREE], readContext: wslCtx('repo-b::/home/dev/work/repo-b/main')
  })

  const report = String(await worker.command('hookah.status'))

  assert.match(report, /^\* main \(main\): Status unavailable \(cannot run `hookah` in WSL distribution Ubuntu/m)
  assert.match(report, /^local-app \(dev\): Passed, diff 1f, slop 5\/100/m)
  await worker.deactivate()
})
