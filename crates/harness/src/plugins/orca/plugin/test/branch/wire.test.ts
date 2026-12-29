import { assert, test } from 'orca/testing'
import { hookahClient, parseSlopBranch, type Exec } from '../../src/hookah'
import { onChangedLine, parseFinding, safeLocation } from '../../src/branch/report'
import { createBaseLookup, findWorktreeBase, openLocalFinding } from '../../src/branch/worktree'
import { captureThrow, keyedExec, okResult } from '../fixtures/hookah'
import { branchDocument, branchFlags } from './fixture'

test('the branch client runs a single command and checks both remote root and comparison sides', async () => {
  const root = '/remote/worktree'
  const calls: string[][] = []
  const run: Exec = async (file, args, { cwd }) => {
    calls.push([file, ...args, cwd])
    return okResult(JSON.stringify(branchDocument(root, 'stack', true)))
  }

  const report = await hookahClient(run, 'hookah', { verifyRoot: true }).slopBranch(root, 'stack', true)

  assert.deepEqual(calls, [['hookah', ...branchFlags(root, 'stack', true), root]])
  assert.equal(report.target, 'working_tree')
  assert.equal(report.before.summary.structuralExcess, 2)
  assert.equal(report.after.summary.structuralExcess, 5)
  assert.equal(report.after.partial, true)
  assert.deepEqual(report.changedLines['src/app.rs'], [[5, 8]])
})

test('branch client rejects a response from a different remote root', async () => {
  const run: Exec = async () => okResult(JSON.stringify(branchDocument('/elsewhere', 'stack', true)))
  const client = hookahClient(run, 'hookah', { verifyRoot: true })

  const result = client.slopBranch('/remote/worktree', 'stack', true)

  await assert.rejects(result, /root mismatch/)
})

const doc = branchDocument('/worktree')
const malformedSides = (['before', 'after'] as const).flatMap((side) => [
  [`legacy ${side} version`, { ...doc, branch: { ...doc.branch, [side]: { ...doc.branch[side], v: 1 } } }],
  [`future ${side} schema`, { ...doc, branch: { ...doc.branch, [side]: { ...doc.branch[side], schema_version: 'future' } } }]
])

const completeDoc = {
  ...doc,
  partial: false,
  branch: {
    ...doc.branch,
    before: { ...doc.branch.before, partial: false, summary: { ...doc.branch.before.summary, partial: false } },
    after: { ...doc.branch.after, partial: false, summary: { ...doc.branch.after.summary, partial: false } }
  }
}

for (const [name, malformed] of [
  ['reversed changed-line range', { ...doc, branch: { ...doc.branch, changed_lines: { 'src/app.rs': [[8, 7]] } } }],
  ['different nested root', { ...doc, branch: { ...doc.branch, after: { ...doc.branch.after, root: '/outside' } } }],
  ['absent outer partial', { ...doc, partial: undefined }],
  ['non-boolean outer partial', { ...doc, partial: 'yes' }],
  ['complete envelope with partial evidence', { ...doc, partial: false }],
  ['contradictory before summary partial', {
    ...completeDoc,
    branch: {
      ...completeDoc.branch,
      before: { ...completeDoc.branch.before, summary: { ...completeDoc.branch.before.summary, partial: true } }
    }
  }],
  ['contradictory after summary partial', {
    ...completeDoc,
    branch: {
      ...completeDoc.branch,
      after: { ...completeDoc.branch.after, summary: { ...completeDoc.branch.after.summary, partial: true } }
    }
  }],
  ['contradictory after side partial', {
    ...doc,
    branch: {
      ...doc.branch,
      after: { ...doc.branch.after, partial: true, summary: { ...doc.branch.after.summary, partial: false } }
    }
  }],
  ['contradictory touched counts', { ...doc, branch: { ...doc.branch,
    touched_files: { ...doc.branch.touched_files, shared: 9 } } }],
  ['contradictory shared breakdown', { ...doc, branch: { ...doc.branch,
    touched_files: { ...doc.branch.touched_files, renamed: 1 } } }],
  ...malformedSides
] as const) {
  test(`branch wire rejects ${name}`, () => {
    const error = captureThrow(() => parseSlopBranch(JSON.stringify(malformed), doc.root))

    assert.ok(error instanceof Error)
    assert.match(error.message, /unexpected/)
  })
}

