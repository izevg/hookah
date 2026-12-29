import { slopDocument } from '../fixtures/hookah'

export function branchFlags(root: string, base: string, working = false): string[] {
  return ['slop', '--base', base, ...(working ? ['--include-uncommitted'] : []),
    '--json', '--root', root, '--report-limit', '4294967295']
}

export function branchDocument(root: string, base = 'main', working = false) {
  const options = { scope: 'branch' as const, peerUniverse: 'branch' as const, selectedPaths: ['src/app.rs'] }
  const before = slopDocument(root, 2, options)
  const after = slopDocument(root, 5, {
    ...options,
    partial: true,
    findings: ['src/app.rs:2: unchanged declaration', 'src/app.rs:5:7: changed statement'],
    totalFindings: 2
  })
  return {
    v: 2, schema_version: '2.0.0-evidence', scope: 'branch', root, partial: true,
    branch: {
      requested_base: base, resolved_base: base, merge_base: 'abcdef1234567890', target: working ? 'working_tree' : 'head',
      include_uncommitted: working, before, after,
      touched_files: { before: 1, after: 1, shared: 1, added: 0, modified: 1, renamed: 0, deleted: 0 },
      changed_lines: { 'src/app.rs': [[5, 8]] }
    }
  }
}
