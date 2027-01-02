import { candidates, hookahClient, type Hookah } from '../../hookah'
import type { PluginSettings } from '../../protocol'
import type { HostCache } from '../../remote/cache'
import { probeRemoteHookah } from '../../remote/router'
import { wslCandidates, wslExec } from '../../wsl/bridge'
import { runner, type Worktree } from './discovery'

function processEnv(): Record<string, string | undefined> {
  return (globalThis as { process?: { env?: Record<string, string | undefined> } }).process?.env ?? {}
}

export function createClients(settings: () => Promise<PluginSettings>, hostCache: HostCache) {
  async function localHookah(): Promise<Hookah> {
    const configured = (await settings()).hookahPath
    for (const bin of candidates(configured, processEnv())) {
      const probe = await runner.exec(bin, ['--version'], { cwd: '.', timeoutMs: 5000 })
      if (probe.code === 0) return hookahClient(runner.exec, bin)
    }
    throw new Error(`cannot run \`${configured}\`: install hookah or set its path in the plugin settings`)
  }

  async function wslHookah(distro: string): Promise<Hookah> {
    const configured = (await settings()).hookahPath
    const bridged = wslExec(runner.exec, distro)
    for (const bin of wslCandidates(configured)) {
      const probe = await bridged(bin, ['--version'], { cwd: '/', timeoutMs: 5000 })
      if (probe.code === 0) return hookahClient(bridged, bin, { verifyRoot: true })
    }
    throw new Error(`cannot run \`hookah\` in WSL distribution ${distro}: install hookah in WSL or check the WSL distribution setting`)
  }

  async function remoteHookah(target: string, hostKey: string): Promise<Hookah> {
    return probeRemoteHookah(runner.exec, hostCache, target, hostKey, (await settings()).hookahPath)
  }

  function hookahFor(w: Worktree): Promise<Hookah> {
    if (w.wslDistro !== null) return wslHookah(w.wslDistro)
    if (w.remoteTarget !== null) return remoteHookah(w.remoteTarget, w.hostKey ?? w.hostId ?? `ssh:${w.remoteTarget}`)
    return localHookah()
  }

  return { localHookah, hookahFor }
}
