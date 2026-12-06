// Writes extra gitleaks rules for this machine to ~/.config/convenience-store/gitleaks.toml (mode 600),
// never into a repo. Extra terms to look for come on stdin, one per line. It also adds, by itself and
// without printing them: string values from this repo's ignored *.local.json files, this machine's home
// path, and the global git email. Rule ids and descriptions are neutral (local-1, local-2…), so a hit
// never shows the term. Prints counts only.
// Rules already in the file are kept: a rerun adds terms, never drops them. To remove one, edit the file.
// Run: printf '%s\n' '<term>' '<term>' | npx tsx local-rules.ts
import { execFileSync } from 'node:child_process';
import { chmodSync, existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';

const OUT_DIR = `${homedir()}/.config/convenience-store`;
const OUT = `${OUT_DIR}/gitleaks.toml`;
const git = (args: string[], cwd?: string) => {
  try {
    return execFileSync('git', args, { cwd, encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }).trim();
  } catch {
    return '';
  }
};

const fromStdin = readFileSync(0, 'utf8').split('\n').map((w) => w.trim()).filter(Boolean);
if (fromStdin.length === 0) {
  console.error('Nothing on stdin. Pipe in the terms, one per line (see the top of this file).');
  process.exit(1);
}
// Terms from the rules already written (each regex is '''(?i)<escaped term>''').
const existing = existsSync(OUT)
  ? [...readFileSync(OUT, 'utf8').matchAll(/^regex = '''\(\?i\)(.*)'''$/gm)].map((m) => m[1]!.replace(/\\(.)/g, '$1'))
  : [];
const root = git(['rev-parse', '--show-toplevel']);
const flatten = (v: unknown): string[] => (typeof v === 'string' ? [v] : v && typeof v === 'object' ? Object.values(v).flatMap(flatten) : []);
const localValues = git(['ls-files', '--others', '--ignored', '--exclude-standard', '--directory'], root) // relative to the root; ignored folders fold to one line
  .split('\n')
  .filter((f) => f.endsWith('.local.json') && !f.includes('node_modules/'))
  .flatMap((f) => flatten(JSON.parse(readFileSync(`${root}/${f}`, 'utf8'))))
  .filter((v) => v.length >= 8);
const email = git(['config', '--global', 'user.email']);
const words = [...new Set([...existing, ...fromStdin, ...localValues, homedir(), ...(email ? [email] : [])])];

const escape = (w: string) => w.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
const rules = words.map(
  (w, i) => `[[rules]]
id = "local-${i + 1}"
description = "local-${i + 1}"
regex = '''(?i)${escape(w)}'''
keywords = [${JSON.stringify(w.toLowerCase())}]
`,
);
mkdirSync(OUT_DIR, { recursive: true, mode: 0o700 });
chmodSync(OUT_DIR, 0o700);
writeFileSync(OUT, `# Local rules. Never commit this file or its terms, not even hashed.\n[extend]\nuseDefault = true\n\n${rules.join('\n')}`, { mode: 0o600 });
chmodSync(OUT, 0o600);
console.log(`Wrote ${rules.length} local rules (${existing.length} kept, ${fromStdin.length} from stdin, ${localValues.length} account values, home path${email ? ', git email' : ''}).`);
