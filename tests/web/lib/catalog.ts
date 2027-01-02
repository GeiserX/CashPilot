// The real catalog: every service entry under services/.
import { readdirSync, readFileSync } from 'node:fs';

const ROOT = new URL('../../../services/', import.meta.url);

export const catalog: any[] = readdirSync(ROOT, { withFileTypes: true })
  .filter(dir => dir.isDirectory() && !dir.name.startsWith('_'))
  .flatMap(dir => readdirSync(new URL(`${dir.name}/`, ROOT))
    .filter(file => file.endsWith('.yml') && !file.startsWith('_'))
    .map(file => Bun.YAML.parse(readFileSync(new URL(`${dir.name}/${file}`, ROOT), 'utf8'))));
if (!catalog.length) throw new Error('services/ holds no entry');
