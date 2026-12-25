// Unit and worker integration tests for the opt-in WSL paired-server bridge.
import { assert, mockHost, mountWorker, test } from 'orca/testing'
import type { Exec, ExecResult } from '../src/hookah'
import * as main from '../src/worker'
import {
  listWslWorktrees,
  matchWslWorktree,
  normalizePosixRoot,
  parseServerWorktrees,
  parseWslMapping,
  resolveWslDistro,
  verifyRootMatch,
  wslCandidates,
  wslExec,
  type ServerWorktree
} from '../src/wsl/bridge'

const tick = () => new Promise((resolve) => setTimeout(resolve, 20))

const OK = (stdout: string): ExecResult => ({ code: 0, stdout, stderr: '', failed: null })

const SERVER_WORKTREES_JSON = JSON.stringify({
  ok: true,
  result: {
    worktrees: [
      {
        id: 'repo-a::/home/dev/work/repo-a/main',
        repoId: 'repo-a',
        displayName: 'main',
        branch: 'refs/heads/main',
        path: '/home/dev/work/repo-a/main'
      },
      {
        id: 'repo-a::/home/dev/work/repo-a/fix',
        repoId: 'repo-a',
        displayName: 'fix',
        branch: 'refs/heads/fix',
        path: '/home/dev/work/repo-a/fix'
      },
      {
        id: 'repo-b::/home/dev/work/repo-b/main',
        repoId: 'repo-b',
        displayName: 'main',
        branch: 'refs/heads/main',
        path: '/home/dev/work/repo-b/main'
      }
    ]
  }
})

function statusJson(root: string, standing: 'pass' | 'fail', problems: number, lines: string[]): string {
  return JSON.stringify({
    v: 1,
    root,
    overall: standing,
    projects: [{ root, status: { phase: 'stop', standing, problems, detail: null, at_ms: 42, lines } }]
  })
}