for (const [name, base, working] of [
  ['different base with a different target', 'different', false],
  ['different base only', 'different', true],
  ['different target only', 'stack', false]
] as const) {
  test(`branch client rejects a report for a ${name}`, async () => {
    const client = hookahClient(async () => okResult(JSON.stringify(branchDocument(doc.root, base, working))),
      'hookah', { verifyRoot: true })

    const result = client.slopBranch(doc.root, 'stack', true)

    await assert.rejects(result, /unexpected/)
  })
}

for (const [name, stderr, expected] of [
  ['suggests updating an old binary', "error: unexpected argument '--base' found", /too old: update it/],
  ['surfaces an unknown Git ref', 'hookah slop: Cannot resolve base ref bad', /Cannot resolve base ref bad/]
] as const) {
  test(`branch client ${name}`, async () => {
    const client = hookahClient(async () => ({ code: 2, stdout: '', stderr, failed: null }), 'hookah')

    const result = client.slopBranch('/w', 'bad', false)

    await assert.rejects(result, expected)
  })
}

test('changed-line filtering includes both boundaries and retains parseable declaration findings', () => {
  const ranges: Parameters<typeof onChangedLine>[1] = { 'src/app.rs': [[5, 8], [20, 25]] }
  const paths = new Set(['src/app.rs', 'src/with:colon.rs'])
  const findings = [4, 5, 8, 9, 20, 25, 26].map((line) => parseFinding(`src/app.rs:${line}: finding`, paths))
  const declaration = parseFinding('src/app.rs:2:4: unchanged declaration', paths)
  const colon = parseFinding('src/with:colon.rs:3: hint: message', paths)
  const invalid = parseFinding('src/app.rs:0: invalid', paths)
  const overflow = parseFinding('+23 more', paths)
  const hits = findings.map((finding) => finding !== null && onChangedLine(finding.location, ranges))

  assert.deepEqual(hits, [false, true, true, false, true, true, false])
  assert.deepEqual(declaration, {
    location: { path: 'src/app.rs', line: 2, column: 4 }, message: 'unchanged declaration'
  })
  assert.deepEqual(colon, {
    location: { path: 'src/with:colon.rs', line: 3, column: null }, message: 'hint: message'
  })
  assert.equal(invalid, null)
  assert.equal(overflow, null)
})

for (const path of ['../outside.rs', 'nested/../file.rs', 'nested\\file.rs', '/absolute', 'C:/a', 'x\0.rs']) {
  test(`finding navigation rejects unsafe path ${JSON.stringify(path)}`, () => {
    const safe = safeLocation({ path, line: 3, column: null })

    assert.equal(safe, false)
  })
}

test('CLI metadata is matched by host and worktree identity and reloaded on refresh', async () => {
  const workspace = { id: 'p::/w', projectId: 'p', path: '/w', hostId: 'ssh:dev' }
  const rows = [
    { id: workspace.id, hostId: 'local', baseRef: 'wrong-host' },
    { id: 'other', hostId: 'ssh:dev', baseRef: 'wrong-tree' },
    { ...workspace, baseRef: ' stack ' }
  ]
  const calls: string[][] = []
  const lookup = createBaseLookup(async (_file, args) => {
    calls.push(args)
    return okResult(JSON.stringify({ result: { worktrees: rows } }))
  }, () => undefined)

  const wrongHost = findWorktreeBase(rows.slice(0, 2), workspace)
  const initial = await lookup(workspace, false)
  rows[2].baseRef = 'other-stack'
  const cached = await lookup(workspace, false)
  const refreshed = await lookup(workspace, true)

  assert.deepEqual([wrongHost, initial, cached, refreshed], [null, 'stack', 'stack', 'other-stack'])
  assert.equal(calls.length, 2)
  assert.deepEqual(calls[0], ['worktree', 'list', '--environment', 'local', '--repo', 'id:p', '--json'])
})

test('worktree identity recognizes repo IDs, canonical project IDs, and the exact multi-workspace ID', () => {
  const path = '/w'
  const repoId = 'repo-uuid'
  const projectId = 'github:izevg/hookah'
  const rows = [
    { id: `${repoId}::${path}`, path, repoId, projectId, baseRef: 'project-base' },
    { id: `${repoId}::${path}::workspace:uuid`, path, repoId, projectId, baseRef: 'workspace-base' }
  ]
  const workspace = { id: 'desktop', projectId, path, hostId: 'local' }

  const byProject = findWorktreeBase(rows.slice(0, 1), workspace)
  const byRepo = findWorktreeBase(rows.slice(0, 1), { ...workspace, projectId: repoId })
  const ambiguous = findWorktreeBase(rows, workspace)
  const exact = findWorktreeBase(rows, { ...workspace, id: rows[1].id })

  assert.deepEqual([byProject, byRepo, ambiguous, exact], ['project-base', 'project-base', null, 'workspace-base'])
})

