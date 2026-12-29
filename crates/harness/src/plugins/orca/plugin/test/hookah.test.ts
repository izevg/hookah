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
import type { SlopDisplay } from '../src/protocol'
import { nativeEvidence, slopDocument, slopFile } from './fixtures/hookah'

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

const SLOP = slopDocument('/w', 27, {
  files: [slopFile('src/a.rs', 27, { duplicated_lines: 12, review_sites: 3, findings: 5 })],
  partial: true, findings: ['src/a.rs:3: example'], findingsCount: 5
})

test('reads v2 compact summary, family evidence, reasons and capped findings', () => {
  const report = nativeEvidence(parseSlop(JSON.stringify(SLOP)))

  assert.equal(report.schemaVersion, '2.0.0-evidence')
  assert.deepEqual(report.summary, {
    structuralExcess: 27, overLimitEntities: 1, duplicatedLines: 12, reviewSites: 3, findingsCount: 5,
    totalFindings: 5, measuredProductionFiles: 1, measuredTestFiles: 0,
    production: { files: 1, measuredFiles: 1, structuralExcess: 27, overLimitEntities: 1, duplicatedLines: 12, reviewSites: 3, findingsCount: 5 },
    test: { files: 0, measuredFiles: 0, structuralExcess: 0, overLimitEntities: 0, duplicatedLines: 0, reviewSites: 0, findingsCount: 0 },
    partial: true
  })
  assert.deepEqual(report.families, SLOP.families)
  assert.deepEqual(report.reasons, ['Clone search budget exhausted'])
  assert.deepEqual([report.filesCount, report.totalFindings, report.findingsTruncated, report.findings, report.partial], [1, 5, true, SLOP.findings, true])
  assert.deepEqual(report.topFiles[0], {
    path: 'src/a.rs', language: 'rust', status: 'complete', sloc: 30, maxCc: 4, decisionLoad: 4, isTest: false,
    structuralExcess: 27, duplicatedLines: 12, reviewSites: 3, findings: 5
  })
})

test('reads an empty changed-only report with empty evidence families', () => {
  const report = nativeEvidence(parseSlop(JSON.stringify(slopDocument('/w', 0, { changedOnly: true, files: [] }))))

  assert.deepEqual(report.topFiles, [])
  assert.equal(report.filesCount, 0)
  assert.equal(report.partial, false)
  assert.equal(report.summary.findingsCount, 0)
  assert.equal(report.totalFindings, 0)
  assert.deepEqual(report.families.map((family) => family.status), ['empty', 'empty', 'empty'])
})

test('v2 hotspots prefer production and sort lexicographically by excess, dup, review, findings, sloc, path', () => {
  const files = [
    slopFile('tests/large.rs', 99, { is_test: true }),
    slopFile('low.rs', 1),
    slopFile('short.rs', 5),
    slopFile('z-long.rs', 5, { sloc: 40 }),
    slopFile('a-long.rs', 5, { sloc: 40 }),
    slopFile('notes.rs', 5, { sloc: 15, findings: 1 }),
    slopFile('dup-heavy.rs', 1, { duplicated_lines: 30, review_sites: 20 })
  ]
  const report = nativeEvidence(parseSlop(JSON.stringify(slopDocument('/w', 0, { files }))))

  assert.equal(report.filesCount, 7)
  assert.deepEqual(report.topFiles.map((file) => file.path), ['notes.rs', 'a-long.rs', 'z-long.rs', 'short.rs', 'dup-heavy.rs'])
})

for (const [kind, hotspot] of [
  ['excess', slopFile('tests/hot.rs', 12, { is_test: true })],
  ['findings', slopFile('tests/notes.rs', 0, { is_test: true, findings: 1 })]
] as const) {
  test(`v2 keeps test hotspots with ${kind} when production files are clean`, () => {
    const files = [slopFile('src/clean.rs', 0), hotspot]

    const report = nativeEvidence(parseSlop(JSON.stringify(slopDocument('/w', 0, { files }))))

    assert.deepEqual(report.topFiles.map((file) => file.path), [hotspot.path])
  })
}

