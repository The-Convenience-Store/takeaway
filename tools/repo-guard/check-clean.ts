// Fails if a file in the repo (tracked, or new and not ignored) or the git history holds anything
// that shouldn't leave this machine: secrets, tokens, secret files, account details, personal
// emails, local paths, or a commit email that isn't noreply or @localhost. History means every diff,
// merge commits included, every commit message and every file name ever committed.
// Generic: no repo-specific paths.
// Run before any push: pnpm check:clean   (--no-local-values where no *.local.json exists, like CI)
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync, statSync } from 'node:fs';
import { basename } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = execFileSync('git', ['rev-parse', '--show-toplevel'], { cwd: fileURLToPath(new URL('.', import.meta.url)), encoding: 'utf8' }).trim() + '/';
const git = (args: string[]) => execFileSync('git', args, { cwd: ROOT, encoding: 'utf8', maxBuffer: 256 * 1024 * 1024 });
const problems: string[] = [];

// The ignored local files are JSON or wrangler's JSONC (comments, trailing commas).
const parseJsonc = (text: string): unknown => {
  let out = '';
  for (let i = 0; i < text.length; i++) {
    const quoted = text[i] === '"' ? /^"(?:[^"\\]|\\.)*"/.exec(text.slice(i)) : null;
    if (quoted) {
      out += quoted[0];
      i += quoted[0].length - 1;
    } else if (text.startsWith('//', i)) {
      const end = text.indexOf('\n', i);
      i = (end === -1 ? text.length : end) - 1;
    } else if (text.startsWith('/*', i)) {
      const end = text.indexOf('*/', i + 2);
      i = end === -1 ? text.length : end + 1;
    } else {
      out += text[i];
    }
  }
  return JSON.parse(out.replace(/,(\s*[}\]])/g, '$1'));
};

// 1. Exact values from the ignored *.local.json(c) files (account id, subdomain, resource ids…).
const localFiles = git(['ls-files', '--others', '--ignored', '--exclude-standard', '--directory']) // ignored folders fold to one line
  .split('\n')
  .filter((f) => /\.local\.jsonc?$/.test(f) && !f.includes('node_modules/'));
if (!localFiles.length && !process.argv.includes('--no-local-values')) {
  console.log('CANNOT CHECK: no *.local.json here, so account details can’t be looked for. Pass --no-local-values to run without them.');
  process.exit(2);
}
const flatten = (v: unknown): string[] =>
  typeof v === 'string' ? [v] : v && typeof v === 'object' ? Object.values(v).flatMap(flatten) : [];
// A wrangler *.local.jsonc is a whole config. Only what its committed *.example.jsonc lacks is
// an account value, less the public token audience, model choice and endpoint.
const PUBLIC_KEYS = new Set(['AUDIENCE', 'LLM_MODEL', 'LLM_BASE_URL']);
const accountValues = (path: string): string[] => {
  const walk = (v: unknown, key = ''): string[] =>
    typeof v === 'string' ? (PUBLIC_KEYS.has(key) ? [] : [v]) : v && typeof v === 'object' ? Object.entries(v).flatMap(([k, x]) => walk(x, k)) : [];
  const text = readFileSync(path, 'utf8');
  if (!path.endsWith('.jsonc')) return flatten(JSON.parse(text));
  const example = path.replace(/\.local\.jsonc$/, '.example.jsonc');
  const known = existsSync(example) ? readFileSync(example, 'utf8') : '';
  return walk(parseJsonc(text)).filter((v) => !known.includes(JSON.stringify(v)));
};
const exact = [...new Set(localFiles.flatMap((f) => accountValues(`${ROOT}${f}`)))].filter((v) => v.length >= 6);

