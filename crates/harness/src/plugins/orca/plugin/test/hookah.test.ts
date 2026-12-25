// `orca plugin test .` runs this in Node. It covers the code that reads hookah's output and the
// client that runs it; no hookah binary is needed except for the two `exec` checks, which run Node.
import { assert, test } from 'orca/testing'
import {
  candidates,
  exec,
  formatStatusReport,
  formatStatusTooltip,
  harnessFor,
  hookahClient,
  label,
  parseDetect,
  parseSlop,
  parseStatus,
  parseToolchain,
  setupScope,
  summarize,
  toolHealth,
  truncateTooltip,
  type Exec,
  type WorktreeDiffSummary
} from '../src/hookah'

const DETECT = [
  'claude: installed (binary /usr/bin/claude); project: not configured; user: not configured',
  'codex: not found; project: not configured; user: not configured',
  'qoder: installed (config directory found, no binary on PATH); project: configured; user: not configured',
  'kimi: installed (binary /usr/bin/kimi); project: no project config; user: not configured',
  'opencode: installed (binary /usr/bin/opencode); project: not configured; user: configured',
  'next: for each installed harness you use that is not configured, run `hookah setup <name>`.'
].join('\n')

const STATUS = JSON.stringify({
  v: 1,
  root: '/w',
  overall: 'fail',
  projects: [
    {
      root: '/w/a',
      status: { phase: 'stop', standing: 'fail', problems: 2, detail: null, at_ms: 20, lines: ['src/a.rs:1: boom', 'src/a.rs:2: bang'] }
    },
    { root: '/w/b', status: { phase: 'edit', standing: 'pass', problems: 0, detail: null, at_ms: 30, lines: [] } },
    { root: '/w/c', status: null }
  ]
})

const TOOLCHAIN = [
  'project: /w/a b',
  'ecosystem: rust',
  'cache: hit',
  'missing: mutation cargo-mutants: cargo install cargo-mutants',
  'tools:',
  '  format rustfmt: rustfmt --edition 2024 <targets>',
  '  lint clippy: cargo clippy <targets>',
  '  test cargo-test: cargo test <targets>',
  '  typecheck checker: check'
].join('\r\n')

test('reads detected and missing tools from the detect report', () => {
  assert.deepEqual(parseToolchain(TOOLCHAIN), {
    project: '/w/a b', ecosystem: 'rust', cache: 'hit',
    tools: [
      { kind: 'format', name: 'rustfmt' },
      { kind: 'lint', name: 'clippy' },
      { kind: 'test', name: 'cargo-test' },
      { kind: 'typecheck', name: 'checker' }
    ],
    missing: [{ kind: 'mutation', name: 'cargo-mutants', hint: 'cargo install cargo-mutants' }]
  })
  assert.deepEqual(parseToolchain('project: /w\necosystem: rust\ncache: off\ntools: none detected\n')?.tools, [])
  assert.equal(parseToolchain('no project found\n'), null)
})

test('tool health follows the recorded standing and counts only matching visible findings', () => {
  const chain = parseToolchain(TOOLCHAIN)
  const status = parseStatus(STATUS)[0].status!
  const states = (rows: ReturnType<typeof toolHealth>) => rows.map(({ state, count }) => [state, count])
  assert.deepEqual(states(toolHealth(chain, null)), [['idle', 0], ['idle', 0], ['idle', 0], ['idle', 0], ['missing', 0]])
  assert.deepEqual(states(toolHealth(chain, { ...status, standing: 'pass' })), [['ok', 0], ['ok', 0], ['ok', 0], ['ok', 0], ['missing', 0]])
  assert.deepEqual(states(toolHealth(chain, { ...status, standing: 'degraded' })), [['skipped', 0], ['skipped', 0], ['skipped', 0], ['skipped', 0], ['missing', 0]])
  assert.deepEqual(states(toolHealth(chain, {
    ...status, lines: [
      'src/a.rs:2: [typecheck] bad type',
      'src/a.rs:3:12: [typecheck] another bad type',
      'src/a.rs:4: [architecture] forbidden dependency',
      'src/a.rs:5: [mutation] survived',
      'src/a.rs:6: [slop] complexity',
      'src/a.rs:7: lint error [some-rule]',
      'tests/test_a.py:8: test_example failed: assert False',
      '+5 more'
    ]
  })), [['ok', 0], ['fail', 1], ['fail', 1], ['fail', 2], ['missing', 0]])
  assert.equal(toolHealth(chain, null).at(-1)?.hint, 'cargo install cargo-mutants')
  assert.deepEqual(toolHealth(null, status), [])
})

