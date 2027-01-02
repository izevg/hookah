import type { OrcaWorkerApi } from 'orca/worker'
import { exec, type Exec } from '../../hookah'
import type { PluginSettings, UnsupportedWorkspace } from '../../protocol'
import { baseRef } from '../../branch/worktree'
import { errorMessage, isLocalHost, matchesHost, REMOTE_NAVIGATION, type ProjectWorktreeOptions } from '../branch'
import { decideListedFocus, findWorktreeById } from '../focus'
import {
  listWslWorktrees, matchWslWorktree, parseWslMapping, type ServerWorktree, type WslMapping
} from '../../wsl/bridge'
import type { HostCache } from '../../remote/cache'
import { environmentSelector, resolvePairedEnvironmentFocus, resolveRemoteHost } from '../../remote/router'
import { lookupRemoteHost, parseRemoteHostMapping, type RemoteHostMapping } from '../../remote/ssh'

export type Worktree = {
  id: string
  projectId: string | null
  name: string
  branch: string | null
  baseRef: string | null
  path: string
  hostId: string | null
  wslDistro: string | null
  remoteTarget: string | null
  hostKey: string | null
  hostLabel: string | null
  pairedSelector: string | null
}

export type FocusResult =
  | { kind: 'none' }
  | { kind: 'local'; focus: Worktree; list: Worktree[] }
  | { kind: 'wsl'; distro: string; focus: Worktree; list: Worktree[] }
  | { kind: 'remote'; target: string; hostKey: string; focus: Worktree; list: Worktree[] }
  | { kind: 'unsupported'; workspace: UnsupportedWorkspace }

/** Tests replace the process runner. */
export const runner: { exec: Exec } = { exec }

export const UNBRIDGED_REASON =
  'This workspace is on a paired or remote Orca Server. On Windows with WSL, set WSL distribution in Settings. Otherwise run `hookah ui` inside the worktree on that server.'

export function onlyLocal(list: Worktree[]): Worktree[] {
  return list.filter((w) => isLocalHost(w.hostId))
}

function siblingsOf(list: Worktree[], focus: Worktree): Worktree[] {
  if (focus.projectId === null) return [focus]
  return [focus, ...list.filter((w) => w.id !== focus.id && w.projectId === focus.projectId)]
}

function fromServerWorktree(entry: ServerWorktree, hostId: string | null, distro: string): Worktree {
  return {
    ...entry, projectId: entry.repoId ?? entry.projectId, hostId: hostId ?? `wsl:${distro}`, wslDistro: distro,
    remoteTarget: null, hostKey: null, hostLabel: `WSL: ${distro}`, pairedSelector: null
  }
}

function fromRemoteServerWorktree(
  entry: ServerWorktree,
  hostId: string | null,
  target: string,
  hostKey: string,
  hostLabel: string
): Worktree {
  return {
    ...entry, projectId: entry.repoId ?? entry.projectId, hostId: hostId ?? hostKey, wslDistro: null,
    remoteTarget: target, hostKey, hostLabel, pairedSelector: null
  }
}

function attachRemote(w: Worktree, target: string, hostKey: string, hostLabel: string, pairedSelector: string | null): Worktree {
  return { ...w, remoteTarget: target, hostKey, hostLabel, pairedSelector }
}

type WorkspaceInfo = {
  workspaceId: string
  name: string
  branch: string | null
  hostId: string | null
}

type WslFocusResult =
  | { kind: 'wsl'; distro: string; focus: Worktree; list: Worktree[] }
  | { kind: 'not_found'; workspace: UnsupportedWorkspace }
  | { kind: 'error'; workspace: UnsupportedWorkspace }

function pickWslDistro(mapping: WslMapping, hostId: string | null): { distro: string; explicit: boolean } | null {
  if (mapping.error !== null || hostId === 'local') return null
  if (hostId !== null && Object.prototype.hasOwnProperty.call(mapping.byHost, hostId)) {
    return { distro: mapping.byHost[hostId], explicit: true }
  }
  if (hostId !== null && hostId.startsWith('ssh:')) return null
  return mapping.defaultDistro !== null ? { distro: mapping.defaultDistro, explicit: false } : null
}