const unfiltered = 'orca worktree list --environment local --json'
const filtered = 'orca worktree list --environment local --repo id:repo-uuid --json'
const workspace = { id: 'desktop', projectId: 'github:izevg/hookah', path: '/w', hostId: 'local' }
const metadata = okResult(JSON.stringify({ result: { worktrees: [{
  repository: 'hookah', id: 'repo-uuid::/w', repoId: 'repo-uuid', projectId: workspace.projectId, path: '/w', baseRef: 'stack'
}] } }))
const missingRepo = { code: 1, stdout: '', stderr: 'repo_not_found', failed: null }

test('canonical project IDs use an unfiltered worktree lookup', async () => {
  const calls: string[] = []
  const lookup = createBaseLookup(keyedExec(new Map([[unfiltered, metadata]]), calls), () => undefined)

  const base = await lookup(workspace, false)

  assert.equal(base, 'stack')
  assert.deepEqual(calls, [unfiltered])
})

test('a rejected repo filter falls back to a successful unfiltered worktree lookup', async () => {
  const calls: string[] = []
  const logs: string[] = []
  const lookup = createBaseLookup(keyedExec(new Map([[filtered, missingRepo], [unfiltered, metadata]]), calls),
    (message) => { logs.push(message) })

  const base = await lookup({ ...workspace, projectId: 'repo-uuid' }, false)

  assert.equal(base, 'stack')
  assert.deepEqual(calls, [filtered, unfiltered])
  assert.match(logs[0], /repo_not_found/)
})

test('a failed worktree listing is logged and retried on the next lookup', async () => {
  const calls: string[] = []
  const logs: string[] = []
  const lookup = createBaseLookup(keyedExec(new Map([[unfiltered, missingRepo]]), calls), (message) => { logs.push(message) })

  const first = await lookup(workspace, false)
  const second = await lookup(workspace, false)

  assert.deepEqual([first, second], [null, null])
  assert.deepEqual(calls, [unfiltered, unfiltered])
  assert.equal(logs.length, 2)
})

test('local editor navigation sends the exact position and refuses symlinks outside the worktree', async () => {
  const fsSpec = 'node:fs/promises'
  const pathSpec = 'node:path'
  const osSpec = 'node:os'
  const fs = await import(fsSpec) as {
    mkdtemp(path: string): Promise<string>
    mkdir(path: string): Promise<void>
    realpath(path: string): Promise<string>
    rm(path: string, options: { recursive: boolean; force: boolean }): Promise<void>
    symlink(target: string, path: string, type: 'junction'): Promise<void>
    writeFile(path: string, contents: string): Promise<void>
  }
  const paths = await import(pathSpec) as { join(...parts: string[]): string }
  const os = await import(osSpec) as { tmpdir(): string }
  const sandbox = await fs.mkdtemp(paths.join(os.tmpdir(), 'hookah-branch-open-'))
  const root = paths.join(sandbox, 'tree')
  const outside = paths.join(sandbox, 'tree-other')
  const calls: { file: string; args: string[]; cwd: string }[] = []
  const exec: Exec = async (file, args, { cwd }) => {
    calls.push({ file, args, cwd })
    return okResult('')
  }
  const workspace = { id: 'w', projectId: 'p', path: root, hostId: 'local' }
  try {
    await fs.mkdir(root)
    await fs.mkdir(outside)
    const source = paths.join(root, 'file.rs')
    await fs.writeFile(source, 'fn run() {}')
    await fs.writeFile(paths.join(outside, 'file.rs'), 'outside')
    await fs.symlink(outside, paths.join(root, 'alias'), 'junction')
    const actualRoot = await fs.realpath(root)
    const actualFile = await fs.realpath(source)

    await openLocalFinding(exec, workspace, { path: 'file.rs', line: 17, column: 3 })
    const escaped = openLocalFinding(exec, workspace, { path: 'alias/file.rs', line: 4, column: null })

    await assert.rejects(escaped, /inside this worktree/)
    assert.deepEqual(calls, [{
      file: 'orca', cwd: actualRoot,
      args: ['file', 'open', '--path', actualFile, '--worktree', `path:${root}`,
        '--line', '17', '--column', '3', '--environment', 'local', '--focus', '--json']
    }])
  } finally {
    await fs.rm(sandbox, { recursive: true, force: true })
  }
})
