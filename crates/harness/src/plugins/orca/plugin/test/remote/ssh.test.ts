// Unit tests for SSH target validation, POSIX quoting, sshExec, and HostCache.
import { assert, test } from 'orca/testing'
import type { Exec } from '../../src/hookah'
import { BINARY_TTL_MS, createHostCache, HOST_LIST_TTL_MS, UNREACHABLE_TTL_MS } from '../../src/remote/cache'
import {
  buildRemoteCommand, createConcurrencyLimiter, DEFAULT_CONTROL_PATH, isValidSshTarget, lookupRemoteHost,
  MAX_SSH_CONCURRENCY, parseRemoteHostMapping, quotePosix, remoteCandidates, sshExec, type SshOptions
} from '../../src/remote/ssh'

type RecordedCall = { file: string; args: string[]; cwd: string; timeoutMs: number }

const SAMPLE_HOSTS = [{
  kind: 'ssh', id: 's1', name: 'box', selector: null, connected: true, connectionStatus: 'connected', platform: 'linux'
}]

const REJECTED_MAPPINGS: readonly [string, string, RegExp][] = [
  ['bare entries without hostId=sshTarget', 'dev@mybox.internal', /hostId=sshTarget/],
  ['local as a mapped hostId', 'local=dev@mybox', /Invalid host ID/],
  ['SSH targets with a leading hyphen', 'ssh:box=-oProxyCommand=evil', /Invalid SSH target/],
  ['SSH targets with a leading hyphen after user@', 'ssh:box=dev@-evil', /Invalid SSH target/],
  ['SSH targets containing shell metacharacters', 'ssh:box=box$(whoami)', /Invalid SSH target/],
  ['SSH targets containing whitespace', 'ssh:box=my box', /Invalid SSH target/],
  ['control characters in raw input', 'ssh:box=mybox\nssh:evil=other', /control characters/],
  ['port 0 in host:port targets', 'ssh:box=prod-box:0', /Invalid SSH target/],
  ['port 65536 in host:port targets', 'ssh:box=prod-box:65536', /Invalid SSH target/],
  ['port above 65535 in host:port targets', 'ssh:box=prod-box:70000', /Invalid SSH target/],
  ['non-numeric port in host:port targets', 'ssh:box=prod-box:abc', /Invalid SSH target/],
  ['multiple colons in SSH targets', 'ssh:box=prod-box:22:22', /Invalid SSH target/],
  ['empty host before :port in SSH targets', 'ssh:box=:2222', /Invalid SSH target/]
]

const REMOTE_PATH = '$HOME/.local/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH'
const VERSION_REMOTE_CMD = `cd '/' && PATH="${REMOTE_PATH}" exec 'hookah' '--version'`
const POSIX_MUX_ARGS = ['-o', 'ControlMaster=auto', '-o', `ControlPath=${DEFAULT_CONTROL_PATH}`, '-o', 'ControlPersist=60']

async function runRecordedSsh(
  target: string,
  file = 'hookah',
  args: string[] = ['--version'],
  options: { cwd: string; timeoutMs: number } = { cwd: '/', timeoutMs: 5000 },
  sshOptions: SshOptions = { platform: 'linux' }
): Promise<RecordedCall[]> {
  const recorded: RecordedCall[] = []
  const baseExec: Exec = async (bin, argv, opts) => {
    recorded.push({ file: bin, args: argv, cwd: opts.cwd, timeoutMs: opts.timeoutMs })
    return { code: 0, stdout: 'ok\n', stderr: '', failed: null }
  }
  await sshExec(baseExec, target, sshOptions)(file, args, options)
  return recorded
}

function expectedSshArgs(targetArgs: string[], remoteCmd = VERSION_REMOTE_CMD, muxArgs: string[] = POSIX_MUX_ARGS): string[] {
  return ['-o', 'BatchMode=yes', '-o', 'ConnectTimeout=10', ...muxArgs, '-T', ...targetArgs, remoteCmd]
}

async function runBoundedBatch(maxConcurrency: number, count: number) {
  const limit = createConcurrencyLimiter(maxConcurrency)
  let active = 0
  let peak = 0
  const results = await Promise.all(
    Array.from({ length: count }, (_, idx) => limit(async () => {
      active++
      peak = Math.max(peak, active)
      await Promise.resolve()
      await Promise.resolve()
      active--
      return idx
    }))
  )
  return { results, peak, active }
}

test('parseRemoteHostMapping returns empty mapping for whitespace-only input', () => {
  const parsed = parseRemoteHostMapping('   ')

  assert.deepEqual(parsed, { byHost: {}, error: null })
})

