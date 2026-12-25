// Unit tests for SSH target validation, POSIX quoting, sshExec, and HostCache.
import { assert, test } from 'orca/testing'
import type { Exec } from '../../src/hookah'
import { BINARY_TTL_MS, createHostCache, HOST_LIST_TTL_MS, UNREACHABLE_TTL_MS } from '../../src/remote/cache'
import {
  buildRemoteCommand, isValidSshTarget, lookupRemoteHost, parseRemoteHostMapping, quotePosix, remoteCandidates, sshExec,
  type RemoteHostMapping
} from '../../src/remote/ssh'

function assertRejected(parsed: RemoteHostMapping, pattern: RegExp): void {
  assert.deepEqual(parsed.byHost, {})
  assert.match(String(parsed.error), pattern)
}

const SAMPLE_HOSTS = [{
  kind: 'ssh', id: 's1', name: 'box', selector: null, connected: true, connectionStatus: 'connected', platform: 'linux'
}]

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

test('parseRemoteHostMapping rejects bare entries without hostId=sshTarget', () => {
  const parsed = parseRemoteHostMapping('dev@mybox.internal')

  assertRejected(parsed, /hostId=sshTarget/)
})

test('parseRemoteHostMapping rejects local as a mapped hostId', () => {
  const parsed = parseRemoteHostMapping('local=dev@mybox')

  assertRejected(parsed, /Invalid host ID/)
})

test('parseRemoteHostMapping rejects SSH targets with a leading hyphen', () => {
  const parsed = parseRemoteHostMapping('ssh:box=-oProxyCommand=evil')

  assertRejected(parsed, /Invalid SSH target/)
})

test('parseRemoteHostMapping rejects SSH targets with a leading hyphen after user@', () => {
  const parsed = parseRemoteHostMapping('ssh:box=dev@-evil')

  assertRejected(parsed, /Invalid SSH target/)
})

test('parseRemoteHostMapping rejects SSH targets containing shell metacharacters', () => {
  const parsed = parseRemoteHostMapping('ssh:box=box$(whoami)')

  assertRejected(parsed, /Invalid SSH target/)
})

test('parseRemoteHostMapping rejects SSH targets containing whitespace', () => {
  const parsed = parseRemoteHostMapping('ssh:box=my box')

  assertRejected(parsed, /Invalid SSH target/)
})

test('parseRemoteHostMapping rejects control characters in raw input', () => {
  const parsed = parseRemoteHostMapping('ssh:box=mybox\nssh:evil=other')

  assertRejected(parsed, /control characters/)
})

test('parseRemoteHostMapping rejects port 0 in host:port targets', () => {
  const parsed = parseRemoteHostMapping('ssh:box=prod-box:0')

  assertRejected(parsed, /Invalid SSH target/)
})

test('parseRemoteHostMapping rejects port above 65535 in host:port targets', () => {
  const parsed = parseRemoteHostMapping('ssh:box=prod-box:70000')

  assertRejected(parsed, /Invalid SSH target/)
})

test('parseRemoteHostMapping rejects non-numeric port in host:port targets', () => {
  const parsed = parseRemoteHostMapping('ssh:box=prod-box:abc')

  assertRejected(parsed, /Invalid SSH target/)
})

test('parseRemoteHostMapping rejects multiple colons in SSH targets', () => {
  const parsed = parseRemoteHostMapping('ssh:box=prod-box:22:22')

  assertRejected(parsed, /Invalid SSH target/)
})

test('parseRemoteHostMapping rejects empty host before :port in SSH targets', () => {
  const parsed = parseRemoteHostMapping('ssh:box=:2222')

  assertRejected(parsed, /Invalid SSH target/)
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
    `cd '/home/dev/it'\\''s repo' && PATH="$HOME/.local/bin:$PATH" exec 'hookah' 'status' '--json' '--root' '/home/dev/a b;id'`
  )
})

