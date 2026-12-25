// Per-host cache for Orca host discovery, resolved remote hookah paths, and short-lived
// unreachable diagnostics so offline SSH servers do not stall status bar polling.
import { createConcurrencyLimiter, MAX_SSH_CONCURRENCY, processPlatform, type ConcurrencyLimiter } from './ssh'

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
  limitFor(target: string): ConcurrencyLimiter
  dedupeHosts(load: (generation: number) => Promise<HostDiscovery>): Promise<HostDiscovery>
  dedupeProbe(
    hostKey: string,
    target: string,
    configuredPath: string,
    load: (generation: number) => Promise<string>
  ): Promise<string>
  clearUnreachable(): void
  clear(): void
}

export const HOST_LIST_TTL_MS = 30_000
export const UNREACHABLE_TTL_MS = 20_000
export const BINARY_TTL_MS = 300_000
const WINDOWS_SSH_CONCURRENCY = 2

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

function deleteByPrefix(map: Map<string, Timed<string>>, prefix: string): void {
  for (const key of [...map.keys()]) {
    if (key.startsWith(prefix)) map.delete(key)
  }
}

function getOrCreateLimiter(
  limiters: Map<string, ConcurrencyLimiter>,
  target: string,
  maxConcurrency: number
): ConcurrencyLimiter {
  let limiter = limiters.get(target)
  if (limiter === undefined) {
    limiter = createConcurrencyLimiter(maxConcurrency)
    limiters.set(target, limiter)
  }
  return limiter
}

function dedupeInFlight<K, V>(map: Map<K, Promise<V>>, key: K, load: () => Promise<V>): Promise<V> {
  const existing = map.get(key)
  if (existing !== undefined) return existing
  const promise = load().finally(() => {
    if (map.get(key) === promise) map.delete(key)
  })
  map.set(key, promise)
  return promise
}

export function createHostCache(
  now: () => number = () => Date.now(),
  platform: string = processPlatform()
): HostCache {
  let gen = 0
  let hosts: Timed<HostDiscovery> | undefined
  const binaries = new Map<string, Timed<string>>()
  const unreachable = new Map<string, Timed<string>>()
  const limiters = new Map<string, ConcurrencyLimiter>()
  const inFlightHosts = new Map<number, Promise<HostDiscovery>>()
  const inFlightProbes = new Map<string, Promise<string>>()
  const maxSshConcurrency = platform === 'win32' ? WINDOWS_SSH_CONCURRENCY : MAX_SSH_CONCURRENCY

  const setTimed = (map: Map<string, Timed<string>>, key: string, value: string, ttlMs: number, generation: number) => {
    if (generation === gen) map.set(key, { value, expiresAt: now() + ttlMs })
  }

  return {
    generation: () => gen,
    getHosts: () => {
      const value = readFresh(hosts, now())
      if (value === undefined) hosts = undefined
      return value
    },
    setHosts: (discovery, generation = gen, ttlMs = HOST_LIST_TTL_MS) => {
      if (generation === gen) hosts = { value: discovery, expiresAt: now() + ttlMs }
    },
    getBinary: (hostKey, target, configuredPath) => readMapFresh(binaries, binaryCacheKey(hostKey, target, configuredPath), now()),
    setBinary: (hostKey, target, configuredPath, bin, generation = gen) => {
      if (generation !== gen) return
      binaries.set(binaryCacheKey(hostKey, target, configuredPath), { value: bin, expiresAt: now() + BINARY_TTL_MS })
      unreachable.delete(hostTargetKey(hostKey, target))
    },
    getUnreachable: (hostKey, target) => readMapFresh(unreachable, hostTargetKey(hostKey, target), now()),
    setUnreachable: (hostKey, target, reason, generation = gen) => setTimed(unreachable, hostTargetKey(hostKey, target), reason, UNREACHABLE_TTL_MS, generation),
    getEnvironmentError: (selector) => readMapFresh(unreachable, envErrorKey(selector), now()),
    setEnvironmentError: (selector, reason, generation = gen) => setTimed(unreachable, envErrorKey(selector), reason, UNREACHABLE_TTL_MS, generation),
    invalidateHost: (hostKey, target, reason, generation = gen) => {
      if (generation !== gen) return
      deleteByPrefix(binaries, `${hostTargetKey(hostKey, target)}\0`)
      setTimed(unreachable, hostTargetKey(hostKey, target), reason, UNREACHABLE_TTL_MS, generation)
    },
    limitFor: (target) => getOrCreateLimiter(limiters, target, maxSshConcurrency),
    dedupeHosts: (load) => {
      const generation = gen
      return dedupeInFlight(inFlightHosts, generation, () => load(generation))
    },
    dedupeProbe: (hostKey, target, configuredPath, load) => {
      const generation = gen
      return dedupeInFlight(inFlightProbes, `${generation}\0${binaryCacheKey(hostKey, target, configuredPath)}`, () => load(generation))
    },
    clearUnreachable: () => {
      unreachable.clear()
      if (hosts !== undefined && !hosts.value.ok) hosts = undefined
    },
    clear: () => {
      gen++
      hosts = undefined
      binaries.clear()
      unreachable.clear()
      inFlightHosts.clear()
      inFlightProbes.clear()
    }
  }
}