// 2. Secret shapes. Written so the patterns can't match their own source line.
// Allowed email domains: the reserved example.com, example.org and example.net, .invalid,
// the company's own, GitHub noreply, localhost.
const ALLOWED_EMAIL = /^(?:[a-z0-9-]+\.)*(?:example\.(?:com|org|net)|theconveniencestore\.ai|users\.noreply\.github\.com)$|\.invalid$|^localhost$/i;
const RETINA = /^[23]x\.(?:png|jpe?g|gif|webp|avif|svg|icns|ico|pdf)$/i;
// A licence text is someone else's wording, so it can't carry a marker, and its copyright line often has the author's email.
// THIRD_PARTY_LICENSES.md collects other projects' copyright lines; a partial diff of it can't show its markers.
const LICENCE_FILE = /^(?:THIRD_PARTY_LICEN[SC]ES\.md|(?:LICEN[SC]E|NOTICE|COPYING)(?:[.-].*)?|OFL\.txt)$/i;
const PLACEHOLDER_PERSON = /^(user|username|name|me|you|alice|bob|jane|john|someone|example|test|tester|runner)$/i;
/** Real ids and keys use many different characters. 'ffff…' and '0000…0001' in tests don't. */
const varied = (hex: string) => new Set(hex.toLowerCase()).size >= 6;
const patterns: [string, (line: string) => boolean][] = [
  // Not an email: the user part of a URL, as in scheme://user:pass@host, or an icon file name like 128x128@2x.png.
  ['email address', (l) => [...l.matchAll(/[A-Za-z0-9._%+-]+@([A-Za-z0-9.-]+\.[A-Za-z]{2,}|localhost)\b/g)].some((m) => !ALLOWED_EMAIL.test(m[1] ?? '') && !RETINA.test(m[1] ?? '') && !/:\/\/[^\s/@]*$/.test(l.slice(0, m.index)))],
  // A real home folder. Case matters, so a URL path like /v1/users/me is not one, and neither is a made-up person.
  ['local path', (l) => [...l.matchAll(/\/(?:Users|home)\/([A-Za-z][A-Za-z0-9._-]*)|[A-Za-z]:\\{1,2}[Uu]sers\\{1,2}([A-Za-z][A-Za-z0-9._-]*)/g)].some((m) => !PLACEHOLDER_PERSON.test(m[1] ?? m[2] ?? ''))],
  ['private key', (l) => /-----BEGIN [A-Z ]*PRIVATE KEY-----|"d"\s*:\s*"[A-Za-z0-9_-]{30,}"/.test(l)],
  ['live or real-looking API key', (l) => /dodo_(?:live)_|dodo_test_[A-Za-z0-9]{16,}|sk_(?:live)_|AKIA[0-9A-Z]{16}|ghp_[A-Za-z0-9]{30,}|github_(?:pat)_/.test(l)],
  ['Cloudflare global API key', (l) => /(?<![0-9a-f])[0-9a-f]{37}(?![0-9a-f])/.test(l)],
  // Account and resource ids are 32 hex characters. Wrangler's generated types carry a 32-hex "(hash: …)".
  ['32-hex id (account or resource id?)', (l) => !l.includes('(hash: ') && (l.match(/(?<![0-9a-fA-F])[0-9a-f]{32}(?![0-9a-fA-F])/g) ?? []).some(varied)],
  // Cloudflare's generated runtime types document hash formats with public "@example" values. A JSON
  // field named sha256 holding exactly 64 hex characters is a file checksum (JSON can't carry a marker).
  ['hex secret', (l) => !/^[-+ ]?\s*\*\s*@example\b/.test(l) && !/^[-+ ]?\s*"sha256"\s*:\s*"[0-9a-f]{64}",?\s*$/.test(l) && (l.match(/(?<![0-9a-fA-F])[0-9a-fA-F]{48,}(?![0-9a-fA-F])/g) ?? []).some(varied)],
  ['workers.dev host with a subdomain', (l) => /[a-z0-9-]+\.[a-z0-9-]+\.workers\.dev/i.test(l)],
  ['real-looking database or namespace id', (l) => /(database_id|namespace_id)"?\s*[:=]\s*"?[0-9a-f]{8}-?[0-9a-f]{4}/i.test(l)],
];
const entropy = (t: string) => {
  const counts = new Map<string, number>();
  for (const c of t) counts.set(c, (counts.get(c) ?? 0) + 1);
  return [...counts.values()].reduce((h, n) => h - (n / t.length) * Math.log2(n / t.length), 0);
};
const count = (t: string, chars: string) => [...t].filter((c) => chars.includes(c)).length;
/**
 * API tokens (Cloudflare's are 40 mixed characters), webhook secrets and other random-looking strings.
 * URL paths (two or more '/') and joined identifiers (four or more '_' or '-') are skipped: random
 * tokens rarely have that many separators.
 */
const highEntropy = (line: string) =>
  (line.match(/[A-Za-z0-9_\-+/=]{32,}/g) ?? []).some(
    (t) =>
      !t.startsWith('TEST_') && count(t, '/') < 2 && count(t, '_-') < 4 &&
      /[a-z]/.test(t) && /[A-Z]/.test(t) && /[0-9]/.test(t) && entropy(t) >= 4.2,
  );

const seen = new Map<string, string[]>();
function scanLine(line: string): string[] {
  let found = seen.get(line);
  if (!found) {
    found = [];
    for (const v of exact) if (line.includes(v)) found.push('account detail');
    // The same marker gitleaks reads: this line was looked at and is a fixture. Account details above are never excused.
    if (!line.includes('gitleaks:allow')) {
      for (const [what, test] of patterns) if (test(line)) found.push(what);
      if (highEntropy(line)) found.push('high-entropy string (token or secret?)');
    }
    seen.set(line, found);
  }
  return found;
}
// Markers for a fixture that spans lines, such as a test key's body. Built in two parts so this
// file doesn't mark itself.
const START = 'check-clean:allow' + '-start';
const END = 'check-clean:allow' + '-end';
/**
 * Between a START line (which must say why) and an END line, only account details are looked for.
 * A start with no reason, or with no end before the next file, is itself a finding, so a marker
 * can't quietly switch the scan off.
 */