test('parseRemoteHostMapping parses comma- and semicolon-separated hostId=sshTarget entries', () => {
  const parsed = parseRemoteHostMapping('ssh:mybox=dev@mybox.internal; runtime:env1=prod-box:22')

  assert.deepEqual(parsed, {
    byHost: { 'ssh:mybox': 'dev@mybox.internal', 'runtime:env1': 'prod-box:22' },
    error: null
  })
})

REJECTED_MAPPINGS.forEach(([label, raw, pattern]) => {
  test(`parseRemoteHostMapping rejects ${label}`, () => {
    const parsed = parseRemoteHostMapping(raw)

    assert.deepEqual(parsed.byHost, {})
    assert.match(String(parsed.error), pattern)
  })
})

test('isValidSshTarget accepts standard user@host and alias forms', () => {
  const valid = [isValidSshTarget('strana-immers'), isValidSshTarget('dev@10.0.0.5'), isValidSshTarget('box_1.internal:22')]

  assert.deepEqual(valid, [true, true, true])
})

test('lookupRemoteHost returns the first matching non-local key', () => {
  const mapping = parseRemoteHostMapping('ssh:box=dev@box.internal, env-1=prod-box')

  const target = lookupRemoteHost(mapping, [null, 'local', 'missing', 'env-1', 'ssh:box'])

  assert.equal(target, 'prod-box')
})

test('quotePosix wraps strings with spaces verbatim in single quotes', () => {
  const quoted = quotePosix('/home/dev/my repo')

  assert.equal(quoted, "'/home/dev/my repo'")
})

test('quotePosix escapes embedded single quotes for POSIX sh', () => {
  const quoted = quotePosix("it's/a'b")

  assert.equal(quoted, "'it'\\''s/a'\\''b'")
})

test('quotePosix neutralizes shell metacharacters inside single quotes', () => {
  const quoted = quotePosix('$(rm -rf /); `id` $HOME')

  assert.equal(quoted, "'$(rm -rf /); `id` $HOME'")
})

test('quotePosix rejects NUL bytes', () => {
  const action = () => quotePosix('bad\0arg')

  assert.throws(action, /NUL bytes/)
})

test('buildRemoteCommand quotes cwd, executable, and arguments separately', () => {
  const cmd = buildRemoteCommand("/home/dev/it's repo", 'hookah', ['status', '--json', '--root', '/home/dev/a b;id'])

  assert.equal(
    cmd,
    `cd '/home/dev/it'\\''s repo' && PATH="${REMOTE_PATH}" exec 'hookah' 'status' '--json' '--root' '/home/dev/a b;id'`
  )
})

test('sshExec on POSIX includes ConnectTimeout=10 and ControlMaster multiplexing args before -T', async () => {
  const recorded = await runRecordedSsh(
    'dev@mybox.internal',
    'hookah',
    ['status', '--root', '/srv/my repo'],
    { cwd: '/srv/my repo', timeoutMs: 8500 },
    { platform: 'darwin' }
  )

  assert.deepEqual(recorded, [{
    file: 'ssh',
    cwd: '.',
    timeoutMs: 8500,
    args: expectedSshArgs(
      ['--', 'dev@mybox.internal'],
      `cd '/srv/my repo' && PATH="${REMOTE_PATH}" exec 'hookah' 'status' '--root' '/srv/my repo'`
    )
  }])
})

test('sshExec on win32 omits ControlMaster, ControlPath, and ControlPersist', async () => {
  const recorded = await runRecordedSsh(
    'dev@mybox.internal',
    'hookah',
    ['--version'],
    { cwd: '/', timeoutMs: 5000 },
    { platform: 'win32' }
  )

  assert.deepEqual(recorded, [{
    file: 'ssh',
    cwd: '.',
    timeoutMs: 5000,
    args: expectedSshArgs(['--', 'dev@mybox.internal'], VERSION_REMOTE_CMD, [])
  }])
})

test('createConcurrencyLimiter bounds 16 simultaneous calls to peak active <= MAX_SSH_CONCURRENCY', async () => {
  const { results, peak, active } = await runBoundedBatch(MAX_SSH_CONCURRENCY, 16)

  assert.equal(peak, MAX_SSH_CONCURRENCY)
  assert.equal(active, 0)
  assert.deepEqual(results, Array.from({ length: 16 }, (_, idx) => idx))
})

