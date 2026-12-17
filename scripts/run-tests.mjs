// Explicit test-file enumeration: Node 20's --test does not expand globs,
// and bare discovery would sweep in vendored native/kernel tests.
import { readdirSync } from 'node:fs';
import { spawnSync } from 'node:child_process';
import { join } from 'node:path';

const files = [];
for (const dir of ['test', 'src']) {
  for (const entry of readdirSync(dir, { recursive: true })) {
    const name = String(entry);
    if (name.endsWith('.test.js')) files.push(join(dir, name));
  }
}
files.sort();
if (files.length === 0) { console.error('no test files found'); process.exit(1); }
const result = spawnSync(process.execPath, ['--test', ...files], { stdio: 'inherit' });
process.exit(result.status ?? 1);
