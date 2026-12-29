// Real Rust producer -> Orca parseSlop + VS Code statusText boundary tests.
// Registered only when a compiled hookah binary exists (HOOKAH_BIN or target/debug/hookah).
import { assert, test } from 'orca/testing'
import { exec, hookahClient, parseSlop } from '../../src/hookah'
import { onChangedLine, parseFinding } from '../../src/branch/report'
import { formatEvidence, isCleanEvidence } from '../../src/slop/evidence'
import { mountHookahWorker, nativeEvidence, workspaceCtx } from '../fixtures/hookah'

type FsModule = {
  existsSync(path: string): boolean
  mkdtempSync(prefix: string): string
  writeFileSync(path: string, content: string): void
  rmSync(path: string, options: { recursive: boolean; force: boolean }): void
}
type PathModule = { resolve(...parts: string[]): string; join(...parts: string[]): string }
type OsModule = { tmpdir(): string }
type UrlModule = { fileURLToPath(url: string): string }
type ModuleModule = { createRequire(url: string): (id: string) => unknown }

const fsSpec = 'node:fs'
const pathSpec = 'node:path'
const osSpec = 'node:os'
const urlSpec = 'node:url'
const modSpec = 'node:module'

const fs = (await import(fsSpec)) as FsModule
const path = (await import(pathSpec)) as PathModule
const os = (await import(osSpec)) as OsModule
const url = (await import(urlSpec)) as UrlModule
const mod = (await import(modSpec)) as ModuleModule

const here = path.resolve(url.fileURLToPath(import.meta.url), '..')
const repoRoot = path.resolve(here, '../../../../../../../../')
const proc = (globalThis as { process?: { env?: Record<string, string | undefined>; platform?: string } }).process
const binName = proc?.platform === 'win32' ? 'hookah.exe' : 'hookah'
const defaultBin = path.join(repoRoot, 'target', 'debug', binName)
const configuredBin = proc?.env?.HOOKAH_BIN
const hookahBin = configuredBin && fs.existsSync(configuredBin)
  ? configuredBin
  : fs.existsSync(defaultBin) ? defaultBin : null

const vscodeExt = mod.createRequire(import.meta.url)(
  path.join(repoRoot, 'crates/harness/src/plugins/vscode/extension/extension.js')
) as { statusText(snapshot: Record<string, unknown>): string }

async function runSlop(cwd: string, args: string[]): Promise<string> {
  const res = await exec(hookahBin!, ['slop', ...args], { cwd, timeoutMs: 30_000 })
  assert.equal(res.code, 0, res.stderr || res.failed || 'hookah slop failed')
  return res.stdout
}

function makeFixture(files: Record<string, string>): { dir: string; cleanup: () => void } {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'hookah-f2-wire-'))
  for (const [rel, content] of Object.entries(files)) {
    fs.writeFileSync(path.join(dir, rel), content)
  }
  return { dir, cleanup: () => fs.rmSync(dir, { recursive: true, force: true }) }
}

async function runGit(dir: string, args: string[]): Promise<void> {
  const result = await exec('git', args, { cwd: dir, timeoutMs: 10_000 })
  if (result.code !== 0) throw new Error(result.stderr || result.failed || 'git failed')
}

async function commitFixture(dir: string): Promise<void> {
  const commands = [
    ['init', '-q', '-b', 'main'],
    ['add', 'package.json'],
    ['-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.com',
      '-c', 'commit.gpgsign=false', '-c', 'core.hooksPath=.git/no-hooks', 'commit', '-qm', 'initial tree']
  ]
  for (const args of commands) await runGit(dir, args)
}

const CC13_FN = [
  'export function calc(x: number): number {',
  ...Array.from({ length: 12 }, (_, i) => `  if (x === ${i}) return ${i};`),
  '  return 99;',
  '}'
].join('\n')