test('reads evidence scoped to a path', () => {
  const document = { ...SLOP, scope: 'path', selection: { ...SLOP.selection, mode: 'path' } }

  const report = parseSlop(JSON.stringify(document))

  assert.equal(report.version, 2)
})

test('reads legacy v1 as display data even if v2 counters are also present', () => {
  const legacy = { v: 1, index: 42, root: '/w', partial: true, files: [{ score: 42 }], summary: SLOP.summary }

  assert.deepEqual(parseSlop(JSON.stringify(legacy)), { version: 1, legacy: true, index: 42, partial: true, filesCount: 1 })
  assert.deepEqual(parseSlop('{"v":1,"index":0}'), { version: 1, legacy: true, index: 0, partial: false, filesCount: null })
  assert.throws(() => parseSlop(JSON.stringify(legacy), '/wrong'), /root mismatch/)
})

function diff(filesCount: number, structuralExcess: number, findingsCount = 0, partial = false): SlopDisplay {
  const production = {
    files: filesCount, measuredFiles: filesCount, structuralExcess, overLimitEntities: Number(structuralExcess > 0),
    duplicatedLines: 0, reviewSites: 0, findingsCount
  }
  const test = {
    files: 0, measuredFiles: 0, structuralExcess: 0, overLimitEntities: 0,
    duplicatedLines: 0, reviewSites: 0, findingsCount: 0
  }
  return {
    legacy: false, filesCount, partial,
    summary: {
      structuralExcess, overLimitEntities: production.overLimitEntities, duplicatedLines: 0, reviewSites: 0,
      findingsCount, totalFindings: findingsCount, measuredProductionFiles: filesCount, measuredTestFiles: 0,
      production, test, partial
    }
  }
}

function worktree(name: string, overrides: Partial<WorktreeDiffSummary> = {}): WorktreeDiffSummary {
  return {
    name, branch: 'main', focused: false, sameProject: false, overall: 'pass', problems: 0, statusError: null,
    diff: diff(0, 0), lines: [], ...overrides
  }
}

test('tooltip orders focused, failing and dirty worktrees and summarizes clean worktrees', () => {
  const focus = worktree('hookah', { focused: true, diff: diff(3, 18) })
  const fail = worktree('feat-auth', { overall: 'fail', problems: 2, diff: diff(4, 35) })
  const dirty = worktree('feat-ui', { diff: diff(2, 8) })
  const clean = worktree('main')
  assert.equal(formatStatusTooltip([dirty, clean, fail, focus]),
    '* hookah: ok, diff 3f 18 excess\nfeat-auth: 2 prob, diff 4f 35 excess\nfeat-ui: ok, diff 2f 8 excess\n+1 clean')
  assert.equal(formatStatusTooltip([clean, worktree('other'), focus]),
    '* hookah: ok, diff 3f 18 excess\n2 other worktrees clean')
})

test('tooltip ranks failures ahead of excess and uses project and name to break ties', () => {
  const focus = worktree('hookah', { focused: true })
  const fail = worktree('fail', { overall: 'fail', problems: 1 })
  const dirty = { diff: diff(3, 90) }
  const tooltip = formatStatusTooltip([
    worktree('b-local', { ...dirty, sameProject: true }),
    worktree('a-other', dirty),
    worktree('a-local', { ...dirty, sameProject: true }),
    worktree('legacy-a', { diff: { version: 1, legacy: true, index: 2, partial: false, filesCount: 2 } }),
    worktree('legacy-z', { diff: { version: 1, legacy: true, index: 99, partial: false, filesCount: 2 } }),
    fail, focus
  ])
  assert.deepEqual(tooltip.split('\n').map((line) => line.split(':')[0]),
    ['* hookah', 'fail', 'a-local', 'b-local', 'a-other', 'legacy-a', 'legacy-z'])
  assert.match(tooltip, /legacy-a: ok, diff 2f 2\/100 \(v1\)/)
  assert.match(tooltip, /legacy-z: ok, diff 2f 99\/100 \(v1\)/)
})