test('tool health recognizes explicitly tagged findings and falls back to test without a linter', () => {
  const toolchain = {
    project: '/w', ecosystem: 'rust', cache: 'off',
    tools: [
      { kind: 'architecture', name: 'layers' }, { kind: 'mutation', name: 'cargo-mutants' },
      { kind: 'slop', name: 'scoring' }, { kind: 'test', name: 'cargo-test' }
    ],
    missing: []
  }
  const rows = toolHealth(toolchain, {
    phase: 'stop', standing: 'fail', problems: 5, detail: null, atMs: 0, lines: [
      'project.toml: [architecture] forbidden dependency',
      'C:/repo/a.rs:6:5: [mutation] survived',
      '[slop] complexity',
      'Cargo.toml: compile error',
      '+1 more'
    ]
  })
  assert.deepEqual(rows.map(({ state, count }) => [state, count]), [['fail', 1], ['fail', 1], ['fail', 1], ['fail', 1]])
})

const SLOP = {
  v: 1, index: 42, partial: true, scoring_version: '1',
  dimensions: [{ dimension: 'duplication', points: 4, normalized: 0.2, degraded: true, summary: 'sample' }],
  files: [2, 9, 13, 3, 4, 29].map((score) => ({ path: `src/${score}.rs`, score, sloc: 34, max_cc: 8, findings: 1 })),
  findings: ['src/a.rs:3: example']
}

test('reads legacy v1 sloppiness with no test marker and keeps the five highest scoring files', () => {
  const result = parseSlop(JSON.stringify(SLOP))
  assert.deepEqual(result, {
    index: 42, partial: true, scoringVersion: '1', dimensions: SLOP.dimensions, findingsCount: 1,
    filesCount: 6, findings: ['src/a.rs:3: example'],
    topFiles: [29, 13, 9, 4, 3].map((score) => ({ path: `src/${score}.rs`, score, sloc: 34, maxCc: 8, findings: 1, isTest: false }))
  })
})

test('sloppiness hotspots prefer production and break score ties by source lines', () => {
  const base = SLOP.files[0]
  const files = [
    { ...base, path: 'short.rs', is_test: false },
    { ...base, path: 'long.rs', sloc: 100, is_test: false },
    { ...base, path: 'test.rs', score: 99, is_test: true }
  ]
  const report = parseSlop(JSON.stringify({ ...SLOP, files }))
  assert.equal(report.filesCount, 3)
  assert.deepEqual(report.topFiles.map((file) => file.path), ['long.rs', 'short.rs'])
  const testsOnly = parseSlop(JSON.stringify({ ...SLOP, files: [files[2]] }))
  assert.equal(testsOnly.topFiles[0].isTest, true)
})

function worktree(name: string, overrides: Partial<WorktreeDiffSummary> = {}): WorktreeDiffSummary {
  return {
    name, branch: 'main', focused: false, sameProject: false, overall: 'pass', problems: 0, statusError: null,
    changedFilesCount: 0, diffSlopIndex: 0, diffFindingsCount: 0, lines: [], ...overrides
  }
}

test('tooltip orders focused, failing and dirty worktrees and summarizes clean worktrees', () => {
  const focus = worktree('hookah', { focused: true, changedFilesCount: 3, diffSlopIndex: 18 })
  const fail = worktree('feat-auth', { overall: 'fail', problems: 2, changedFilesCount: 4, diffSlopIndex: 35 })
  const dirty = worktree('feat-ui', { changedFilesCount: 2, diffSlopIndex: 8 })
  const clean = worktree('main')
  assert.equal(formatStatusTooltip([dirty, clean, fail, focus]),
    '* hookah: ok, diff 3f slop 18\nfeat-auth: 2 prob, diff 4f slop 35\nfeat-ui: ok, diff 2f slop 8\n+1 clean')
  assert.equal(formatStatusTooltip([clean, worktree('other'), focus]),
    '* hookah: ok, diff 3f slop 18\n2 other worktrees clean')
})

