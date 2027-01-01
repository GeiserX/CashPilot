// What a package of the Desktop screens must be. npm runs its code on the build machine, so
// desktop-frontend.yml runs this file before npm downloads anything:
//   bun tests/desktop/lockfile.ts
import { DESKTOP, json } from './repo';

const LICENCES = ['MIT', 'Apache-2.0', 'MPL-2.0', 'ISC', 'BSD-3-Clause'];

export const lockfile = () => json(`${DESKTOP}frontend/package-lock.json`);

export function lockfileProblems(lock: any): string[] {
  const packages = Object.entries<any>(lock.packages).filter(([name]) => name);
  if (packages.length === 0) return ['the lockfile lists no package'];
  return packages.flatMap(([name, entry]) => [
    ...(entry.resolved?.startsWith('https://registry.npmjs.org/') ? [] : [`${name}: comes from ${entry.resolved}`]),
    ...(entry.integrity?.startsWith('sha512-') ? [] : [`${name}: no SHA-512 hash`]),
    ...(LICENCES.includes(entry.license) ? [] : [`${name}: licence ${entry.license}`]),
    ...(entry.dev || entry.devOptional ? [] : [`${name}: ships with the app`]),
  ]);
}

if (import.meta.main) {
  const problems = lockfileProblems(lockfile());
  console.log(problems.join('\n') || 'The lockfile names only known packages.');
  process.exit(problems.length === 0 ? 0 : 1);
}