function remoteWorkspaceInfo(
  remote: Worktree | null,
  ctx: { workspaceId: string; branch: string; displayName: string }
): WorkspaceInfo {
  return {
    workspaceId: ctx.workspaceId,
    name: remote?.name ?? (ctx.displayName || ctx.workspaceId),
    branch: remote?.branch ?? (ctx.branch || null),
    hostId: remote?.hostId ?? null
  }
}

function remoteListForRow(
  remoteWorktrees: Worktree[],
  remoteRow: Worktree,
  target: string,
  hostKey: string,
  hostLabel: string,
  pairedSelector: string | null
): FocusResult {
  const sameHost = remoteWorktrees.filter((w) => w.hostId === remoteRow.hostId)
  const list = siblingsOf(sameHost, remoteRow).map((w) => attachRemote(w, target, hostKey, hostLabel, pairedSelector))
  return { kind: 'remote', target, hostKey, focus: list[0], list }
}

function unsupportedFallback(
  info: WorkspaceInfo,
  fallbackWorkspace: UnsupportedWorkspace | null,
  discoveryError: string | null
): FocusResult {
  if (fallbackWorkspace !== null && discoveryError !== null) {
    return {
      kind: 'unsupported',
      workspace: {
        ...info,
        reason: `${fallbackWorkspace.reason} Remote host discovery also failed: ${discoveryError}`
      }
    }
  }
  if (discoveryError !== null) return { kind: 'unsupported', workspace: { ...info, reason: discoveryError } }
  if (fallbackWorkspace !== null) return { kind: 'unsupported', workspace: fallbackWorkspace }
  return { kind: 'unsupported', workspace: { ...info, reason: UNBRIDGED_REASON } }
}

async function resolveRemoteRow(
  remoteWorktrees: Worktree[],
  remoteRow: Worktree,
  info: WorkspaceInfo,
  remoteMapping: RemoteHostMapping,
  cache: HostCache,
  fallbackWorkspace: UnsupportedWorkspace | null
): Promise<FocusResult> {
  const resolved = await resolveRemoteHost(runner.exec, cache, remoteMapping, info.hostId)
  if (resolved.kind === 'ssh' || resolved.kind === 'environment') {
    const selector = resolved.kind === 'environment' ? environmentSelector(resolved.env) : null
    return remoteListForRow(remoteWorktrees, remoteRow, resolved.target, resolved.hostKey, resolved.hostLabel, selector)
  }
  if (resolved.kind === 'disconnected') return { kind: 'unsupported', workspace: { ...info, reason: resolved.reason } }
  return unsupportedFallback(info, fallbackWorkspace, resolved.kind === 'error' ? resolved.reason : null)
}

async function resolvePairedFocus(
  info: WorkspaceInfo,
  remoteMapping: RemoteHostMapping,
  cache: HostCache,
  fallbackWorkspace: UnsupportedWorkspace | null
): Promise<FocusResult> {
  const paired = await resolvePairedEnvironmentFocus(runner.exec, cache, remoteMapping, info.workspaceId, info.hostId)
  if (paired.kind === 'resolved') {
    const { target, hostKey, hostLabel, focus: matchFocus, siblings } = paired.match
    const focus = fromRemoteServerWorktree(matchFocus, info.hostId, target, hostKey, hostLabel)
    const rest = siblings.map((entry) => fromRemoteServerWorktree(entry, info.hostId, target, hostKey, hostLabel))
    return { kind: 'remote', target, hostKey, focus, list: [focus, ...rest] }
  }
  if (paired.kind === 'diagnostic') return { kind: 'unsupported', workspace: { ...info, reason: paired.reason } }
  return unsupportedFallback(info, fallbackWorkspace, paired.kind === 'discovery_error' ? paired.reason : null)
}