test('tooltip ranks failures ahead of higher scores and uses project and name to break ties', () => {
  const focus = worktree('hookah', { focused: true })
  const fail = worktree('fail', { overall: 'fail', problems: 1 })
  const dirty = { changedFilesCount: 3, diffSlopIndex: 90 }
  const tooltip = formatStatusTooltip([
    worktree('b-local', { ...dirty, sameProject: true }),
    worktree('a-other', dirty),
    worktree('a-local', { ...dirty, sameProject: true }),
    worktree('legacy', { changedFilesCount: 2, diffSlopIndex: null }),
    fail, focus
  ])
  assert.deepEqual(tooltip.split('\n').map((line) => line.split(':')[0]),
    ['* hookah', 'fail', 'a-local', 'b-local', 'a-other', 'legacy'])
  assert.match(tooltip, /legacy: ok, diff 2f$/)
})

test('tooltip fits long worktree names and error messages in the host limit', () => {
  const long = 'feature-'.repeat(45)
  const many = Array.from({ length: 20 }, (_, i) => worktree(i + long, { changedFilesCount: 1, diffSlopIndex: i }))
  const tooltip = formatStatusTooltip([...many, worktree('focused', { focused: true })], 1000)
  assert.ok(tooltip.length <= 256)
  assert.match(tooltip, /^\* focused: ok, clean/)
  assert.match(tooltip, /\+20 more$/)
  assert.ok(formatStatusTooltip([worktree(long, { focused: true })]).length <= 256)
  assert.equal(truncateTooltip('some error text', 10), 'some er...')
  assert.equal(truncateTooltip('ok', 10), 'ok')
  assert.equal(truncateTooltip('large', 2), '..')
  assert.equal(truncateTooltip('x'.repeat(300), 500).length, 256)
})

test('status report includes branches, scores and two active findings for each failure', () => {
  const report = formatStatusReport([
    worktree('main'),
    worktree('feat-auth', { branch: 'feature/auth', overall: 'fail', problems: 2, changedFilesCount: 4,
      diffSlopIndex: 35, lines: ['auth.rs:2: first', 'auth.rs:8: second', 'auth.rs:9: third'] }),
    worktree('hookah', { focused: true, changedFilesCount: 3, diffSlopIndex: 18 })
  ])
  assert.equal(report, [
    '* hookah (main): Passed, diff 3f, slop 18/100',
    'feat-auth (feature/auth): 2 problems, diff 4f, slop 35/100',
    '  auth.rs:2: first', '  auth.rs:8: second', 'main (main): Passed, clean'
  ].join('\n'))
})

test('rejects malformed or unsupported sloppiness documents', () => {
  for (const doc of [null, { ...SLOP, v: 2 }, { ...SLOP, index: '42' }, { ...SLOP, files: [null] }, { ...SLOP, findings: [1] }]) {
    assert.throws(() => parseSlop(JSON.stringify(doc)))
  }
  assert.throws(() => parseSlop('not json'))
})

test('uses the documented health commands and accepts an older binary without slop', async () => {
  const calls: string[] = []
  const run: Exec = async (_file, args, { cwd }) => {
    calls.push([...args, cwd].join(' '))
    if (args[0] === 'detect') return { code: 0, stdout: TOOLCHAIN, stderr: '', failed: null }
    if (args.includes('--changed')) return { code: 0, stdout: JSON.stringify(SLOP), stderr: '', failed: null }
    return { code: 2, stdout: '', stderr: "error: unrecognized subcommand 'slop'", failed: null }
  }
  const client = hookahClient(run, 'hookah')
  assert.equal((await client.toolchain('/w/a b'))?.ecosystem, 'rust')
  assert.equal(await client.slop('/w', false), null)
  assert.equal((await client.slop('/w', true))?.index, 42)
  assert.deepEqual(calls, ['detect /w/a b /w/a b', 'slop --json --root /w /w', 'slop --changed --json --root /w /w'])
})

