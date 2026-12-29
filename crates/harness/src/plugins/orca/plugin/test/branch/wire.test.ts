import { assert, test } from 'orca/testing'
import { hookahClient, parseSlopBranch, type Exec } from '../../src/hookah'
import { onChangedLine, parseFinding, safeLocation } from '../../src/branch/report'
import { createBaseLookup, findWorktreeBase, openLocalFinding } from '../../src/branch/worktree'
import { okResult } from '../fixtures/hookah'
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
  await assert.rejects(hookahClient(run, 'hookah', { verifyRoot: true }).slopBranch('/elsewhere', 'stack', true), /root mismatch/)
})

test('branch wire rejects malformed intervals and mismatched nested roots', () => {
  const root = '/worktree'
  const doc = branchDocument(root)
  const inverted = { ...doc, branch: { ...doc.branch, changed_lines: { 'src/app.rs': [[8, 7]] } } }
  const badSide = { ...doc, branch: { ...doc.branch, after: { ...doc.branch.after, root: '/outside' } } }

  for (const malformed of [inverted, badSide]) {
    assert.throws(() => parseSlopBranch(JSON.stringify(malformed), root), /unexpected/)
  }
})

test('an old binary gets an update message while Git errors stay visible', async () => {
  for (const [stderr, expected] of [
    ["error: unexpected argument '--base' found", /too old: update it/],
    ['hookah slop: Cannot resolve base ref bad', /Cannot resolve base ref bad/]
  ] as const) {
    const client = hookahClient(async () => ({ code: 2, stdout: '', stderr, failed: null }), 'hookah')

    await assert.rejects(client.slopBranch('/w', 'bad', false), expected)
  }
})

test('changed-line filtering includes both boundaries and retains parseable declaration findings', () => {
  const ranges = { 'src/app.rs': [[5, 8], [20, 25]] } as const
  const paths = new Set(['src/app.rs', 'src/with:colon.rs', '../outside.rs'])
  const findings = [4, 5, 8, 9, 20, 25, 26].map((line) => parseFinding(`src/app.rs:${line}: finding`, paths))
  const declaration = parseFinding('src/app.rs:2:4: unchanged declaration', paths)

  assert.deepEqual(findings.map((finding) => finding !== null && onChangedLine(
    finding.location, { 'src/app.rs': ranges['src/app.rs'].map(([start, end]) => [start, end]) }
  )), [false, true, true, false, true, true, false])
  assert.deepEqual(declaration, {
    location: { path: 'src/app.rs', line: 2, column: 4 }, message: 'unchanged declaration'
  })
  assert.deepEqual(parseFinding('src/with:colon.rs:3: hint: message', paths), {
    location: { path: 'src/with:colon.rs', line: 3, column: null }, message: 'hint: message'
  })
  assert.equal(parseFinding('src/app.rs:0: invalid', paths), null)
  assert.equal(parseFinding('+23 more', paths), null)
  for (const path of ['../outside.rs', 'nested/../file.rs', 'nested\\file.rs', '/absolute', 'C:/a', 'x\0.rs']) {
    assert.equal(safeLocation({ path, line: 3, column: null }), false, path)
  }
  assert.equal(safeLocation({ path: 'src/app.rs', line: 3, column: 2 }), true)
})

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
  })

  assert.equal(findWorktreeBase(rows.slice(0, 2), workspace), null)
  assert.equal(await lookup(workspace, false), 'stack')
  rows[2].baseRef = 'other-stack'
  assert.equal(await lookup(workspace, false), 'stack')
  assert.equal(await lookup(workspace, true), 'other-stack')
  assert.equal(calls.length, 2)
  assert.deepEqual(calls[0], ['worktree', 'list', '--environment', 'local', '--repo', 'id:p', '--json'])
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
      args: ['file', 'open', '--path', actualFile, '--worktree', `id:p::${root}`,
        '--line', '17', '--column', '3', '--environment', 'local', '--focus', '--json']
    }])
  } finally {
    await fs.rm(sandbox, { recursive: true, force: true })
  }
})