test('createConcurrencyLimiter releases its slot when a task rejects so remaining tasks resolve', async () => {
  const limit = createConcurrencyLimiter(MAX_SSH_CONCURRENCY)
  let active = 0
  let peak = 0
  const okTask = (id: number) => limit(async () => {
    active++
    peak = Math.max(peak, active)
    await Promise.resolve()
    active--
    return id
  })
  const failTask = () => limit(async () => {
    active++
    peak = Math.max(peak, active)
    await Promise.resolve()
    active--
    throw new Error('boom')
  })

  const settled = await Promise.allSettled([failTask(), ...Array.from({ length: 15 }, (_, idx) => okTask(idx + 1))])

  assert.equal(peak, MAX_SSH_CONCURRENCY)
  assert.equal(active, 0)
  assert.equal(settled[0].status, 'rejected')
  assert.deepEqual(
    settled.slice(1),
    Array.from({ length: 15 }, (_, idx) => ({ status: 'fulfilled', value: idx + 1 }))
  )
})

test('sshExec passes validated host:port as -p port before -- and host', async () => {
  const recorded = await runRecordedSsh('prod-box:2222')

  assert.deepEqual(recorded, [{ file: 'ssh', cwd: '.', timeoutMs: 5000, args: expectedSshArgs(['-p', '2222', '--', 'prod-box']) }])
  assert.equal(recorded[0].args.includes('prod-box:2222'), false)
})

test('sshExec passes user@host:port as -p port before -- and user@host', async () => {
  const recorded = await runRecordedSsh('dev@prod-box.internal:2222')

  assert.deepEqual(recorded[0].args, expectedSshArgs(['-p', '2222', '--', 'dev@prod-box.internal']))
})

test('sshExec accepts boundary port 1 and passes -p 1 before -- and host', async () => {
  const recorded = await runRecordedSsh('prod-box:1')

  assert.deepEqual(recorded[0].args, expectedSshArgs(['-p', '1', '--', 'prod-box']))
})

test('sshExec accepts boundary port 65535 and passes -p 65535 before -- and host', async () => {
  const recorded = await runRecordedSsh('prod-box:65535')

  assert.deepEqual(recorded[0].args, expectedSshArgs(['-p', '65535', '--', 'prod-box']))
})

test('sshExec rejects an invalid SSH target immediately without invoking exec', () => {
  let called = false
  const baseExec: Exec = async () => {
    called = true
    return { code: 0, stdout: '', stderr: '', failed: null }
  }

  const create = () => sshExec(baseExec, '-oProxyCommand=evil')

  assert.throws(create, /Invalid SSH target/)
  assert.equal(called, false)
})

test('remoteCandidates ignores Windows paths and falls back to hookah', () => {
  const bins = remoteCandidates('C:\\Users\\dev\\AppData\\Local\\hookah\\bin\\hookah.exe')

  assert.deepEqual(bins, ['hookah'])
})

test('remoteCandidates tries an explicit POSIX path before hookah', () => {
  const bins = remoteCandidates('/usr/local/bin/hookah')

  assert.deepEqual(bins, ['/usr/local/bin/hookah', 'hookah'])
})

test('HostCache returns cached host discovery within TTL and expires after HOST_LIST_TTL_MS', () => {
  let clock = 1000
  const cache = createHostCache(() => clock)
  const discovery = { ok: true as const, hosts: SAMPLE_HOSTS }
  cache.setHosts(discovery, cache.generation())

  const before = cache.getHosts()
  clock += HOST_LIST_TTL_MS
  const after = cache.getHosts()

  assert.deepEqual(before, discovery)
  assert.equal(after, undefined)
})

test('HostCache isolates resolved binaries by hostKey, target, and configured path', () => {
  let clock = 1000
  const cache = createHostCache(() => clock)
  cache.setBinary('ssh:a', 'box-1', 'hookah', '/home/a/.local/bin/hookah', cache.generation())

  const hit = cache.getBinary('ssh:a', 'box-1', 'hookah')
  const otherHost = cache.getBinary('ssh:b', 'box-1', 'hookah')
  const otherTarget = cache.getBinary('ssh:a', 'box-2', 'hookah')
  const otherPath = cache.getBinary('ssh:a', 'box-1', '/opt/hookah')
  clock += BINARY_TTL_MS
  const expired = cache.getBinary('ssh:a', 'box-1', 'hookah')

  assert.deepEqual([hit, otherHost, otherTarget, otherPath, expired], ['/home/a/.local/bin/hookah', null, null, null, null])
})