test('sshExec builds non-interactive BatchMode SSH argv and forwards timeoutMs', async () => {
  const recorded: { file: string; args: string[]; cwd: string; timeoutMs: number }[] = []
  const baseExec: Exec = async (file, args, options) => {
    recorded.push({ file, args, cwd: options.cwd, timeoutMs: options.timeoutMs })
    return { code: 0, stdout: 'ok\n', stderr: '', failed: null }
  }
  const exec = sshExec(baseExec, 'dev@mybox.internal')

  await exec('hookah', ['status', '--root', '/srv/my repo'], { cwd: '/srv/my repo', timeoutMs: 8500 })

  assert.deepEqual(recorded, [{
    file: 'ssh',
    cwd: '.',
    timeoutMs: 8500,
    args: [
      '-o', 'BatchMode=yes', '-o', 'ConnectTimeout=5', '-T', '--', 'dev@mybox.internal',
      `cd '/srv/my repo' && PATH="$HOME/.local/bin:$PATH" exec 'hookah' 'status' '--root' '/srv/my repo'`
    ]
  }])
})

test('sshExec passes validated host:port as -p port before -- and host', async () => {
  const recorded: { file: string; args: string[]; cwd: string; timeoutMs: number }[] = []
  const baseExec: Exec = async (file, args, options) => {
    recorded.push({ file, args, cwd: options.cwd, timeoutMs: options.timeoutMs })
    return { code: 0, stdout: 'ok\n', stderr: '', failed: null }
  }
  const exec = sshExec(baseExec, 'prod-box:2222')

  await exec('hookah', ['--version'], { cwd: '/', timeoutMs: 5000 })

  assert.deepEqual(recorded, [{
    file: 'ssh',
    cwd: '.',
    timeoutMs: 5000,
    args: [
      '-o', 'BatchMode=yes', '-o', 'ConnectTimeout=5', '-T', '-p', '2222', '--', 'prod-box',
      `cd '/' && PATH="$HOME/.local/bin:$PATH" exec 'hookah' '--version'`
    ]
  }])
  assert.equal(recorded[0].args.includes('prod-box:2222'), false)
})

test('sshExec passes user@host:port as -p port before -- and user@host', async () => {
  const recorded: string[][] = []
  const baseExec: Exec = async (_file, args) => {
    recorded.push(args)
    return { code: 0, stdout: 'ok\n', stderr: '', failed: null }
  }
  const exec = sshExec(baseExec, 'dev@prod-box.internal:2222')

  await exec('hookah', ['--version'], { cwd: '/', timeoutMs: 5000 })

  assert.deepEqual(recorded[0], [
    '-o', 'BatchMode=yes', '-o', 'ConnectTimeout=5', '-T', '-p', '2222', '--', 'dev@prod-box.internal',
    `cd '/' && PATH="$HOME/.local/bin:$PATH" exec 'hookah' '--version'`
  ])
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

test('HostCache clear removes entries and ignores stale generation writes', () => {
  const cache = createHostCache(() => 1000)
  const staleGen = cache.generation()
  cache.setHosts({ ok: true, hosts: SAMPLE_HOSTS }, staleGen)
  cache.setBinary('ssh:a', 'box-1', 'hookah', 'hookah', staleGen)
  cache.setUnreachable('ssh:b', 'box-2', 'timeout', staleGen)

  cache.clear()
  cache.setHosts({ ok: false, error: 'stale error' }, staleGen)
  cache.setBinary('ssh:a', 'box-1', 'hookah', '/stale/hookah', staleGen)
  cache.setUnreachable('ssh:b', 'box-2', 'stale failure', staleGen)
  cache.invalidateHost('ssh:a', 'box-1', 'stale drop', staleGen)
  const hosts = cache.getHosts()
  const bin = cache.getBinary('ssh:a', 'box-1', 'hookah')
  const unreachableA = cache.getUnreachable('ssh:a', 'box-1')
  const unreachableB = cache.getUnreachable('ssh:b', 'box-2')

  assert.deepEqual([hosts, bin, unreachableA, unreachableB], [undefined, null, null, null])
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
