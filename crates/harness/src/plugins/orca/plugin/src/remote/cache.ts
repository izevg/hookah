// Per-host cache for Orca host discovery, resolved remote hookah paths, and short-lived
// unreachable diagnostics so offline SSH servers do not stall status bar polling.

export type OrcaHost = {
  kind: string
  id: string
  name: string
  selector: string | null
  connected: boolean | null
  connectionStatus: string | null
  platform: string | null
}

export type HostDiscovery =
  | { ok: true; hosts: OrcaHost[] }
  | { ok: false; error: string }

export type HostCache = {
  generation(): number
  getHosts(): HostDiscovery | undefined
  setHosts(discovery: HostDiscovery, generation?: number, ttlMs?: number): void
  getBinary(hostKey: string, target: string, configuredPath: string): string | null
  setBinary(hostKey: string, target: string, configuredPath: string, bin: string, generation?: number): void
  getUnreachable(hostKey: string, target: string): string | null
  setUnreachable(hostKey: string, target: string, reason: string, generation?: number): void
  getEnvironmentError(selector: string): string | null
  setEnvironmentError(selector: string, reason: string, generation?: number): void
  invalidateHost(hostKey: string, target: string, reason: string, generation?: number): void
  clear(): void
}

export const HOST_LIST_TTL_MS = 30_000
export const UNREACHABLE_TTL_MS = 20_000
export const BINARY_TTL_MS = 300_000

type Timed<T> = { value: T; expiresAt: number }

function readFresh<T>(entry: Timed<T> | undefined, now: number): T | undefined {
  return entry !== undefined && now < entry.expiresAt ? entry.value : undefined
}

function readMapFresh(map: Map<string, Timed<string>>, key: string, now: number): string | null {
  const value = readFresh(map.get(key), now)
  if (value === undefined) {
    map.delete(key)
    return null
  }
  return value
}

function hostTargetKey(hostKey: string, target: string): string {
  return `${hostKey}::${target}`
}

function binaryCacheKey(hostKey: string, target: string, configuredPath: string): string {
  return `${hostTargetKey(hostKey, target)}\0${configuredPath}`
}

function envErrorKey(selector: string): string {
  return `env:${selector}`
}

export function createHostCache(now: () => number = () => Date.now()): HostCache {
  let gen = 0
  let hosts: Timed<HostDiscovery> | undefined
  const binaries = new Map<string, Timed<string>>()
  const unreachable = new Map<string, Timed<string>>()

  const setTimed = (map: Map<string, Timed<string>>, key: string, value: string, ttlMs: number, generation: number) => {
    if (generation !== gen) return
    map.set(key, { value, expiresAt: now() + ttlMs })
  }

  return {
    generation: () => gen,
    getHosts(): HostDiscovery | undefined {
      const value = readFresh(hosts, now())
      if (value === undefined) hosts = undefined
      return value
    },
    setHosts(discovery: HostDiscovery, generation = gen, ttlMs = HOST_LIST_TTL_MS): void {
      if (generation !== gen) return
      hosts = { value: discovery, expiresAt: now() + ttlMs }
    },
    getBinary(hostKey: string, target: string, configuredPath: string): string | null {
      return readMapFresh(binaries, binaryCacheKey(hostKey, target, configuredPath), now())
    },
    setBinary(hostKey: string, target: string, configuredPath: string, bin: string, generation = gen): void {
      if (generation !== gen) return
      binaries.set(binaryCacheKey(hostKey, target, configuredPath), { value: bin, expiresAt: now() + BINARY_TTL_MS })
      unreachable.delete(hostTargetKey(hostKey, target))
    },
    getUnreachable(hostKey: string, target: string): string | null {
      return readMapFresh(unreachable, hostTargetKey(hostKey, target), now())
    },
    setUnreachable(hostKey: string, target: string, reason: string, generation = gen): void {
      setTimed(unreachable, hostTargetKey(hostKey, target), reason, UNREACHABLE_TTL_MS, generation)
    },
    getEnvironmentError(selector: string): string | null {
      return readMapFresh(unreachable, envErrorKey(selector), now())
    },
    setEnvironmentError(selector: string, reason: string, generation = gen): void {
      setTimed(unreachable, envErrorKey(selector), reason, UNREACHABLE_TTL_MS, generation)
    },
    invalidateHost(hostKey: string, target: string, reason: string, generation = gen): void {
      if (generation !== gen) return
      const prefix = `${hostTargetKey(hostKey, target)}\0`
      for (const key of [...binaries.keys()]) {
        if (key.startsWith(prefix)) binaries.delete(key)
      }
      setTimed(unreachable, hostTargetKey(hostKey, target), reason, UNREACHABLE_TTL_MS, generation)
    },
    clear(): void {
      gen++
      hosts = undefined
      binaries.clear()
      unreachable.clear()
    }
  }
}