function slopJson(root: string, index: number): string {
  return JSON.stringify({
    v: 1,
    root,
    index,
    partial: false,
    scoring_version: '1',
    dimensions: [],
    files: [{ path: 'src/lib.rs', score: index, sloc: 20, max_cc: 3, findings: 0, is_test: false }],
    findings: []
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
  return ['wsl.exe', '-d', distro, '--', 'sh', '-lc', 'PATH="$HOME/.local/bin:$PATH"; exec "$@"', '_', ...command].join(' ')
}

function wslCdArgv(distro: string, cwd: string, ...command: string[]): string {
  return ['wsl.exe', '-d', distro, '--cd', cwd, '--', 'sh', '-lc', 'PATH="$HOME/.local/bin:$PATH"; exec "$@"', '_', ...command].join(' ')
}

// ---- parseWslMapping & resolveWslDistro ----------------------------------------------------

test('parseWslMapping parses a single bare distribution name', () => {
  const raw = '  Ubuntu-24.04  '

  const parsed = parseWslMapping(raw)

  assert.deepEqual(parsed, { defaultDistro: 'Ubuntu-24.04', byHost: {}, error: null })
})

test('parseWslMapping parses explicit hostId=Distro pairs', () => {
  const raw = 'runtime:abc=Ubuntu, wsl:debian=Debian'

  const parsed = parseWslMapping(raw)

  assert.deepEqual(parsed, {
    defaultDistro: null,
    byHost: { 'runtime:abc': 'Ubuntu', 'wsl:debian': 'Debian' },
    error: null
  })
})

test('parseWslMapping rejects a distribution name with a leading hyphen', () => {
  const raw = '-Ubuntu'

  const parsed = parseWslMapping(raw)

  assert.equal(parsed.defaultDistro, null)
  assert.match(parsed.error ?? '', /Invalid WSL distribution name/)
})

test('parseWslMapping rejects shell metacharacters in distribution names', () => {
  const raw = 'runtime:abc=Ubuntu$(whoami)'

  const parsed = parseWslMapping(raw)

  assert.deepEqual(parsed.byHost, {})
  assert.match(parsed.error ?? '', /Invalid WSL distribution name/)
})

test('parseWslMapping rejects whitespace inside a distribution name', () => {
  const raw = 'Ubuntu 24'

  const parsed = parseWslMapping(raw)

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

// ---- normalizePosixRoot & verifyRootMatch --------------------------------------------------

test('normalizePosixRoot strips trailing slashes while preserving root slash', () => {
  const normalized = [normalizePosixRoot('/home/dev/repo///'), normalizePosixRoot('///')]

  assert.deepEqual(normalized, ['/home/dev/repo', '/'])
})

test('verifyRootMatch accepts equivalent normalized roots and rejects mismatched roots', () => {
  const same = verifyRootMatch('/home/dev/repo', '/home/dev/repo/')
  const different = verifyRootMatch('/home/dev/repo-a', '/home/dev/repo-b')
  const missing = verifyRootMatch('/home/dev/repo', null)

  assert.deepEqual([same, different, missing], [true, false, false])
})

// ---- parseServerWorktrees & matchWslWorktree -----------------------------------------------

test('parseServerWorktrees normalizes wrapped orca worktree list JSON', () => {
  const entries = parseServerWorktrees(SERVER_WORKTREES_JSON)

  assert.deepEqual(entries, [
    {
      id: 'repo-a::/home/dev/work/repo-a/main',
      projectId: 'repo-a',
      name: 'main',
      branch: 'main',
      path: '/home/dev/work/repo-a/main'
    },
    {
      id: 'repo-a::/home/dev/work/repo-a/fix',
      projectId: 'repo-a',
      name: 'fix',
      branch: 'fix',
      path: '/home/dev/work/repo-a/fix'
    },
    {
      id: 'repo-b::/home/dev/work/repo-b/main',
      projectId: 'repo-b',
      name: 'main',
      branch: 'main',
      path: '/home/dev/work/repo-b/main'
    }
  ])
})

test('matchWslWorktree matches strictly by exact ID and isolates same-name repos', () => {
  const entries: ServerWorktree[] = parseServerWorktrees(SERVER_WORKTREES_JSON)

  const match = matchWslWorktree(entries, 'repo-b::/home/dev/work/repo-b/main')

  assert.deepEqual(match, {
    focus: entries[2],
    siblings: []
  })
})

test('matchWslWorktree preserves same-repo siblings and never matches by branch or name', () => {
  const entries: ServerWorktree[] = parseServerWorktrees(SERVER_WORKTREES_JSON)

  const matched = matchWslWorktree(entries, 'repo-a::/home/dev/work/repo-a/main')
  const byNameOnly = matchWslWorktree(entries, 'main')

  assert.deepEqual(matched, { focus: entries[0], siblings: [entries[1]] })
  assert.equal(byNameOnly, null)
})

// ---- listWslWorktrees, wslExec, wslCandidates ----------------------------------------------

test('listWslWorktrees invokes wsl.exe with argv array and parses entries', async () => {
  const calls: string[] = []
  const listKey = wslListArgv('Ubuntu', 'orca', 'worktree', 'list', '--json')
  const table = new Map<string, ExecResult>([[listKey, OK(SERVER_WORKTREES_JSON)]])
  const exec = keyedExec(table, calls)

  const entries = await listWslWorktrees(exec, 'Ubuntu')

  assert.equal(entries.length, 3)
  assert.deepEqual(calls, [`${listKey} [cwd=.]`])
})

test('wslExec forwards cwd and arguments to wsl.exe without shell interpolation', async () => {
  const recorded: { file: string; args: string[]; cwd: string; timeoutMs: number }[] = []
  const baseExec: Exec = async (file, args, options) => {
    recorded.push({ file, args, cwd: options.cwd, timeoutMs: options.timeoutMs })
    return OK('ok\n')
  }
  const exec = wslExec(baseExec, 'Ubuntu')

  await exec('hookah', ['status', '--json', '--root', '/home/dev/my repo'], {
    cwd: '/home/dev/my repo',
    timeoutMs: 9000
  })

  assert.deepEqual(recorded, [{
    file: 'wsl.exe',
    args: [
      '-d', 'Ubuntu', '--cd', '/home/dev/my repo', '--', 'sh', '-lc',
      'PATH="$HOME/.local/bin:$PATH"; exec "$@"', '_',
      'hookah', 'status', '--json', '--root', '/home/dev/my repo'
    ],
    cwd: '.',
    timeoutMs: 9000
  }])
})

test('wslCandidates ignores Windows executable paths and preserves explicit Linux paths', () => {
  const results = [
    wslCandidates('hookah'),
    wslCandidates('C:\\Users\\dev\\AppData\\Local\\hookah\\bin\\hookah.exe'),
    wslCandidates('/opt/bin/hookah')
  ]

  assert.deepEqual(results, [['hookah'], ['hookah'], ['/opt/bin/hookah', 'hookah']])
})

// ---- Worker integration with WSL paired server ---------------------------------------------

test('configured wslDistro resolves a server workspace absent from Desktop workspace.list', async () => {
  const calls: string[] = []
  const repoAMain = '/home/dev/work/repo-a/main'
  const repoAFix = '/home/dev/work/repo-a/fix'
  const table = new Map<string, ExecResult>([
    [wslListArgv('Ubuntu', 'orca', 'worktree', 'list', '--json'), OK(SERVER_WORKTREES_JSON)],
    [wslCdArgv('Ubuntu', '/', 'hookah', '--version'), OK('hookah 0.7.2\n')],
    [wslCdArgv('Ubuntu', repoAMain, 'hookah', 'status', '--json', '--root', repoAMain), OK(statusJson(repoAMain, 'fail', 1, ['src/lib.rs:5: fail']))],
    [wslCdArgv('Ubuntu', repoAMain, 'hookah', 'slop', '--changed', '--json', '--root', repoAMain), OK(slopJson(repoAMain, 12))],
    [wslCdArgv('Ubuntu', repoAMain, 'hookah', 'slop', '--json', '--root', repoAMain), OK(slopJson(repoAMain, 28))],
    [wslCdArgv('Ubuntu', repoAMain, 'hookah', 'setup', '--detect'), OK('claude: installed (binary /usr/bin/claude); project: configured; user: not configured\n')],
    [wslCdArgv('Ubuntu', repoAMain, 'hookah', 'detect', repoAMain), OK(`project: ${repoAMain}\necosystem: rust\ncache: hit\ntools:\n  lint clippy: cargo clippy\n`)],
    [wslCdArgv('Ubuntu', repoAFix, 'hookah', 'status', '--json', '--root', repoAFix), OK(statusJson(repoAFix, 'pass', 0, []))],
    [wslCdArgv('Ubuntu', repoAFix, 'hookah', 'slop', '--changed', '--json', '--root', repoAFix), OK(slopJson(repoAFix, 4))]
  ])
  main.runner.exec = keyedExec(table, calls)
  const host = mockHost({
    settings: { wslDistro: 'Ubuntu' },
    results: {
      'workspace.list': { workspaces: [], truncated: false },
      'workspace.readContext': {
        workspaceId: 'repo-a::/home/dev/work/repo-a/main',
        branch: 'main',
        displayName: 'main',
        terminals: []
      },
      'statusBar.update': { ok: true },
      'notifications.show': { delivered: true }
    }
  })
  const worker = await mountWorker(main, { host })
  await tick()

  const answer = await worker.request('hookah.list')

  assert.equal(answer.error, null)
  assert.equal(answer.unsupportedWorkspace, null)
  assert.equal(answer.focusedWorkspaceId, 'repo-a::/home/dev/work/repo-a/main')
  assert.equal(answer.projectId, 'repo-a')
  assert.deepEqual(
    answer.worktrees.map((w) => [w.workspaceId, w.hostLabel, w.overall, w.problems, w.slop.changed?.index]),
    [
      ['repo-a::/home/dev/work/repo-a/main', 'WSL: Ubuntu', 'fail', 1, 12],
      ['repo-a::/home/dev/work/repo-a/fix', 'WSL: Ubuntu', 'pass', 0, 4]
    ]
  )
  assert.equal(answer.worktrees[0].slop.overall?.index, 28)
  await worker.deactivate()
})

test('switching workspace.changed between two WSL repos with identical names never cross-matches', async () => {
  const calls: string[] = []
  const repoBMain = '/home/dev/work/repo-b/main'
  const table = new Map<string, ExecResult>([
    [wslListArgv('Ubuntu', 'orca', 'worktree', 'list', '--json'), OK(SERVER_WORKTREES_JSON)],
    [wslCdArgv('Ubuntu', '/', 'hookah', '--version'), OK('hookah 0.7.2\n')],
    [wslCdArgv('Ubuntu', repoBMain, 'hookah', 'status', '--json', '--root', repoBMain), OK(statusJson(repoBMain, 'pass', 0, []))],
    [wslCdArgv('Ubuntu', repoBMain, 'hookah', 'slop', '--changed', '--json', '--root', repoBMain), OK(slopJson(repoBMain, 3))],
    [wslCdArgv('Ubuntu', repoBMain, 'hookah', 'slop', '--json', '--root', repoBMain), OK(slopJson(repoBMain, 9))],
    [wslCdArgv('Ubuntu', repoBMain, 'hookah', 'setup', '--detect'), OK('')],
    [wslCdArgv('Ubuntu', repoBMain, 'hookah', 'detect', repoBMain), OK(`project: ${repoBMain}\necosystem: node\ncache: hit\ntools: none detected\n`)]
  ])
  main.runner.exec = keyedExec(table, calls)
  const currentContext = {
    workspaceId: 'repo-b::/home/dev/work/repo-b/main',
    branch: 'main',
    displayName: 'main',
    terminals: []
  }
  const host = mockHost({
    settings: { wslDistro: 'Ubuntu' },
    results: {
      'workspace.list': { workspaces: [], truncated: false },
      'workspace.readContext': () => currentContext,
      'statusBar.update': { ok: true },
      'notifications.show': { delivered: true }
    }
  })
  const worker = await mountWorker(main, { host })
  await tick()

  await worker.emit('workspace.changed', { context: currentContext })
  const answer = await worker.request('hookah.list')

  assert.equal(answer.focusedWorkspaceId, 'repo-b::/home/dev/work/repo-b/main')
  assert.equal(answer.projectId, 'repo-b')
  assert.deepEqual(answer.worktrees.map((w) => [w.workspaceId, w.overall, w.slop.overall?.index]), [
    ['repo-b::/home/dev/work/repo-b/main', 'pass', 9]
  ])
  await worker.deactivate()
})

test('WSL bridge rejects status and slop JSON whose root does not match the verified worktree', async () => {
  const calls: string[] = []
  const repoBMain = '/home/dev/work/repo-b/main'
  const wrongRoot = '/home/dev/work/repo-a/main'
  const table = new Map<string, ExecResult>([
    [wslListArgv('Ubuntu', 'orca', 'worktree', 'list', '--json'), OK(SERVER_WORKTREES_JSON)],
    [wslCdArgv('Ubuntu', '/', 'hookah', '--version'), OK('hookah 0.7.2\n')],
    [wslCdArgv('Ubuntu', repoBMain, 'hookah', 'status', '--json', '--root', repoBMain), OK(statusJson(wrongRoot, 'fail', 9, ['wrong.rs:1: bad']))],
    [wslCdArgv('Ubuntu', repoBMain, 'hookah', 'slop', '--changed', '--json', '--root', repoBMain), OK(slopJson(wrongRoot, 77))],
    [wslCdArgv('Ubuntu', repoBMain, 'hookah', 'slop', '--json', '--root', repoBMain), OK(slopJson(wrongRoot, 88))],
    [wslCdArgv('Ubuntu', repoBMain, 'hookah', 'setup', '--detect'), OK('')],
    [wslCdArgv('Ubuntu', repoBMain, 'hookah', 'detect', repoBMain), OK(`project: ${wrongRoot}\necosystem: rust\ncache: hit\ntools: none detected\n`)]
  ])
  main.runner.exec = keyedExec(table, calls)
  const host = mockHost({
    settings: { wslDistro: 'Ubuntu' },
    results: {
      'workspace.list': { workspaces: [], truncated: false },
      'workspace.readContext': {
        workspaceId: 'repo-b::/home/dev/work/repo-b/main',
        branch: 'main',
        displayName: 'main',
        terminals: []
      },
      'statusBar.update': { ok: true },
      'notifications.show': { delivered: true }
    }
  })
  const worker = await mountWorker(main, { host })
  await tick()

  const answer = await worker.request('hookah.list')

  assert.equal(answer.error, null)
  assert.match(answer.worktrees[0].statusError ?? '', /root mismatch/)
  assert.equal(answer.worktrees[0].overall, null)
  assert.deepEqual(answer.worktrees[0].slop, { overall: null, changed: null })
  assert.equal(answer.worktrees[0].projects[0].toolchain, null)
  await worker.deactivate()
})

test('WSL bridge runs hookah check --changed inside WSL for the verified worktree', async () => {
  const calls: string[] = []
  const repoBMain = '/home/dev/work/repo-b/main'
  const checkKey = wslCdArgv('Ubuntu', repoBMain, 'hookah', 'check', '--changed', '--root', repoBMain)
  const table = new Map<string, ExecResult>([
    [wslListArgv('Ubuntu', 'orca', 'worktree', 'list', '--json'), OK(SERVER_WORKTREES_JSON)],
    [wslCdArgv('Ubuntu', '/', 'hookah', '--version'), OK('hookah 0.7.2\n')],
    [wslCdArgv('Ubuntu', repoBMain, 'hookah', 'status', '--json', '--root', repoBMain), OK(statusJson(repoBMain, 'pass', 0, []))],
    [wslCdArgv('Ubuntu', repoBMain, 'hookah', 'slop', '--changed', '--json', '--root', repoBMain), OK(slopJson(repoBMain, 0))],
    [checkKey, OK('PASS .\n')]
  ])
  main.runner.exec = keyedExec(table, calls)
  const host = mockHost({
    settings: { wslDistro: 'Ubuntu' },
    results: {
      'workspace.list': { workspaces: [], truncated: false },
      'workspace.readContext': {
        workspaceId: 'repo-b::/home/dev/work/repo-b/main',
        branch: 'main',
        displayName: 'main',
        terminals: []
      },
      'statusBar.update': { ok: true },
      'notifications.show': { delivered: true }
    }
  })
  const worker = await mountWorker(main, { host })
  await tick()

  const started = await worker.request('hookah.check', { workspaceId: 'repo-b::/home/dev/work/repo-b/main' })
  await tick()

  assert.deepEqual(started, { started: true, error: null })
  assert.equal(calls.includes(`${checkKey} [cwd=.]`), true)
  await worker.deactivate()
})

test('WSL bridge reports unsupportedWorkspace when the focused ID is absent from the configured distro', async () => {
  const calls: string[] = []
  const table = new Map<string, ExecResult>([
    [wslListArgv('Ubuntu', 'orca', 'worktree', 'list', '--json'), OK(SERVER_WORKTREES_JSON)]
  ])
  main.runner.exec = keyedExec(table, calls)
  const host = mockHost({
    settings: { wslDistro: 'Ubuntu' },
    results: {
      'workspace.list': { workspaces: [], truncated: false },
      'workspace.readContext': {
        workspaceId: 'repo-c::/home/dev/work/repo-c/main',
        branch: 'main',
        displayName: 'main',
        terminals: []
      },
      'statusBar.update': { ok: true },
      'notifications.show': { delivered: true }
    }
  })
  const worker = await mountWorker(main, { host })
  await tick()

  const answer = await worker.request('hookah.list')
  const lastBar = (host.callsOf('statusBar.update') as { text?: string; tooltip?: string }[]).at(-1)

  assert.equal(answer.focusedWorkspaceId, null)
  assert.equal(answer.unsupportedWorkspace?.workspaceId, 'repo-c::/home/dev/work/repo-c/main')
  assert.match(answer.unsupportedWorkspace?.reason ?? '', /not found in WSL distribution Ubuntu/)
  assert.equal(lastBar?.text, 'hookah: remote')
  await worker.deactivate()
})
