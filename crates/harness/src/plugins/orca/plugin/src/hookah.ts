// Everything that talks to the `hookah` binary, and the pure functions that read its output.
// The worker injects the process runner, so tests run without hookah installed.
import type {
  BranchReport, ProjectRow, SlopDisplay, SlopSummary, Standing, StatusEntry, ToolchainInfo, ToolHealthRow
} from './protocol'
import { readBranch, type BranchTarget } from './branch/report'
import { compareSummaries, EVIDENCE_SCHEMA, formatChangedEvidence, isEmptyScope, readEvidence } from './slop/evidence'
import { normalizePosixRoot, verifyRootMatch } from './wsl/bridge'

export type ExecResult = { code: number | null; stdout: string; stderr: string; failed: string | null }
export type Exec = (
  file: string,
  args: string[],
  options: { cwd: string; timeoutMs: number }
) => Promise<ExecResult>

/** Runs a program without a shell. The module name sits in a variable so type-checking does not
 *  need the Node typings. Never rejects: a start failure or a timeout is in `failed`. */
export const exec: Exec = async (file, args, { cwd, timeoutMs }) => {
  const specifier = 'node:child_process'
  const { execFile } = (await import(specifier)) as {
    execFile: (
      file: string,
      args: string[],
      options: Record<string, unknown>,
      done: (error: { message: string; code?: unknown } | null, stdout: string, stderr: string) => void
    ) => unknown
  }
  return new Promise((resolve) => {
    execFile(
      file,
      args,
      { cwd, timeout: timeoutMs, maxBuffer: 4 * 1024 * 1024, windowsHide: true },
      (error, stdout, stderr) => {
        const code = error === null ? 0 : typeof error.code === 'number' ? error.code : null
        // A non-zero exit is an answer, not a failure: only a program that never ran, or was
        // killed, has no code.
        resolve({ code, stdout, stderr, failed: code === null && error !== null ? error.message : null })
      }
    )
  })
}

// ---- reading hookah's output ---------------------------------------------------------------

/** What `hookah setup --detect` says about one agent harness. */
export type Detection = {
  harness: string
  installed: boolean
  /** `none`: the harness has no project config (Kimi Code). */
  project: 'configured' | 'missing' | 'none'
  user: boolean
}

const DETECT_LINE =
  /^([a-z]+): (.*); project: (configured|not configured|no project config); user: (configured|not configured)$/

/** Parses the lines of `hookah setup --detect`; anything else (the `next:` hint) is skipped. */
export function parseDetect(text: string): Detection[] {
  const found: Detection[] = []
  for (const line of text.split(/\r?\n/)) {
    const m = DETECT_LINE.exec(line.trim())
    if (m === null) continue
    const [, harness, installed, project, user] = m
    found.push({
      harness,
      installed: installed.startsWith('installed'),
      project: project === 'configured' ? 'configured' : project === 'not configured' ? 'missing' : 'none',
      user: user === 'configured'
    })
  }
  return found
}

/** The scope that still needs hooks for an installed agent launched by Orca. */
export function setupScope(d: Detection): 'project' | 'user' | null {
  if (!d.installed || d.user) return null
  // Orca starts ZCode's standalone CLI, which loads hooks from the user config.
  if (d.harness === 'zcode' || d.project === 'none') return 'user'
  return d.project === 'missing' ? 'project' : null
}

/** Reads the project and tool names from `hookah detect <dir>`. */
export function parseToolchain(text: string): ToolchainInfo | null {
  const lines = text.split(/\r?\n/)
  const project = lines.find((line) => line.startsWith('project: '))?.slice(9)
  const ecosystem = lines.find((line) => line.startsWith('ecosystem: '))?.slice(11)
  const cache = lines.find((line) => line.startsWith('cache: '))?.slice(7)
  if (!project || !ecosystem || !cache) return null

  const tools: ToolchainInfo['tools'] = []
  const missing: ToolchainInfo['missing'] = []
  for (const line of lines) {
    const entry = /^(missing: |\s+)(\S+) ([^:]+):\s*(.*)$/.exec(line)
    if (entry === null) continue
    const [, prefix, kind, name, hint] = entry
    if (prefix === 'missing: ') missing.push({ kind, name, hint })
    else tools.push({ kind, name })
  }
  return { project, ecosystem, cache, tools, missing }
}