let allowedLines = 0;
function scan(text: string, where: string): string[] {
  const out: string[] = [];
  let open = 0; // line number of an unclosed start
  let licence = LICENCE_FILE.test(basename(where));
  text.split('\n').forEach((line, i) => {
    if (line.startsWith('diff --git ')) {
      licence = LICENCE_FILE.test(basename(line));
      if (open) out.push(`${where}:${open} ${START} with no ${END}`);
      open = 0;
    }
    if (line.includes(END)) {
      open = 0;
      return;
    }
    const at = line.indexOf(START);
    if (at >= 0) {
      if (!/[A-Za-z]{3}/.test(line.slice(at + START.length))) out.push(`${where}:${i + 1} ${START} with no reason`);
      open = i + 1;
      return;
    }
    if (open) {
      allowedLines++;
      for (const v of exact) if (line.includes(v)) out.push(`${where}:${i + 1} account detail`);
      return;
    }
    for (const what of scanLine(line)) if (!(licence && what === 'email address')) out.push(`${where}:${i + 1} ${what}`);
  });
  if (open) out.push(`${where}:${open} ${START} with no ${END}`);
  return out;
}

// 3. Files that hold secrets by their nature, unless they're the empty examples.
// Also ignored-by-design files (*.local.json[c]). A .gitleaksignore is checked separately, below.
const SECRET_FILE =
  /^(\.env(\..+)?|\.dev\.vars(\..+)?|\.npmrc|default\.toml|google-services\.json|GoogleService-Info\.plist)$|\.(pem|key|p8|p12|pfx|jks|keystore|mobileprovision|env)$|\.local\.jsonc?$/;
const EXAMPLE = /^(\.env\.example|\.dev\.vars\.example)$/;
const secretFile = (f: string) => SECRET_FILE.test(basename(f)) && !EXAMPLE.test(basename(f));

const isFile = (f: string) => {
  try {
    return statSync(`${ROOT}${f}`).isFile();
  } catch {
    return false;
  }
};
const files = [...git(['ls-files']).split('\n'), ...git(['ls-files', '--others', '--exclude-standard']).split('\n')].filter((f) => f && isFile(f));
// Lockfiles are full of checksums, which look random by design. Their names are still checked.
const LOCKFILE_NAMES = ['pnpm-lock.yaml', 'package-lock.json', 'npm-shrinkwrap.json', 'yarn.lock', 'bun.lock', 'Cargo.lock', 'poetry.lock', 'uv.lock', 'Gemfile.lock', 'composer.lock', 'go.sum', 'Podfile.lock'];
const LOCKFILE = { test: (name: string) => LOCKFILE_NAMES.includes(name) };
/** A .gitleaksignore silences the scan, so every entry needs a comment right above it saying why. */
const unexplainedIgnores = (text: string) => text.split('\n').filter((line, i, all) => line.trim() && !line.startsWith('#') && !(all[i - 1] ?? '').startsWith('#')).length;
for (const f of files) {
  if (secretFile(f)) problems.push(`${f} secret file`);
  if (LOCKFILE.test(basename(f))) continue;
  const bytes = readFileSync(`${ROOT}${f}`);
  // Binary files (a NUL in the first 8 KB, as git judges it) hold no readable text to scan. gitleaks still reads them.
  if (bytes.subarray(0, 8192).includes(0)) continue;
  const text = bytes.toString('utf8');
  if (basename(f) === '.gitleaksignore') {
    const n = unexplainedIgnores(text);
    if (n) problems.push(`${f} has ${n} entr${n === 1 ? 'y' : 'ies'} with no comment above saying why`);
    continue;
  }
  problems.push(...scan(text, f));
}

// 4. Commit identities: only noreply or @localhost. The email itself isn't printed.
const emails = [...new Set(git(['log', '--all', '--format=%ae%n%ce']).split('\n').filter(Boolean))];
const badEmails = emails.filter((e) => !/(@users\.noreply\.github\.com|@localhost)$/.test(e)).length;
if (badEmails) problems.push(`history: ${badEmails} commit email(s) that aren't noreply or @localhost`);

// 5. History: every diff (merge commits too, with -m), every commit message, every file name ever committed.
const history = [
  // Lockfiles are left out here too, wherever they sit. Git already prints binary files as one line.
  ...scan(git(['log', '--all', '-p', '-m', '--', '.', ...LOCKFILE_NAMES.map((n) => `:(exclude,glob)**/${n}`)]), 'history'),
  ...scan(git(['log', '--all', '--format=%B']), 'commit messages'),
  ...[...new Set(git(['log', '--all', '--name-only', '--format=']).split('\n').filter(Boolean))].filter(secretFile).map((f) => `history: ${f} secret file`),
];
for (const p of problems) console.log(`  ${p}`);
for (const h of history.slice(0, 5)) console.log(`  ${h}`);
if (history.length) console.log(`  history: ${history.length} finding(s) in past commits. Rebuild history before pushing.`);
if (!localFiles.length) console.log('  Note: ran without *.local.json, so account details were not looked for.');
if (allowedLines) console.log(`  Note: ${allowedLines} line(s) sit inside allow markers and were only checked for account details.`);
console.log(problems.length || history.length ? 'NOT CLEAN' : 'CLEAN: no secrets, secret files, account details, personal emails, local paths or stray commit emails');
process.exit(problems.length || history.length ? 1 : 0);
