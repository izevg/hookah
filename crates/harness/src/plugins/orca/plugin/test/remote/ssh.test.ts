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
  assert.match(parsed.error ?? '', pattern)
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

test('HostCache returns cached hosts within TTL and expires after HOST_LIST_TTL_MS', () => {
  let clock = 1000
  const cache = createHostCache(() => clock)
  const hosts = [{ kind: 'ssh', id: 's1', name: 'box', selector: null, connected: true, connectionStatus: 'connected', platform: 'linux' }]
  cache.setHosts(hosts)

  const before = cache.getHosts()
  clock += HOST_LIST_TTL_MS
  const after = cache.getHosts()

  assert.deepEqual(before, hosts)
  assert.equal(after, undefined)
})

test('HostCache isolates resolved binaries by hostKey and configured path', () => {
  let clock = 1000
  const cache = createHostCache(() => clock)
  cache.setBinary('ssh:a', 'hookah', '/home/a/.local/bin/hookah')

  const hit = cache.getBinary('ssh:a', 'hookah')
  const otherHost = cache.getBinary('ssh:b', 'hookah')
  const otherPath = cache.getBinary('ssh:a', '/opt/hookah')
  clock += BINARY_TTL_MS
  const expired = cache.getBinary('ssh:a', 'hookah')

  assert.deepEqual([hit, otherHost, otherPath, expired], ['/home/a/.local/bin/hookah', null, null, null])
})

test('HostCache caches unreachable diagnostics until UNREACHABLE_TTL_MS expires', () => {
  let clock = 5000
  const cache = createHostCache(() => clock)
  cache.setUnreachable('ssh:slow', 'Connection timed out')

  const cached = cache.getUnreachable('ssh:slow')
  clock += UNREACHABLE_TTL_MS
  const after = cache.getUnreachable('ssh:slow')

  assert.deepEqual([cached, after], ['Connection timed out', null])
})

test('HostCache clear removes hosts, binaries, and unreachable entries', () => {
  const cache = createHostCache(() => 1000)
  cache.setHosts([{ kind: 'ssh', id: 's1', name: 'box', selector: null, connected: true, connectionStatus: 'connected', platform: 'linux' }])
  cache.setBinary('ssh:a', 'hookah', 'hookah')
  cache.setUnreachable('ssh:b', 'timeout')

  cache.clear()

  assert.deepEqual([cache.getHosts(), cache.getBinary('ssh:a', 'hookah'), cache.getUnreachable('ssh:b')], [undefined, null, null])
})
