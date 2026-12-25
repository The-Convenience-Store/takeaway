// Tests for the repo guard: account values from *.local.json(c) less what the committed
// *.example.jsonc holds, allow markers, and the refusal when no local files exist.
// Run: node --test tools/repo-guard/guard.test.ts
import { execFileSync, spawnSync } from 'node:child_process';
import { cpSync, mkdirSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import assert from 'node:assert/strict';
import { after, test } from 'node:test';

import { accountValues } from './account-values.ts';

const HERE = fileURLToPath(new URL('.', import.meta.url));

const made: string[] = [];
function tempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  made.push(dir);
  return dir;
}
// Runs whether the tests pass or fail.
after(() => made.forEach((dir) => rmSync(dir, { recursive: true, force: true })));

/** A fresh git repo holding a copy of the guard, with these files committed. */
function repo(files: Record<string, string>, ignored: Record<string, string> = {}): string {
  const dir = tempDir('guard-');
  const git = (...args: string[]) => execFileSync('git', args, { cwd: dir, stdio: 'ignore' });
  git('init', '-q');
  git('config', 'user.email', 'tester@users.noreply.github.com');
  git('config', 'user.name', 'Tester');
  mkdirSync(join(dir, 'tools'), { recursive: true });
  cpSync(HERE, join(dir, 'tools/repo-guard'), { recursive: true });
  writeFileSync(join(dir, '.gitignore'), '*.local.json\n*.local.jsonc\n');
  for (const [path, text] of Object.entries({ ...files, ...ignored })) {
    mkdirSync(join(dir, path, '..'), { recursive: true });
    writeFileSync(join(dir, path), text);
  }
  git('add', '-A');
  git('commit', '-qm', 'fixture');
  return dir;
}

const guard = (dir: string, ...flags: string[]) =>
  spawnSync('node', ['tools/repo-guard/check-clean.ts', ...flags], { cwd: dir, encoding: 'utf8' });

// Built from parts so this file never holds a long hex run itself.
const VARIED_HEX = ['9f3a7c1e5b2d', '4a8f6c0e1d3b', '7a5c9e2f4b6d', '8c0a1e3f5d7b'].join('');

test('account values skip what the example holds, public keys and JSONC comments', () => {
  const dir = tempDir('values-');
  const local = join(dir, 'wrangler.local.jsonc');
  writeFileSync(
    local,
    `{
      // the account
      "account_id": "acct-real-123456",
      "vars": { "AUDIENCE": "public-audience", "NAME": "shared-name" },
    }`,
  );
  writeFileSync(join(dir, 'wrangler.example.jsonc'), '{ "vars": { "NAME": "shared-name" } }');
  assert.deepEqual(accountValues(local), ['acct-real-123456']);
});

test('a checkout without local files refuses unless told to skip account values', () => {
  const dir = repo({ 'README.md': 'hello\n' });
  const refused = guard(dir);
  assert.equal(refused.status, 2);
  assert.match(refused.stdout, /CANNOT CHECK/);
  assert.equal(guard(dir, '--no-local-values').status, 0);
});

test('a long varied hex string fails, and passes only inside allow markers', () => {
  const bare = repo({ 'src/key.txt': `token ${VARIED_HEX}\n` });
  assert.equal(guard(bare, '--no-local-values').status, 1);
  const marked = repo({
    'src/key.txt': `// check-clean:allow-start public test key\ntoken ${VARIED_HEX}\n// check-clean:allow-end\n`,
  });
  assert.equal(guard(marked, '--no-local-values').status, 0);
});

test('an account value from a local file is caught in a committed file', () => {
  const dir = repo(
    { 'src/config.txt': 'uses acct-real-123456 here\n' },
    { 'wrangler.local.json': '{ "account_id": "acct-real-123456" }' },
  );
  const result = guard(dir);
  assert.equal(result.status, 1);
  assert.match(result.stdout, /src\/config\.txt/);
});

test('a hunk header cutting an allowed address short is not an email finding', () => {
  // Git puts the nearest context line in each hunk header, cut at 80 bytes: here mid-domain.
  const contact = `${'reach_the_team_at_this_address_when_it_breaks'.padEnd(50, '_')} = support@takeaway.theconveniencestore.ai`;
  const body = (last: string) => [contact, ...Array.from({ length: 8 }, (_, i) => `  line ${i}`), last, ''].join('\n');
  const dir = repo({ 'notes.txt': body('  last') });
  writeFileSync(join(dir, 'notes.txt'), body('  changed'));
  execFileSync('git', ['commit', '-qam', 'change a line far below'], { cwd: dir });
  const header = execFileSync('git', ['log', '-p', '-1'], { cwd: dir, encoding: 'utf8' })
    .split('\n')
    .find((line) => line.startsWith('@@ '));
  assert.match(header ?? '', /support@takeaway\.th/, 'the fixture must reproduce a cut address');
  assert.doesNotMatch(header ?? '', /theconveniencestore\.ai/);
  const result = guard(dir, '--no-local-values');
  assert.equal(result.status, 0, result.stdout);
});

