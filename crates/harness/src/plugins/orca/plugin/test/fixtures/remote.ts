// Shared fixtures for mounted SSH worker tests.
import type { ExecResult } from '../../src/hookah'
import { hookahStubEntries, keyedExec, mountHookahWorker, okResult, sshKey, type TestContext, type WorktreeStub } from './hookah'

export const SSH_HOST_ID = 'ssh:ssh-1792757253897-nn6cdx'
export const OFFLINE_HOST_ID = 'ssh:ssh-offline-1'
export const REMOTE_MAIN = '/srv/repo-a/main'
export const REMOTE_FIX = '/srv/repo-a/fix'
export const LOCAL_PATH = '/local/app'
export const LOCAL_WS = { id: 'local-1', kind: 'worktree', name: 'local-app', projectId: 'loc', path: LOCAL_PATH, branch: 'main', hostId: 'local' }
export const SSH_MAIN_WS = { id: 'rem-1', kind: 'worktree', name: 'main', projectId: 'repo-a', path: REMOTE_MAIN, branch: 'main', hostId: SSH_HOST_ID }
const SSH_FIX_WS = { id: 'rem-2', kind: 'worktree', name: 'fix', projectId: 'repo-a', path: REMOTE_FIX, branch: 'fix', hostId: SSH_HOST_ID }
export const OTHER_HOST_WS = { id: 'other-rem', kind: 'worktree', name: 'other-host', projectId: 'repo-a', path: '/other/repo-a', branch: 'other', hostId: OFFLINE_HOST_ID }
const OFFLINE_WS = { id: 'off-1', kind: 'worktree', name: 'offline-wt', projectId: 'repo-o', path: '/srv/off', branch: 'main', hostId: OFFLINE_HOST_ID }

export const hostsJson = (hosts: unknown[]) => JSON.stringify({ ok: true, result: { hosts } })
export const SSH_ONLINE_HOST = { kind: 'ssh', name: 'strana-immers', id: 'ssh-1792757253897-nn6cdx', selector: '--host ssh:ssh-1792757253897-nn6cdx', connected: true, connectionStatus: 'connected' }
export const SSH_OFFLINE_HOST = { kind: 'ssh', name: 'offline-box', id: 'ssh-offline-1', selector: '--host ssh:ssh-offline-1', connected: false, connectionStatus: 'disconnected' }
const ENV_ONLINE_HOST = { kind: 'environment', name: 'strana-immers', id: 'env-1', platform: 'linux', selector: '--environment strana-immers' }
export const HOSTS_JSON = hostsJson([SSH_ONLINE_HOST, SSH_OFFLINE_HOST, ENV_ONLINE_HOST])

export function remoteTable(target: string, stubs: WorktreeStub[], extra: [string, ExecResult | Promise<ExecResult>][] = []) {
  const keyFor = (cwd: string, file: string, ...args: string[]) => sshKey(target, cwd, file, ...args)
  return new Map<string, ExecResult | Promise<ExecResult>>([
    ['orca host list --json', okResult(HOSTS_JSON)],
    [sshKey(target, '/', 'hookah', '--version'), okResult('hookah 0.7.2\n')],
    ...stubs.flatMap((stub) => hookahStubEntries(keyFor, stub)),
    ...extra
  ])
}

export async function mountRemoteWorker(options: {
  table: Map<string, ExecResult | Promise<ExecResult>>; readContext: TestContext | (() => TestContext)
  workspaces?: unknown[]; settings?: Record<string, string | number>
}) {
  const calls: string[] = []
  const mounted = await mountHookahWorker({
    exec: keyedExec(options.table, calls),
    listing: { workspaces: options.workspaces ?? [LOCAL_WS, SSH_MAIN_WS, SSH_FIX_WS, OTHER_HOST_WS, OFFLINE_WS], truncated: false },
    readContext: options.readContext, settings: options.settings
  })
  return { ...mounted, calls }
}

export async function listOnce(options: Parameters<typeof mountRemoteWorker>[0]) {
  const { worker, host, calls } = await mountRemoteWorker(options)
  const answer = await worker.request('hookah.list')
  await worker.deactivate()
  return { answer, host, calls }
}