test('HostCache caches unreachable diagnostics by hostKey and target until UNREACHABLE_TTL_MS', () => {
  let clock = 5000
  const cache = createHostCache(() => clock)
  cache.setUnreachable('ssh:slow', 'slow-box', 'Connection timed out', cache.generation())

  const cached = cache.getUnreachable('ssh:slow', 'slow-box')
  const otherTarget = cache.getUnreachable('ssh:slow', 'fast-box')
  clock += UNREACHABLE_TTL_MS
  const after = cache.getUnreachable('ssh:slow', 'slow-box')

  assert.deepEqual([cached, otherTarget, after], ['Connection timed out', null, null])
})

test('HostCache caches environment lookup errors until UNREACHABLE_TTL_MS', () => {
  let clock = 5000
  const cache = createHostCache(() => clock)
  cache.setEnvironmentError('env-offline', 'timed out', cache.generation())

  const cached = cache.getEnvironmentError('env-offline')
  const otherEnv = cache.getEnvironmentError('env-ok')
  clock += UNREACHABLE_TTL_MS
  const after = cache.getEnvironmentError('env-offline')

  assert.deepEqual([cached, otherEnv, after], ['timed out', null, null])
})

test('HostCache clear removes entries and ignores stale generation writes', () => {
  const cache = createHostCache(() => 1000)
  const staleGen = cache.generation()
  cache.setHosts({ ok: true, hosts: SAMPLE_HOSTS }, staleGen)
  cache.setBinary('ssh:a', 'box-1', 'hookah', 'hookah', staleGen)
  cache.setUnreachable('ssh:b', 'box-2', 'timeout', staleGen)
  cache.setEnvironmentError('env-offline', 'timeout', staleGen)

  cache.clear()
  cache.setHosts({ ok: false, error: 'stale error' }, staleGen)
  cache.setBinary('ssh:a', 'box-1', 'hookah', '/stale/hookah', staleGen)
  cache.setUnreachable('ssh:b', 'box-2', 'stale failure', staleGen)
  cache.setEnvironmentError('env-offline', 'stale env failure', staleGen)
  cache.invalidateHost('ssh:a', 'box-1', 'stale drop', staleGen)
  const hosts = cache.getHosts()
  const bin = cache.getBinary('ssh:a', 'box-1', 'hookah')
  const unreachableA = cache.getUnreachable('ssh:a', 'box-1')
  const unreachableB = cache.getUnreachable('ssh:b', 'box-2')
  const envErr = cache.getEnvironmentError('env-offline')

  assert.deepEqual([hosts, bin, unreachableA, unreachableB, envErr], [undefined, null, null, null, null])
})

test('HostCache invalidateHost clears cached binaries for that target and marks it unreachable', () => {
  const cache = createHostCache(() => 1000)
  const gen = cache.generation()
  cache.setBinary('ssh:a', 'box-1', 'hookah', '/usr/bin/hookah', gen)
  cache.setBinary('ssh:a', 'box-2', 'hookah', '/usr/bin/hookah', gen)

  cache.invalidateHost('ssh:a', 'box-1', 'Connection lost', gen)
  const droppedBin = cache.getBinary('ssh:a', 'box-1', 'hookah')
  const droppedReason = cache.getUnreachable('ssh:a', 'box-1')
  const siblingBin = cache.getBinary('ssh:a', 'box-2', 'hookah')

  assert.deepEqual([droppedBin, droppedReason, siblingBin], [null, 'Connection lost', '/usr/bin/hookah'])
})

test('HostCache clearUnreachable clears negative entries without wiping valid hosts or binaries', () => {
  const cache = createHostCache(() => 1000)
  const gen = cache.generation()
  const discovery = { ok: true as const, hosts: SAMPLE_HOSTS }
  cache.setHosts(discovery, gen)
  cache.setBinary('ssh:a', 'box-1', 'hookah', '/usr/bin/hookah', gen)
  cache.setUnreachable('ssh:b', 'box-2', 'Connection timed out', gen)
  cache.setEnvironmentError('env-offline', 'timed out', gen)

  cache.clearUnreachable()

  assert.deepEqual(
    [cache.getHosts(), cache.getBinary('ssh:a', 'box-1', 'hookah'), cache.getUnreachable('ssh:b', 'box-2'), cache.getEnvironmentError('env-offline')],
    [discovery, '/usr/bin/hookah', null, null]
  )
})

test('HostCache limitFor returns a persistent per-target limiter across clear', () => {
  const cache = createHostCache(() => 1000, 'linux')
  const before = cache.limitFor('box-1')
  const other = cache.limitFor('box-2')

  cache.clear()
  const after = cache.limitFor('box-1')

  assert.equal(after, before)
  assert.notEqual(before, other)
})