if (hookahBin !== null) {
  test('live producer: Orca reads the branch wire and locates a finding on an untracked file', async () => {
    const fixture = makeFixture({ 'package.json': '{}' })
    const client = hookahClient(exec, hookahBin)
    try {
      await commitFixture(fixture.dir)
      fs.writeFileSync(path.join(fixture.dir, 'added.ts'), 'export function f(v: any) { return v; }\n')

      const report = await client.slopBranch(fixture.dir, 'HEAD', true)
      const parsed = parseFinding(report.after.findings[0], new Set(report.after.selection.selectedPaths))

      assert.equal(report.before.filesCount, 0)
      assert.equal(report.after.filesCount, 1)
      assert.deepEqual(report.changedLines, { 'added.ts': [[1, 1]] })
      assert.ok(parsed !== null && onChangedLine(parsed.location, report.changedLines))
    } finally {
      fixture.cleanup()
    }
  })

  const bin = hookahBin
  test('live producer: a Git-rejected override leaves the mounted worker saved base intact', async () => {
    const fixture = makeFixture({ 'package.json': '{}' })
    let deactivate: (() => Promise<void>) | null = null
    try {
      await commitFixture(fixture.dir)
      await runGit(fixture.dir, ['branch', 'stack'])
      const workspace = { id: 'live', kind: 'worktree', name: 'live', projectId: 'repo',
        path: fixture.dir, branch: 'main', hostId: 'local', baseRef: 'main' }
      const { worker } = await mountHookahWorker({
        exec, listing: { workspaces: [workspace], truncated: false },
        readContext: workspaceCtx(workspace.id), settings: { hookahPath: bin }
      })
      deactivate = () => worker.deactivate()
      const request = { workspaceId: workspace.id, includeUncommitted: false }

      const applied = await worker.request('hookah.slop.branch', { ...request, baseOverride: 'stack' })
      const rejected = await worker.request('hookah.slop.branch', { ...request, baseOverride: 'main..HEAD' })
      const saved = await worker.request('hookah.slop.branch', request)

      assert.deepEqual([applied.baseOverride, applied.error], ['stack', null])
      assert.match(rejected.error ?? '', /Cannot resolve base ref main\.\.HEAD/)
      assert.deepEqual([rejected.baseOverride, rejected.report], ['stack', null])
      assert.deepEqual([saved.baseOverride, saved.report?.requestedBase, saved.error], ['stack', 'stack', null])
    } finally {
      await deactivate?.()
      fixture.cleanup()
    }
  })

  test('live producer: hookah.slop.refs lists real local, remote-tracking, punctuation, and Unicode refs', async () => {
    const fixture = makeFixture({ 'package.json': '{}' })
    let deactivate: (() => Promise<void>) | null = null
    try {
      await commitFixture(fixture.dir)
      await runGit(fixture.dir, ['branch', 'release/a+b&c#d'])
      await runGit(fixture.dir, ['branch', 'feature/caf\u00e9'])
      await runGit(fixture.dir, ['update-ref', 'refs/remotes/origin/main', 'main'])
      await runGit(fixture.dir, ['symbolic-ref', 'refs/remotes/origin/HEAD', 'refs/remotes/origin/main'])
      const workspace = { id: 'live-refs', kind: 'worktree', name: 'live-refs', projectId: 'repo',
        path: fixture.dir, branch: 'main', hostId: 'local', baseRef: 'main' }
      const { worker } = await mountHookahWorker({
        exec, listing: { workspaces: [workspace], truncated: false },
        readContext: workspaceCtx(workspace.id), settings: { hookahPath: bin }
      })
      deactivate = () => worker.deactivate()

      const listed = await worker.request('hookah.slop.refs', { workspaceId: workspace.id })
      const sorted = [...listed.refs].sort()

      assert.equal(listed.error, null)
      assert.deepEqual(sorted, ['feature/caf\u00e9', 'main', 'origin/main', 'release/a+b&c#d'])
    } finally {
      await deactivate?.()
      fixture.cleanup()
    }
  })

  test('live producer: repo hookah slop --json parses cleanly through Orca parseSlop including null max_cc rows (B08)', async () => {
    const stdout = await runSlop(repoRoot, ['--json', '--root', repoRoot])
    const raw = JSON.parse(stdout) as { root: string; files: { path: string; max_cc: number | null }[]; summary: unknown }
    const nullCcRows = raw.files.filter((file) => file.max_cc === null)

    const report = nativeEvidence(parseSlop(stdout, raw.root))
    const vscodeLabel = vscodeExt.statusText({ status: { overall: 'pass' }, slop: raw.summary })

    assert.equal(report.version, 2)
    assert.equal(nullCcRows.length > 0, true)
    assert.equal(report.selection.totalFiles, raw.files.length)
    assert.equal(report.buckets.length > 0, true)
    assert.equal(vscodeLabel.includes('debt'), false)
    assert.equal(vscodeLabel.startsWith('$(pass) Hookah \u00b7 '), true)
  })

  test('live producer: empty file, constant-only file, and single unsupported file parse with nullable max_cc and language (B08)', async () => {
    const fixture = makeFixture({ 'package.json': '{}', 'empty.ts': '', 'consts.ts': 'export const v = 1;\n', 'notes.txt': 'hello\n' })
    try {
      const tsOut = await runSlop(fixture.dir, ['--json', '--root', fixture.dir, 'empty.ts', 'consts.ts'])
      const txtOut = await runSlop(fixture.dir, ['--json', '--root', fixture.dir, 'notes.txt'])
      const tsRaw = JSON.parse(tsOut) as { root: string; summary: unknown }
      const txtRaw = JSON.parse(txtOut) as { root: string; summary: unknown }

      const tsReport = nativeEvidence(parseSlop(tsOut, tsRaw.root))
      const txtReport = nativeEvidence(parseSlop(txtOut, txtRaw.root))
      const tsVscode = vscodeExt.statusText({ status: { overall: 'pass' }, slop: tsRaw.summary })
      const txtVscode = vscodeExt.statusText({ status: { overall: 'pass' }, slop: txtRaw.summary })

      assert.equal(tsReport.selection.totalFiles, 2)
      assert.equal(tsReport.topFiles.every((file) => file.maxCc === null), true)
      assert.equal(txtReport.selection.totalFiles, 1)
      assert.equal(txtReport.topFiles[0].language, null)
      assert.equal(txtReport.topFiles[0].maxCc, null)
      assert.equal(tsVscode, '$(pass) Hookah \u00b7 clean')
      assert.equal(txtVscode, '$(pass) Hookah \u00b7 unmeasured')
    } finally {
      fixture.cleanup()
    }
  })

  test('live producer: test-only CC 13 file is never labeled clean in Orca or VS Code (M05, M06)', async () => {
    const fixture = makeFixture({ 'package.json': '{}', 'a.test.ts': CC13_FN })
    try {
      const stdout = await runSlop(fixture.dir, ['--json', '--root', fixture.dir])
      const raw = JSON.parse(stdout) as { root: string; summary: unknown }

      const report = nativeEvidence(parseSlop(stdout, raw.root))
      const vscodeLabel = vscodeExt.statusText({ status: { overall: 'pass' }, slop: raw.summary })

      assert.equal(isCleanEvidence(report), false)
      assert.equal(formatEvidence(report), 'test: 3 excess')
      assert.equal(report.totalFindings, 1)
      assert.equal(report.summary.findingsCount, 0)
      assert.equal(report.summary.test.findingsCount, 1)
      assert.equal(vscodeLabel, '$(pass) Hookah \u00b7 test: 3 excess')
    } finally {
      fixture.cleanup()
    }
  })

  test('live producer: single-file path uses local peer universe while multi-file path uses project peer universe (M04)', async () => {
    const body = 'export function x() { return 5; }\n'
    const fixture = makeFixture({
      'package.json': '{}',
      '.hookah.toml': '[slop.thresholds]\nmin_clone_tokens = 3\nmin_clone_lines = 1\n',
      'a.ts': body,
      'b.ts': body
    })
    try {
      const singleOut = await runSlop(fixture.dir, ['--json', '--root', fixture.dir, 'a.ts'])
      const multiOut = await runSlop(fixture.dir, ['--json', '--root', fixture.dir, 'a.ts', 'b.ts'])
      const singleRoot = (JSON.parse(singleOut) as { root: string }).root

      const single = nativeEvidence(parseSlop(singleOut, singleRoot))
      const multi = nativeEvidence(parseSlop(multiOut, singleRoot))

      assert.equal(single.selection.peerUniverse, 'local')
      assert.equal(multi.selection.peerUniverse, 'project')
      assert.equal(single.summary.duplicatedLines, 0)
      assert.equal(multi.summary.duplicatedLines > 0, true)
    } finally {
      fixture.cleanup()
    }
  })

  test('live producer: fully disabled rules never report clean in Orca or VS Code (R2-M5)', async () => {
    const disabledToml = [
      '[slop]',
      'mode = "warn"',
      '[slop.rules]',
      'complexity = false',
      'duplication = false',
      'escapes = false',
      'comments = false',
      'ui_a11y = false'
    ].join('\n')
    const fixture = makeFixture({
      'package.json': '{}',
      '.hookah.toml': disabledToml,
      'heavy.ts': CC13_FN,
      'heavy.test.ts': CC13_FN
    })
    try {
      const stdout = await runSlop(fixture.dir, ['--json', '--root', fixture.dir])
      const raw = JSON.parse(stdout) as { root: string; summary: unknown }

      const report = nativeEvidence(parseSlop(stdout, raw.root))
      const vscodeLabel = vscodeExt.statusText({ status: { overall: 'pass' }, slop: raw.summary })

      assert.equal(report.summary.measuredProductionFiles, 0)
      assert.equal(report.summary.measuredTestFiles, 0)
      assert.equal(isCleanEvidence(report), false)
      assert.equal(formatEvidence(report), 'disabled')
      assert.equal(vscodeLabel, '$(pass) Hookah \u00b7 unmeasured')
    } finally {
      fixture.cleanup()
    }
  })

  test('live producer: UI-only clean TSX agrees on isCleanEvidence and formatEvidence while dirty TSX reports finding (R3-N1)', async () => {
    const uiOnlyToml = [
      '[slop]',
      'mode = "warn"',
      '[slop.rules]',
      'complexity = false',
      'duplication = false',
      'escapes = false',
      'comments = false',
      'ui_a11y = true'
    ].join('\n')
    const cleanFixture = makeFixture({
      'package.json': '{}',
      '.hookah.toml': uiOnlyToml,
      'Button.tsx': 'export function Button() { return <button aria-label="Save">Save</button>; }\n'
    })
    const dirtyFixture = makeFixture({
      'package.json': '{}',
      '.hookah.toml': uiOnlyToml,
      'Panel.tsx': 'export function Panel() { return <span className="h-screen">Hi</span>; }\n'
    })
    try {
      const cleanOut = await runSlop(cleanFixture.dir, ['--json', '--root', cleanFixture.dir])
      const dirtyOut = await runSlop(dirtyFixture.dir, ['--json', '--root', dirtyFixture.dir])
      const cleanRaw = JSON.parse(cleanOut) as { root: string; summary: unknown }
      const dirtyRaw = JSON.parse(dirtyOut) as { root: string; summary: unknown }

      const cleanReport = nativeEvidence(parseSlop(cleanOut, cleanRaw.root))
      const dirtyReport = nativeEvidence(parseSlop(dirtyOut, dirtyRaw.root))

      assert.equal(cleanReport.summary.measuredProductionFiles, 1)
      assert.equal(isCleanEvidence(cleanReport), true)
      assert.equal(formatEvidence(cleanReport), 'clean')
      assert.equal(dirtyReport.summary.measuredProductionFiles, 1)
      assert.equal(isCleanEvidence(dirtyReport), false)
      assert.equal(formatEvidence(dirtyReport), '1 finding')
    } finally {
      cleanFixture.cleanup()
      dirtyFixture.cleanup()
    }
  })
}