test('tooltip keeps partial and findings-only reports visible with individual units', () => {
  const tooltip = formatStatusTooltip([
    worktree('clean', { focused: true }), worktree('partial', { diff: diff(0, 0, 0, true) }),
    worktree('finding', { diff: diff(1, 0, 1) })
  ])

  assert.match(tooltip, /finding: ok, diff 1f 1 finding/)
  assert.match(tooltip, /partial: ok, diff 0f partial/)
  assert.equal(tooltip.includes('/100'), false)
  assert.equal(tooltip.includes('debt'), false)
})

test('a short tooltip keeps the legacy label attached to the score', () => {
  const row = worktree('legacy', {
    focused: true, diff: { version: 1, legacy: true, index: 37, partial: false, filesCount: 0 }
  })

  assert.equal(formatStatusTooltip([row], 23), '* legacy: ok')
  assert.match(formatStatusTooltip([row]), /37\/100 \(v1\)$/)
})

test('tooltip fits long worktree names and error messages in the host limit', () => {
  const long = 'feature-'.repeat(45)
  const many = Array.from({ length: 20 }, (_, i) => worktree(i + long, { diff: diff(1, i) }))
  const tooltip = formatStatusTooltip([...many, worktree('focused', { focused: true })], 1000)
  assert.ok(tooltip.length <= 256)
  assert.match(tooltip, /^\* focused: ok, no changes/)
  assert.match(tooltip, /\+20 more$/)
  assert.ok(formatStatusTooltip([worktree(long, { focused: true })]).length <= 256)
  assert.equal(truncateTooltip('some error text', 10), 'some er...')
  assert.equal(truncateTooltip('ok', 10), 'ok')
  assert.equal(truncateTooltip('large', 2), '..')
  assert.equal(truncateTooltip('x'.repeat(300), 500).length, 256)
})

test('status report includes branches, individual units and two active findings for each failure', () => {
  const report = formatStatusReport([
    worktree('main'),
    worktree('feat-auth', { branch: 'feature/auth', overall: 'fail', problems: 2,
      diff: diff(4, 35), lines: ['auth.rs:2: first', 'auth.rs:8: second', 'auth.rs:9: third'] }),
    worktree('hookah', { focused: true, diff: diff(3, 18) })
  ])
  assert.equal(report, [
    '* hookah (main): Passed, diff 3f, 18 excess',
    'feat-auth (feature/auth): 2 problems, diff 4f, 35 excess',
    '  auth.rs:2: first', '  auth.rs:8: second', 'main (main): Passed, no changes'
  ].join('\n'))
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
  assert.equal(nativeEvidence(await client.slop('/w', true)).summary.structuralExcess, 27)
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

function verifiedClient(responses: [string, unknown][]) {
  const table = new Map(responses.map(([key, body]) => [key, { code: 0, stdout: JSON.stringify(body), stderr: '', failed: null }]))
  const run: Exec = async (_file, args) => table.get(args.join(' ')) ?? { code: 2, stdout: '', stderr: 'unexpected', failed: null }
  return hookahClient(run, 'hookah', { verifyRoot: true })
}

test('hookahClient with verifyRoot accepts a matching status root with trailing slash', async () => {
  const client = verifiedClient([['status --json --root /wsl/repo', { v: 1, root: '/wsl/repo/', projects: [] }]])

  const statusRows = await client.status('/wsl/repo')

  assert.deepEqual(statusRows, [])
})

test('hookahClient with verifyRoot accepts a matching slop root with trailing slash', async () => {
  const client = verifiedClient([['slop --json --root /wsl/repo', { ...SLOP, root: '/wsl/repo/' }]])

  const slopSummary = await client.slop('/wsl/repo', false)

  assert.equal(nativeEvidence(slopSummary).summary.structuralExcess, 27)
})

test('hookahClient with verifyRoot rejects a mismatched status root', async () => {
  const client = verifiedClient([['status --json --root /wsl/repo-a', { v: 1, root: '/wsl/repo-b', projects: [] }]])

  const statusResult = client.status('/wsl/repo-a')

  await assert.rejects(statusResult, /root mismatch/)
})

test('hookahClient with verifyRoot returns null for a mismatched slop root', async () => {
  const client = verifiedClient([['slop --json --root /wsl/repo-a', { ...SLOP, root: '/wsl/repo-b' }]])

  const summary = await client.slop('/wsl/repo-a', false)

  assert.equal(summary, null)
})