test('detect resolves tools inside the requested root on binaries that expect a file path', async () => {
  const calls: string[] = []
  const run: Exec = async (_file, args, { cwd }) => {
    calls.push([...args, cwd].join(' '))
    const project = args[1] === '.hookah.toml' ? cwd : '/parent'
    return { code: 0, stdout: `project: ${project}\necosystem: rust\ncache: hit\ntools: none detected\n`, stderr: '', failed: null }
  }
  assert.equal((await hookahClient(run, 'hookah').toolchain('/parent/child'))?.project, '/parent/child')
  assert.deepEqual(calls, ['detect /parent/child /parent/child', 'detect .hookah.toml /parent/child'])

  const ancestor: Exec = async () => ({
    code: 0, stdout: 'project: /parent\necosystem: rust\ncache: hit\ntools: none detected\n', stderr: '', failed: null
  })
  assert.equal(await hookahClient(ancestor, 'hookah').toolchain('/parent/child'), null)
})

test('parses the survey lines and skips the hint', () => {
  const found = parseDetect(DETECT)
  assert.deepEqual(
    found.map((d) => d.harness),
    ['claude', 'codex', 'qoder', 'kimi', 'opencode']
  )
  assert.deepEqual(found[0], { harness: 'claude', installed: true, project: 'missing', user: false })
  assert.equal(found[1].installed, false)
  assert.equal(found[3].project, 'none')
})

test('only an installed agent without hooks needs setup in its supported scope', () => {
  assert.deepEqual(parseDetect(DETECT).map(setupScope), ['project', null, null, 'user', null])
})

test('the standalone ZCode CLI needs user hooks regardless of project setup', () => {
  const zcode = { harness: 'zcode', installed: true, user: false }
  assert.equal(setupScope({ ...zcode, project: 'missing' }), 'user')
  assert.equal(setupScope({ ...zcode, project: 'configured' }), 'user')
  assert.equal(setupScope({ ...zcode, project: 'missing', user: true }), null)
  assert.equal(setupScope({ ...zcode, project: 'missing', installed: false }), null)
})

test('reads the status document and rejects anything else', () => {
  const rows = parseStatus(STATUS)
  assert.equal(rows.length, 3)
  assert.deepEqual(rows[0].status, {
    phase: 'stop',
    standing: 'fail',
    problems: 2,
    detail: null,
    atMs: 20,
    lines: ['src/a.rs:1: boom', 'src/a.rs:2: bang']
  })
  assert.equal(rows[2].status, null)
  assert.throws(() => parseStatus('{"v":2,"projects":[]}'))
  assert.throws(() => parseStatus('not json'))
})

test('summarizes to the worst standing, the problem total, and the newest time', () => {
  assert.deepEqual(summarize(parseStatus(STATUS)), { overall: 'fail', problems: 2, atMs: 30 })
  assert.deepEqual(summarize([{ root: '/x', status: null }]), { overall: null, problems: 0, atMs: null })
})

test('labels the status bar', () => {
  assert.equal(label({ overall: 'fail', problems: 1 }).text, 'hookah: 1 problem')
  assert.equal(label({ overall: 'fail', problems: 3 }).tone, 'danger')
  assert.equal(label({ overall: 'degraded', problems: 0 }).text, 'hookah: skipped')
  assert.equal(label({ overall: 'pass', problems: 0 }).tone, 'success')
  assert.equal(label({ overall: null, problems: 0 }).text, 'hookah')
})

test('maps Orca agent names to hookah harnesses', () => {
  assert.equal(harnessFor('claude'), 'claude')
  assert.equal(harnessFor('antigravity'), 'antigravity')
  assert.equal(harnessFor('qoder-cn'), 'qoder')
  assert.equal(harnessFor('zcode'), 'zcode')
  assert.equal(harnessFor('gemini'), null)
})

test('tries the installer locations only for the default command', () => {
  assert.deepEqual(candidates('/opt/hookah', { HOME: '/h' }), ['/opt/hookah'])
  assert.deepEqual(candidates('hookah', { HOME: '/h' }), ['hookah', '/h/.local/bin/hookah'])
})