async function resolveNonLocalFocus(
  worktrees: Worktree[],
  ctx: { workspaceId: string; branch: string; displayName: string },
  cfg: PluginSettings,
  cache: HostCache
): Promise<FocusResult> {
  const remoteWorktrees = worktrees.filter((w) => !isLocalHost(w.hostId))
  const remoteRow = findWorktreeById(remoteWorktrees, ctx.workspaceId)
  const info = remoteWorkspaceInfo(remoteRow, ctx)
  const remoteMapping = parseRemoteHostMapping(cfg.remoteHosts)
  const wsl = pickWslDistro(parseWslMapping(cfg.wslDistro), info.hostId)

  let fallbackWorkspace: UnsupportedWorkspace | null = null
  if (wsl !== null) {
    const hasExplicitRemote = remoteRow !== null && info.hostId !== null && lookupRemoteHost(remoteMapping, [info.hostId]) !== null
    if (wsl.explicit || !hasExplicitRemote) {
      const wslResult = await resolveWslFocus(wsl.distro, info)
      if (wslResult.kind === 'wsl') return wslResult
      if (wsl.explicit || wslResult.kind === 'error') return { kind: 'unsupported', workspace: wslResult.workspace }
      fallbackWorkspace = wslResult.workspace
    }
  }
  return remoteRow !== null
    ? resolveRemoteRow(remoteWorktrees, remoteRow, info, remoteMapping, cache, fallbackWorkspace)
    : resolvePairedFocus(info, remoteMapping, cache, fallbackWorkspace)
}

async function resolveWslFocus(distro: string, workspace: WorkspaceInfo): Promise<WslFocusResult> {
  try {
    return await queryWsl(distro, workspace)
  } catch (error) {
    const reason = `Could not query WSL distribution ${distro}: ${errorMessage(error)}`
    return { kind: 'error', workspace: { ...workspace, reason } }
  }
}

async function queryWsl(distro: string, workspace: WorkspaceInfo): Promise<WslFocusResult> {
  const entries = await listWslWorktrees(runner.exec, distro)
  const matched = matchWslWorktree(entries, workspace.workspaceId)
  if (matched === null) {
    return {
      kind: 'not_found',
      workspace: {
        ...workspace,
        reason: `Workspace was not found in WSL distribution ${distro}. Check the WSL distribution setting or map this host with hostId=Distro.`
      }
    }
  }
  const focus = fromServerWorktree(matched.focus, workspace.hostId, distro)
  const siblings = matched.siblings.map((entry) => fromServerWorktree(entry, workspace.hostId, distro))
  return { kind: 'wsl', distro, focus, list: [focus, ...siblings] }
}

export function createDiscovery(orca: OrcaWorkerApi, settings: () => Promise<PluginSettings>, hostCache: HostCache) {
  async function listAllWorkspaces() {
    const { workspaces } = await orca.host.call('workspace.list')
    const worktrees: Worktree[] = workspaces
      .filter((w) => w.kind === 'worktree')
      .map((w) => ({
        id: w.id, projectId: w.projectId ?? null, name: w.name, branch: w.branch,
        baseRef: baseRef(w), path: w.path, hostId: w.hostId ?? null, wslDistro: null,
        remoteTarget: null, hostKey: null, hostLabel: null, pairedSelector: null
      }))
    return { workspaces, worktrees }
  }

  async function focused(
    known?: { workspaces: { id: string; kind: string; hostId: string | null }[]; worktrees: Worktree[] },
    options: ProjectWorktreeOptions = {}
  ): Promise<FocusResult> {
    const ctx = await orca.host.call('workspace.readContext')
    if (ctx === null) return { kind: 'none' }
    const { workspaces, worktrees } = known ?? await listAllWorkspaces()
    const decision = decideListedFocus(workspaces, worktrees, ctx, options.expectedHostId)
    if (decision.kind === 'none') return { kind: 'none' }
    if (decision.kind === 'local') {
      decision.match.baseRef ??= baseRef(ctx)
      return { kind: 'local', focus: decision.match, list: siblingsOf(onlyLocal(worktrees), decision.match) }
    }
    if (options.localOnly) throw new Error(REMOTE_NAVIGATION)
    const resolved = await resolveNonLocalFocus(worktrees, { ...ctx, workspaceId: decision.workspaceId }, await settings(), hostCache)
    if ('focus' in resolved) resolved.focus.baseRef ??= baseRef(ctx)
    return resolved
  }

  async function projectWorktree(id: string, options?: ProjectWorktreeOptions): Promise<Worktree | undefined> {
    const resolved = await focused(undefined, options)
    if (resolved.kind !== 'local' && resolved.kind !== 'wsl' && resolved.kind !== 'remote') return undefined
    const hit = resolved.list.find((w) => w.id === id)
    return hit !== undefined && matchesHost(hit, options?.expectedHostId) ? hit : undefined
  }

  return { listAllWorkspaces, focused, projectWorktree }
}