// Built from parts so this file never holds a personal-looking address itself.
const PERSONAL = ['jane.doe', 'gmail.com'].join('@');

test('a personal address is caught in the tree and, once removed, in history', () => {
  const dir = repo({ 'notes.txt': `write to ${PERSONAL}\n` });
  const inTree = guard(dir, '--no-local-values');
  assert.notEqual(inTree.status, 0);
  assert.match(inTree.stdout, /notes\.txt:1 email address/);
  writeFileSync(join(dir, 'notes.txt'), 'write to the team\n');
  execFileSync('git', ['commit', '-qam', 'remove it'], { cwd: dir });
  const inHistory = guard(dir, '--no-local-values');
  assert.notEqual(inHistory.status, 0);
  assert.doesNotMatch(inHistory.stdout, /notes\.txt:1/);
  assert.match(inHistory.stdout, /history:\d+ email address/);
});

test('a diff marker before a decorator is not an address, a personal one still is', () => {
  // Built from parts so this file's own diff never holds an at sign beside a dotted name.
  const decorator = ['@', 'unittest', '.', 'skipUnless', '(True)'].join('');
  const dir = repo({ 'tests/test_sample.py': 'def test_ok():\n    assert True\n' });
  writeFileSync(join(dir, 'tests/test_sample.py'), `${decorator}\ndef test_ok():\n    assert True\n`);
  execFileSync('git', ['commit', '-qam', 'add the decorator'], { cwd: dir });
  writeFileSync(join(dir, 'tests/test_sample.py'), 'def test_ok():\n    assert True\n');
  execFileSync('git', ['commit', '-qam', 'drop the decorator'], { cwd: dir });
  const history = execFileSync('git', ['log', '-p'], { cwd: dir, encoding: 'utf8' });
  assert.match(history, new RegExp('^[+-]' + decorator.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'), 'm'));
  const clean = guard(dir, '--no-local-values');
  assert.equal(clean.status, 0, clean.stdout);

  writeFileSync(join(dir, 'notes.txt'), `${PERSONAL}\n`);
  execFileSync('git', ['add', 'notes.txt'], { cwd: dir });
  execFileSync('git', ['commit', '-qm', 'add an address'], { cwd: dir });
  writeFileSync(join(dir, 'notes.txt'), 'write to the team\n');
  execFileSync('git', ['commit', '-qam', 'remove it'], { cwd: dir });
  const caught = guard(dir, '--no-local-values');
  assert.notEqual(caught.status, 0);
  assert.match(caught.stdout, /history:\d+ email address/);
});

test('reserved .example and .test addresses are not findings', () => {
  const dir = repo({ 'notes.txt': ['name@group.example', 'name@host.test', ''].join('\n') });
  const result = guard(dir, '--no-local-values');
  assert.equal(result.status, 0, result.stdout);
});

test('a cron schedule in a local wrangler config is not an account value', () => {
  const dir = tempDir('guard-cron-');
  writeFileSync(join(dir, 'wrangler.staging.example.jsonc'), '{ "name": "x" }');
  const local = join(dir, 'wrangler.staging.local.jsonc');
  writeFileSync(local, '{ "name": "x", "account_id": "a1b2c3d4e5f6a7b8", "triggers": { "crons": ["0 * * * *", "*/15 2-4 * * 1,3"] } }');
  assert.deepEqual(accountValues(local), ['a1b2c3d4e5f6a7b8']);
});

test('a run leaves no temp folder behind', { skip: !!process.env.GUARD_NESTED }, () => {
  const tmp = tempDir('nested-');
  const env: NodeJS.ProcessEnv = { ...process.env, TMPDIR: tmp, TMP: tmp, TEMP: tmp, GUARD_NESTED: '1' };
  delete env.NODE_TEST_CONTEXT;
  const run = spawnSync(process.execPath, ['--test', fileURLToPath(import.meta.url)], { env, encoding: 'utf8' });
  assert.equal(run.status, 0, run.stdout);
  assert.deepEqual(readdirSync(tmp), []);
});
