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

export type RoleEvidenceSummary = {
  files: number
  measuredFiles: number
  structuralExcess: number
  overLimitEntities: number
  duplicatedLines: number
  reviewSites: number
  findingsCount: number
}

export type EvidenceSummary = {
  structuralExcess: number
  overLimitEntities: number
  duplicatedLines: number
  reviewSites: number
  findingsCount: number
  totalFindings: number
  measuredProductionFiles: number
  measuredTestFiles: number
  production: RoleEvidenceSummary
  test: RoleEvidenceSummary
  partial: boolean
}

export type SlopSelection = {
  mode: 'project' | 'changed' | 'path' | 'branch'
  selectedPaths: string[]
  peerUniverse: 'project' | 'local' | 'branch'
  totalFiles: number
  displayedFiles: number
}

export type CloneBucket = {
  role: 'production' | 'test'
  language: string
  status: 'complete' | 'disabled' | 'incomplete_peer' | 'truncated'
  cloneSearchTruncated: boolean
  truncationReason: string | null
  peers: string[]
  unavailablePeers: number[]
  eligibleTokens: number
  eligibleLines: number
  exactTokens: number
  exactLines: number
  parameterizedTokens: number
  parameterizedLines: number
  unionTokens: number
  unionLines: number
}

export type MetricPopulation = {
  excess: number
  over_limit: number
  n: number
  p50: number | null
  p90: number | null
  max: number | null
}

export type DecisionBin = { depth: number; kind: string; count: number }

export type StructuralContext = {
  functions: number
  files: number
  sloc: number
  cc_p50: number | null
  cc_p90: number | null
  cc_max: number | null
  over_limit_fraction: number | null
  excess_per_ksloc: number | null
  metrics: Record<'cc' | 'nesting' | 'arity' | 'function_sloc' | 'file_sloc', MetricPopulation>
  decision_histogram: DecisionBin[]
}

export type DuplicationContext = {
  eligible_lines: number
  eligible_tokens: number
  duplicated_fraction: number | null
  clone_search_truncated: boolean
}

export type ReviewSitesContext = {
  handlers: unknown[]
  placeholders: unknown[]
  suppressions: unknown[]
  comment_spans: unknown[]
  comment_regions: unknown[]
  omitted: number
}

export type ReviewContext = {
  sloc: number
  sites_per_ksloc: number | null
  advisory_comments: number
  sites: ReviewSitesContext
}

export type FamilyStatus = 'complete' | 'empty' | 'disabled' | 'unsupported' | 'incomplete' | 'unavailable'

export type EvidenceFamily =
  | { family: 'structural'; status: FamilyStatus; reasons: string[]; extensive: Record<string, number>; context: StructuralContext; summary: string }
  | { family: 'duplication'; status: FamilyStatus; reasons: string[]; extensive: Record<string, number>; context: DuplicationContext; summary: string }
  | { family: 'review'; status: FamilyStatus; reasons: string[]; extensive: Record<string, number>; context: ReviewContext; summary: string }

export type SlopFileRow = {
  path: string
  language: string | null
  status: 'complete' | 'incomplete' | 'unsupported' | 'not_applicable'
  sloc: number
  maxCc: number | null
  decisionLoad: number
  structuralExcess: number
  duplicatedLines: number
  reviewSites: number
  findings: number
  isTest: boolean
}

export type ExternalAnalyzer = {
  engine: string
  status: 'pass' | 'ok' | 'fail' | 'skipped' | 'timeout' | 'error' | 'unavailable'
  healthScore: number | null
  findingsCount: number
  findings: string[]
  detail: string | null
}

export type SlopEvidence = {
  version: 2
  schemaVersion: '2.0.0-evidence'
  legacy: false
  selection: SlopSelection
  partial: boolean
  summary: EvidenceSummary
  buckets: CloneBucket[]
  families: EvidenceFamily[]
  reasons: string[]
  topFiles: SlopFileRow[]
  filesCount: number
  totalFindings: number
  findingsTruncated: boolean
  findings: string[]
  external: ExternalAnalyzer[]
}

export type LegacySlop = {
  version: 1
  legacy: true
  index: number
  partial: boolean
  filesCount: number | null
}

export type SlopSummary = SlopEvidence | LegacySlop

export type FindingLocation = { path: string; line: number; column: number | null }
export type LineInterval = [start: number, end: number]
export type BranchReport = {
  requestedBase: string
  resolvedBase: string
  mergeBase: string
  target: 'head' | 'working_tree'
  includeUncommitted: boolean
  before: SlopEvidence
  after: SlopEvidence
  changedLines: Record<string, LineInterval[]>
  touchedFiles: Record<'before' | 'after' | 'shared' | 'added' | 'modified' | 'renamed' | 'deleted', number>
}

export type BranchRequest = {
  workspaceId: string
  hostId?: string | null
  includeUncommitted: boolean
  baseOverride?: string | null
  refresh?: boolean
}

export type RefsRequest = {
  workspaceId: string
  hostId?: string | null
}

export type OpenFileRequest = FindingLocation & {
  workspaceId: string
  hostId?: string | null
}

export type BranchResponse = {
  detectedBase: string | null
  baseOverride: string | null
  canOpen: boolean
  report: BranchReport | null
  error: string | null
}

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
  hostId?: string | null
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
    'hookah.slop.branch': { input: BranchRequest; output: BranchResponse }
    'hookah.slop.refs': { input: RefsRequest; output: { refs: string[]; error: string | null } }
    'hookah.openFile': {
      input: OpenFileRequest
      output: { error: string | null }
    }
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