test('the client passes the documented arguments and reports failures', async () => {
  const calls: string[] = []
  const run: Exec = async (file, args, options) => {
    calls.push([file, ...args, options.cwd].join(' '))
    if (args[0] === 'status') return { code: 0, stdout: STATUS, stderr: '', failed: null }
    if (args[0] === 'check') return { code: 1, stdout: 'FAIL .\n', stderr: '', failed: null }
    return { code: 2, stdout: '', stderr: "error: unrecognized subcommand 'setup'\n", failed: null }
  }
  const hookah = hookahClient(run, 'hookah')
  assert.equal((await hookah.status('/w')).length, 3)
  assert.deepEqual(await hookah.check('/w', 1000), { passed: false, output: 'FAIL .\n' })
  await assert.rejects(hookah.detect('/w'), /too old/)
  assert.deepEqual(calls, ['hookah status --json --root /w /w', 'hookah check --changed --root /w /w', 'hookah setup --detect /w'])
})

test('a check that never ran is an error, a failed check is not', async () => {
  const gone: Exec = async () => ({ code: null, stdout: '', stderr: '', failed: 'spawn hookah ENOENT' })
  await assert.rejects(hookahClient(gone, 'hookah').check('/w', 1000), /ENOENT/)
  const broken: Exec = async () => ({ code: 3, stdout: '', stderr: 'boom\n', failed: null })
  await assert.rejects(hookahClient(broken, 'hookah').check('/w', 1000), /boom/)
})

test('exec reports an exit code, and a program that cannot start', async () => {
  const bad = await exec('node', ['-e', 'process.exit(3)'], { cwd: '.', timeoutMs: 20000 })
  assert.equal(bad.code, 3)
  assert.equal(bad.failed, null)
  const ok = await exec('node', ['-e', 'console.log("hi")'], { cwd: '.', timeoutMs: 20000 })
  assert.deepEqual([ok.code, ok.stdout.trim()], [0, 'hi'])
  const missing = await exec('hookah-no-such-program', [], { cwd: '.', timeoutMs: 5000 })
  assert.equal(missing.code, null)
  assert.notEqual(missing.failed, null)
})

test('hookahClient with verifyRoot accepts a matching status root with trailing slash', async () => {
  const table = new Map([
    ['status --json --root /wsl/repo', { code: 0, stdout: JSON.stringify({ v: 1, root: '/wsl/repo/', projects: [] }), stderr: '', failed: null }]
  ])
  const run: Exec = async (_file, args) => table.get(args.join(' ')) ?? { code: 2, stdout: '', stderr: 'unexpected', failed: null }
  const client = hookahClient(run, 'hookah', { verifyRoot: true })

  const statusRows = await client.status('/wsl/repo')

  assert.deepEqual(statusRows, [])
})

test('hookahClient with verifyRoot accepts a matching slop root with trailing slash', async () => {
  const table = new Map([
    ['slop --json --root /wsl/repo', { code: 0, stdout: JSON.stringify({ ...SLOP, root: '/wsl/repo/' }), stderr: '', failed: null }]
  ])
  const run: Exec = async (_file, args) => table.get(args.join(' ')) ?? { code: 2, stdout: '', stderr: 'unexpected', failed: null }
  const client = hookahClient(run, 'hookah', { verifyRoot: true })

  const slopSummary = await client.slop('/wsl/repo', false)

  assert.equal(slopSummary?.index, 42)
})

test('hookahClient with verifyRoot rejects a mismatched status root', async () => {
  const table = new Map([
    ['status --json --root /wsl/repo-a', { code: 0, stdout: JSON.stringify({ v: 1, root: '/wsl/repo-b', projects: [] }), stderr: '', failed: null }]
  ])
  const run: Exec = async (_file, args) => table.get(args.join(' ')) ?? { code: 2, stdout: '', stderr: 'unexpected', failed: null }
  const client = hookahClient(run, 'hookah', { verifyRoot: true })

  await assert.rejects(() => client.status('/wsl/repo-a'), /root mismatch/)
})

test('hookahClient with verifyRoot returns null for a mismatched slop root', async () => {
  const table = new Map([
    ['slop --json --root /wsl/repo-a', { code: 0, stdout: JSON.stringify({ ...SLOP, root: '/wsl/repo-b' }), stderr: '', failed: null }]
  ])
  const run: Exec = async (_file, args) => table.get(args.join(' ')) ?? { code: 2, stdout: '', stderr: 'unexpected', failed: null }
  const client = hookahClient(run, 'hookah', { verifyRoot: true })

  const summary = await client.slop('/wsl/repo-a', false)

  assert.equal(summary, null)
})