/** The status report omits lint and test tags. Use test diagnostics when recognizable. */
function findingKind(line: string, fallback: string): string | null {
  const text = line.trim()
  if (text === '' || /^\+\d+ more$/.test(text)) return null
  const tagPattern = /^\[(typecheck|architecture|mutation|slop|lint|test|format)\]/
  const [, path, message] = /^(.*?):(?:\d+:){0,2}\s+(.+)$/.exec(text) ?? ['', '', text]
  const tag = tagPattern.exec(text) ?? tagPattern.exec(message)
  if (tag !== null) return tag[1]
  const testDiagnostic = /^(?:test .+ failed|test suite failed to run)|\bAssertionError:|\bfailed: (?:assert|expected:)/i
  const story = /\.stories\.[^.]+$/.test(path)
  return story || testDiagnostic.test(message) ? 'test' : fallback
}

/** Associates the visible findings in the latest project record with configured tools by kind. */
export function toolHealth(toolchain: ToolchainInfo | null, status: StatusEntry | null): ToolHealthRow[] {
  if (toolchain === null) return []
  const counts = new Map<string, number>()
  if (status?.standing === 'fail') {
    const fallback = toolchain.tools.some((tool) => tool.kind === 'lint') ? 'lint' : 'test'
    for (const line of status.lines) {
      const kind = findingKind(line, fallback)
      if (kind !== null) counts.set(kind, (counts.get(kind) ?? 0) + 1)
    }
  }
  return [
    ...toolchain.tools.map(({ kind, name }): ToolHealthRow => {
      const count = counts.get(kind) ?? 0
      const state = status === null ? 'idle' : status.standing === 'degraded' ? 'skipped' : count > 0 ? 'fail' : 'ok'
      return { kind, name, state, count, hint: null }
    }),
    ...toolchain.missing.map((tool): ToolHealthRow => ({ ...tool, state: 'missing', count: 0 }))
  ]
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function isNumber(value: unknown): value is number {
  return typeof value === 'number' && Number.isFinite(value)
}

function assertRoot(doc: Record<string, unknown>, expectedRoot: string | undefined, command: string): void {
  if (expectedRoot === undefined) return
  const reported = typeof doc.root === 'string' ? doc.root : null
  if (!verifyRootMatch(expectedRoot, reported)) {
    throw new Error(`hookah ${command} root mismatch: expected ${expectedRoot}, got ${reported ?? 'none'}`)
  }
}

/** Reads one versioned `hookah slop --json` report. */
export function parseSlop(text: string, expectedRoot?: string): SlopSummary {
  const doc: unknown = JSON.parse(text)
  const invalid = () => new Error('unexpected `hookah slop` output')
  if (!isRecord(doc)) throw invalid()
  if (doc.v === 2 && doc.schema_version === EVIDENCE_SCHEMA) {
    assertRoot(doc, expectedRoot, 'slop')
    return readEvidence(doc, invalid)
  }
  if (doc.v !== 1 || !isNumber(doc.index)) throw invalid()

  // Older binaries still provide a displayable index during rollout.
  assertRoot(doc, expectedRoot, 'slop')
  return {
    version: 1, legacy: true, index: doc.index, partial: doc.partial === true,
    filesCount: Array.isArray(doc.files) ? doc.files.length : null
  }
}

export function parseSlopBranch(text: string, expectedRoot?: string, target?: BranchTarget): BranchReport {
  const doc: unknown = JSON.parse(text)
  const invalid = () => new Error('unexpected `hookah slop --base` output')
  if (!isRecord(doc)) throw invalid()
  assertRoot(doc, expectedRoot, 'slop --base')
  return readBranch(doc, invalid, target)
}

const STANDINGS: readonly string[] = ['pass', 'degraded', 'fail']

function asStatus(value: unknown): StatusEntry | null {
  if (typeof value !== 'object' || value === null) return null
  const v = value as Record<string, unknown>
  if (typeof v.standing !== 'string' || !STANDINGS.includes(v.standing)) return null
  return {
    phase: typeof v.phase === 'string' ? v.phase : 'edit',
    standing: v.standing as Standing,
    problems: typeof v.problems === 'number' ? v.problems : 0,
    detail: typeof v.detail === 'string' ? v.detail : null,
    atMs: typeof v.at_ms === 'number' ? v.at_ms : 0,
    lines: Array.isArray(v.lines) ? v.lines.filter((l): l is string => typeof l === 'string') : []
  }
}

/** Parses `hookah status --json`. Throws when the text is not that document. */
export function parseStatus(text: string, expectedRoot?: string): ProjectRow[] {
  const doc: unknown = JSON.parse(text)
  if (!isRecord(doc) || doc.v !== 1 || !Array.isArray(doc.projects)) throw new Error('unexpected `hookah status` output')
  assertRoot(doc, expectedRoot, 'status')
  return doc.projects.map((p: { root?: unknown; status?: unknown }) => ({
    root: String(p.root),
    status: asStatus(p.status)
  }))
}

/** The worst standing, the problem count, and the newest time over the recorded projects. */
export function summarize(projects: ProjectRow[]): {
  overall: Standing | null
  problems: number
  atMs: number | null
} {
  const order: Standing[] = ['pass', 'degraded', 'fail']
  let overall: Standing | null = null
  let problems = 0
  let atMs: number | null = null
  for (const { status } of projects) {
    if (status === null) continue
    if (overall === null || order.indexOf(status.standing) > order.indexOf(overall)) overall = status.standing
    problems += status.problems
    if (atMs === null || status.atMs > atMs) atMs = status.atMs
  }
  return { overall, problems, atMs }
}

/** The Orca agent names hookah can set up, mapped to `hookah setup` names. */
const HARNESSES: Record<string, string> = {
  antigravity: 'antigravity',
  claude: 'claude',
  codex: 'codex',
  qoder: 'qoder',
  'qoder-cn': 'qoder',
  kimi: 'kimi',
  opencode: 'opencode',
  zcode: 'zcode'
}

export function harnessFor(agent: string): string | null {
  return HARNESSES[agent] ?? null
}

// ---- running hookah ------------------------------------------------------------------------

const QUICK_MS = 10_000

/** The first non-empty line of a failed run, for a message. */
function reason(r: ExecResult): string {
  if (r.failed !== null) return r.failed
  const line = (r.stderr || r.stdout).split(/\r?\n/).find((l) => l.trim() !== '')
  const text = line?.trim() ?? `exit code ${r.code}`
  return /unrecognized subcommand|unexpected argument/.test(text) ? 'this hookah is too old: update it' : text
}

export type Hookah = ReturnType<typeof hookahClient>

/** A client for the executable at `bin`. */
export function hookahClient(run: Exec, bin: string, options: { verifyRoot?: boolean } = {}) {
  const expected = (dir: string) => options.verifyRoot ? dir : undefined
  return {
    /** The latest recorded status of the projects under `dir`. */
    async status(dir: string): Promise<ProjectRow[]> {
      const r = await run(bin, ['status', '--json', '--root', dir], { cwd: dir, timeoutMs: QUICK_MS })
      if (r.code !== 0) throw new Error(reason(r))
      return parseStatus(r.stdout, expected(dir))
    },
    async toolchain(dir: string): Promise<ToolchainInfo | null> {
      const root = normalizePosixRoot(dir)
      const detectAtRoot = async (args: string[]) => {
        const r = await run(bin, args, { cwd: dir, timeoutMs: QUICK_MS })
        if (r.code !== 0) throw new Error(reason(r))
        const found = parseToolchain(r.stdout)
        return found !== null && normalizePosixRoot(found.project) === root ? found : null
      }
      // Some hookah versions start at the input's parent. A path inside the root
      // makes those versions look for manifests in the root, even if the file is absent.
      return (await detectAtRoot(['detect', dir])) ?? detectAtRoot(['detect', '.hookah.toml'])
    },
    async slop(dir: string, changed: boolean): Promise<SlopSummary | null> {
      const args = changed ? ['slop', '--changed', '--json', '--root', dir] : ['slop', '--json', '--root', dir]
      // Older binaries may not support slop. Keep the rest of the dashboard available.
      try {
        const result = await run(bin, args, { cwd: dir, timeoutMs: QUICK_MS })
        if (result.code !== 0) return null
        return parseSlop(result.stdout, expected(dir))
      } catch (error) {
        console.warn('hookah: cannot read slop summary:', error instanceof Error ? error.message : String(error))
        return null
      }
    },
    async slopBranch(dir: string, base: string, includeUncommitted: boolean): Promise<BranchReport> {
      if (base.trim() === '' || base.startsWith('-')) throw new Error('Enter a valid Git base ref.')
      const args = ['slop', '--base', base, ...(includeUncommitted ? ['--include-uncommitted'] : []),
        '--json', '--root', dir, '--report-limit', '4294967295']
      const result = await run(bin, args, { cwd: dir, timeoutMs: 60_000 })
      if (result.code !== 0) throw new Error(reason(result))
      return parseSlopBranch(result.stdout, expected(dir), { base, includeUncommitted })
    },
    async branchRefs(dir: string): Promise<string[]> {
      const args = ['for-each-ref', '--sort=-committerdate', '--format=%(refname:short)%09%(symref)',
        'refs/heads', 'refs/remotes']
      const result = await run('git', args, { cwd: dir, timeoutMs: QUICK_MS })
      if (result.code !== 0) throw new Error(reason(result))
      return result.stdout.split(/\r?\n/).map((line) => line.split('\t'))
        .filter(([ref, target]) => ref !== '' && target === '').map(([ref]) => ref)
    },
    /** Which harnesses are installed and configured, seen from `dir`. */
    async detect(dir: string): Promise<Detection[]> {
      const r = await run(bin, ['setup', '--detect'], { cwd: dir, timeoutMs: QUICK_MS })
      if (r.code !== 0) throw new Error(reason(r))
      return parseDetect(r.stdout)
    },
    /** Writes the project config of `harness` in `dir`; returns hookah's own report. */
    async setup(dir: string, harness: string): Promise<string> {
      const r = await run(bin, ['setup', harness, '--scope', 'project'], { cwd: dir, timeoutMs: QUICK_MS })
      if (r.code !== 0) throw new Error(reason(r))
      return r.stdout
    },
    /** Checks everything changed in `dir`: static checks, related tests. Exit 1 is a failed check. */
    async check(dir: string, timeoutMs: number): Promise<{ passed: boolean; output: string }> {
      const r = await run(bin, ['check', '--changed', '--root', dir], { cwd: dir, timeoutMs })
      if (r.failed !== null && r.code === null) throw new Error(r.failed)
      if (r.code !== 0 && r.code !== 1) throw new Error(reason(r))
      return { passed: r.code === 0, output: r.stdout }
    }
  }
}

/** The programs to try for the configured command: it, then where the installers put hookah, for
 *  a desktop app whose PATH is short. */
export function candidates(configured: string, env: Record<string, string | undefined>): string[] {
  const list = [configured]
  if (configured === 'hookah') {
    if (env.HOME) list.push(`${env.HOME}/.local/bin/hookah`)
    if (env.LOCALAPPDATA) list.push(`${env.LOCALAPPDATA}\\hookah\\bin\\hookah.exe`)
  }
  return list
}

// ---- what to show --------------------------------------------------------------------------

export type Label = {
  text: string
  tone: 'neutral' | 'success' | 'warning' | 'danger'
  icon: 'check' | 'warning' | 'error' | 'info'
}

/** The status bar label for a summary. */
export function label(s: { overall: Standing | null; problems: number }): Label {
  switch (s.overall) {
    case 'fail':
      return {
        text: `hookah: ${s.problems} ${s.problems === 1 ? 'problem' : 'problems'}`,
        tone: 'danger',
        icon: 'error'
      }
    case 'degraded':
      return { text: 'hookah: skipped', tone: 'warning', icon: 'warning' }
    case 'pass':
      return { text: 'hookah: ok', tone: 'success', icon: 'check' }
    default:
      return { text: 'hookah', tone: 'neutral', icon: 'info' }
  }
}

export type WorktreeDiffSummary = {
  name: string
  branch: string | null
  focused: boolean
  sameProject: boolean
  overall: Standing | null
  problems: number
  statusError: string | null
  diff: SlopDisplay | null
  lines: string[]
}

const TOOLTIP_LIMIT = 256

function tooltipLimit(maxLength: number): number {
  return Number.isNaN(maxLength) ? TOOLTIP_LIMIT : Math.max(0, Math.min(TOOLTIP_LIMIT, Math.floor(maxLength)))
}

export function truncateTooltip(text: string, maxLength = TOOLTIP_LIMIT): string {
  const limit = tooltipLimit(maxLength)
  if (text.length <= limit) return text
  if (limit <= 3) return '.'.repeat(limit)
  return text.slice(0, limit - 3).replace(/[\uD800-\uDBFF]$/, '') + '...'
}

function attention(entry: WorktreeDiffSummary): number {
  if (entry.overall === 'fail') return 2
  if (entry.statusError !== null || entry.overall === 'degraded') return 1
  const { diff } = entry
  return diff !== null && !isEmptyScope(diff) ? 1 : 0
}

function compareEvidence(a: SlopDisplay | null, b: SlopDisplay | null): number {
  const ae = a !== null && !a.legacy ? a.summary : null
  const be = b !== null && !b.legacy ? b.summary : null
  if (ae === null || be === null) return Number(be !== null) - Number(ae !== null)
  return compareSummaries(ae, be)
}

function ordered(entries: WorktreeDiffSummary[]): WorktreeDiffSummary[] {
  return [...entries].sort((a, b) =>
    Number(b.focused) - Number(a.focused) || attention(b) - attention(a) ||
    compareEvidence(a.diff, b.diff) || (b.diff?.filesCount ?? -1) - (a.diff?.filesCount ?? -1) ||
    Number(b.sameProject) - Number(a.sameProject) || a.name.localeCompare(b.name))
}

function singleLine(text: string): string {
  return text.replace(/[\r\n\u2028\u2029]+/g, ' ').trim()
}

const STANDING_LABELS: Record<'pass' | 'degraded' | 'none', readonly [string, string]> = {
  pass: ['ok', 'Passed'],
  degraded: ['skipped', 'Skipped'],
  none: ['unchecked', 'Unchecked']
}

function statusText(entry: WorktreeDiffSummary, compact: boolean): string {
  if (entry.statusError !== null) return compact ? 'status unavailable' : `Status unavailable (${singleLine(entry.statusError)})`
  if (entry.overall === 'fail') {
    const unit = compact ? 'prob' : entry.problems === 1 ? 'problem' : 'problems'
    return `${entry.problems} ${unit}`
  }
  const pair = STANDING_LABELS[entry.overall ?? 'none']
  return compact ? pair[0] : pair[1]
}

function statusAndDiff(entry: WorktreeDiffSummary, compact: boolean): string {
  const diff = entry.diff === null ? (compact ? '' : 'diff unavailable') : formatChangedEvidence(entry.diff, compact ? ' ' : ', ')
  return [statusText(entry, compact), diff].filter(Boolean).join(', ')
}

/** The hover summary fits Orca's tooltip limit even for very long worktree names. */
export function formatStatusTooltip(entries: WorktreeDiffSummary[], maxLength = TOOLTIP_LIMIT, unscanned = 0): string {
  const [first, ...others] = ordered(entries)
  if (first === undefined) return ''

  const limit = tooltipLimit(maxLength)
  const visible = others.filter((entry) => attention(entry) > 0)
  const clean = others.filter((entry) => attention(entry) === 0 && entry.diff?.filesCount === 0).length
  const unknown = others.length - visible.length - clean + unscanned
  const remainder = (shown: number) => {
    const more = visible.length - shown + unknown
    if (more > 0) return `\n+${more + clean} more`
    if (clean === 0) return ''
    return shown === 0
      ? `\n${clean} other ${clean === 1 ? 'worktree' : 'worktrees'} clean`
      : `\n+${clean} clean`
  }

  const prefix = first.focused ? '* ' : ''
  const suffix = `: ${statusAndDiff(first, true)}`
  const nameLimit = limit - prefix.length - suffix.length - remainder(0).length
  if (first.diff?.legacy && nameLimit < 0) {
    return truncateTooltip(`${prefix}${singleLine(first.name)}: ${statusText(first, true)}`, limit)
  }
  const name = truncateTooltip(singleLine(first.name), nameLimit)
  let text = prefix + name + suffix
  let shown = 0
  for (const entry of visible) {
    const line = `\n${singleLine(entry.name)}: ${statusAndDiff(entry, true)}`
    if (text.length + line.length + remainder(shown + 1).length > limit) break
    text += line
    shown++
  }
  return truncateTooltip(text + remainder(shown), limit)
}

export function formatStatusReport(entries: WorktreeDiffSummary[]): string {
  return ordered(entries).flatMap((entry) => {
    const branch = entry.branch === null ? '' : ` (${singleLine(entry.branch)})`
    const heading = `${entry.focused ? '* ' : ''}${singleLine(entry.name)}${branch}: ${statusAndDiff(entry, false)}`
    const lines = entry.overall === 'fail' ? entry.lines.map(singleLine).filter((line) => line && !/^\+\d+ more$/.test(line)) : []
    return [heading, ...lines.slice(0, 2).map((line) => `  ${line}`)]
  }).join('\n')
}
