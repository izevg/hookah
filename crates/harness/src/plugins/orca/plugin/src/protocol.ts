// The panel <-> worker contract, plus the shapes both sides share. Types only: no runtime code.

/** How a hookah run ended; `fail` is the worst. */
export type Standing = 'pass' | 'degraded' | 'fail'

/** The latest recorded run of one project (`hookah status --json`, `at_ms` renamed). */
export type StatusEntry = {
  phase: string
  standing: Standing
  problems: number
  detail: string | null
  atMs: number
  lines: string[]
}

export type ProjectRow = { root: string; status: StatusEntry | null }

type Tool = { kind: string; name: string }

export type ToolchainInfo = {
  project: string
  ecosystem: string
  cache: string
  tools: Tool[]
  missing: (Tool & { hint: string })[]
}

export type ToolHealthRow = Tool & {
  state: 'ok' | 'fail' | 'missing' | 'idle' | 'skipped'
  count: number
  hint: string | null
}

export type ExtensiveDebt = {
  structuralExcess: number
  duplicatedLines: number
  reviewSites: number
}

export type EvidenceSummary = ExtensiveDebt & {
  overLimitEntities: number
  findingsCount: number
  partial: boolean
}

export type EvidenceFamily = {
  family: 'structural' | 'duplication' | 'review'
  status: 'complete' | 'empty' | 'disabled' | 'unsupported' | 'incomplete' | 'unavailable'
  reasons: string[]
  extensive: Record<string, number>
  context: Record<string, number | boolean | null>
  summary: string
}

export type SlopFileRow = ExtensiveDebt & {
  path: string
  language: string
  status: 'complete' | 'incomplete' | 'unsupported' | 'not_applicable'
  sloc: number
  maxCc: number
  decisionLoad: number
  findings: number
  isTest: boolean
}

export type SlopEvidence = {
  version: 2
  schemaVersion: '2.0.0-evidence'
  legacy: false
  partial: boolean
  summary: EvidenceSummary
  families: EvidenceFamily[]
  reasons: string[]
  topFiles: SlopFileRow[]
  filesCount: number
  findings: string[]
  findingsCount: number
}

export type LegacySlop = {
  version: 1
  legacy: true
  index: number
  partial: boolean
  filesCount: number | null
}

export type SlopSummary = SlopEvidence | LegacySlop
export type SlopDisplay = Pick<SlopEvidence, 'legacy' | 'summary' | 'partial' | 'filesCount'> | LegacySlop

export type ProjectHealth = ProjectRow & { toolchain: ToolchainInfo | null; health: ToolHealthRow[] }

export type AgentHookRow = { harness: string; scope: 'project' | 'user' | null }

export type UnsupportedWorkspace = {
  workspaceId: string
  name: string
  branch: string | null
  hostId: string | null
  reason: string
}

/** One worktree as the panel shows it. A worktree can hold several projects (a monorepo). */
export type WorktreeRow = {
  workspaceId: string
  name: string
  branch: string | null
  path: string
  hostLabel?: string | null
  /** The worst standing of its projects; null when hookah recorded nothing yet. */
  overall: Standing | null
  problems: number
  /** The newest record time over its projects (ms since the epoch); null when none. */
  atMs: number | null
  /** A `hookah check` started from Orca is running here. */
  running: boolean
  statusError: string | null
  checkError: string | null
  projects: ProjectHealth[]
  agentHooks: AgentHookRow[]
  slop: { overall: SlopSummary | null; changed: SlopSummary | null }
}

export type WorktreeList = {
  worktrees: WorktreeRow[]
  focusedWorkspaceId: string | null
  projectId: string | null
  error: string | null
  unsupportedWorkspace: UnsupportedWorkspace | null
}

export type PluginSettings = {
  hookahPath: string
  setup: 'suggest' | 'auto' | 'off'
  checkTimeoutSeconds: number
  wslDistro: string
  remoteHosts: string
}

declare module 'orca' {
  interface PluginRequests {
    /** Worktrees in the focused project, with dashboard details on the focused row. */
    'hookah.list': { input: { refresh?: boolean } | undefined; output: WorktreeList }
    'hookah.inspect': { input: { workspaceId: string }; output: { worktree: WorktreeRow | null; error: string | null } }
    /** Starts `hookah check --changed` in a worktree. `started` is false when one is running. */
    'hookah.check': { input: { workspaceId: string }; output: { started: boolean; error: string | null } }
    'hookah.setup': { input: { workspaceId: string }; output: { ok: boolean; message: string } }
    'hookah.settings.get': { output: PluginSettings }
    'hookah.settings.set': { input: Partial<PluginSettings>; output: { settings: PluginSettings; error: string | null } }
  }
  interface PluginPanelEvents {
    /** Something changed: ask `hookah.list` again. */
    'hookah.changed': { workspaceId: string | null; focusChanged?: boolean }
  }
}
