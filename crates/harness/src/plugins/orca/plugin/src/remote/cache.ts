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

export type HostCache = {
  getHosts(): OrcaHost[] | undefined
  setHosts(hosts: OrcaHost[], ttlMs?: number): void
  getBinary(hostKey: string, configuredPath: string): string | null
  setBinary(hostKey: string, configuredPath: string, bin: string): void
  getUnreachable(hostKey: string): string | null
  setUnreachable(hostKey: string, reason: string): void
  clear(): void
}

export const HOST_LIST_TTL_MS = 30_000
export const UNREACHABLE_TTL_MS = 20_000
export const BINARY_TTL_MS = 300_000

type Timed<T> = { value: T; expiresAt: number }

function readFresh<T>(entry: Timed<T> | undefined, now: number): T | undefined {
  return entry !== undefined && now < entry.expiresAt ? entry.value : undefined
}

export function createHostCache(now: () => number = () => Date.now()): HostCache {
  let hosts: Timed<OrcaHost[]> | undefined
  const binaries = new Map<string, Timed<string>>()
  const unreachable = new Map<string, Timed<string>>()

  const binaryKey = (hostKey: string, configuredPath: string) => `${hostKey}\0${configuredPath}`

  return {
    getHosts(): OrcaHost[] | undefined {
      const value = readFresh(hosts, now())
      if (value === undefined) hosts = undefined
      return value
    },
    setHosts(entries: OrcaHost[], ttlMs = HOST_LIST_TTL_MS): void {
      hosts = { value: entries, expiresAt: now() + ttlMs }
    },
    getBinary(hostKey: string, configuredPath: string): string | null {
      const key = binaryKey(hostKey, configuredPath)
      const value = readFresh(binaries.get(key), now())
      if (value === undefined) {
        binaries.delete(key)
        return null
      }
      return value
    },
    setBinary(hostKey: string, configuredPath: string, bin: string): void {
      binaries.set(binaryKey(hostKey, configuredPath), { value: bin, expiresAt: now() + BINARY_TTL_MS })
      unreachable.delete(hostKey)
    },
    getUnreachable(hostKey: string): string | null {
      const value = readFresh(unreachable.get(hostKey), now())
      if (value === undefined) {
        unreachable.delete(hostKey)
        return null
      }
      return value
    },
    setUnreachable(hostKey: string, reason: string): void {
      unreachable.set(hostKey, { value: reason, expiresAt: now() + UNREACHABLE_TTL_MS })
    },
    clear(): void {
      hosts = undefined
      binaries.clear()
      unreachable.clear()
    }
  }
}
