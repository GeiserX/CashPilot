// Use the same Renovate installation as the strict validator. Only the
// registry responses and tracked file list are supplied by the test.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFileSync, realpathSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { text } from 'node:stream/consumers';

const dist = dirname(realpathSync(process.argv[2]));
const load = (path) => import(join(dist, path + '.js'));
await (await load('logger/index')).init();
const { GlobalConfig } = await load('config/global');
const { configOptionDefaults } = await load('config-option-defaults.generated');
const { getManagerConfig, mergeChildConfig } = await load('config/index');
const { resolveConfigPresets } = await load('config/presets/index');
const { applyPackageRules } = await load('util/package-rules/index');
const { lookupUpdates } = await load('workers/repository/process/lookup/index');
const { DockerDatasource } = await load('modules/datasource/docker/index');
const { extractAllDependencies } = await load('workers/repository/extract/index');
const { setPlatformScmApi, platformScmImpls } = await load('modules/platform/scm');
const { bumpVersions } = await load('workers/repository/update/branch/bump-versions');
const cache = await load('util/cache/memory/index');
GlobalConfig.set({ localDir: process.cwd(), platform: 'local' });
const raw = JSON.parse(readFileSync('renovate.json'));
const config = mergeChildConfig(
  configOptionDefaults.repoConfig,
  (await resolveConfigPresets(raw, {})).config,
);

const hash = (tag) => 'sha256:' + createHash('sha256').update(tag).digest('hex');
async function lookup(name, currentValue, target, other = []) {
  cache.init();
  const versions = [currentValue, target, ...other, target + '-arm64', target + '-amd64'];
  let calls = 0;
  DockerDatasource.prototype.getReleases = async () => {
    calls++;
    return {
      releases: versions.map((version) => ({ version, releaseTimestamp: '2020-01-01T00:00:00.000Z' })),
    };
  };
  DockerDatasource.prototype.getDigest = async (_, tag) => hash(tag);
  DockerDatasource.prototype.postprocessRelease = async (_, release) => release;
  const dep = await applyPackageRules({
    ...getManagerConfig(config, 'regex'),
    packageName: name,
    depName: name,
    datasource: 'docker',
    currentValue,
    currentDigest: hash(currentValue),
  });
  const { val, err } = await (await lookupUpdates(dep)).unwrap();
  assert.ifError(err);
  assert(
    calls > 0 && val.updates.some((u) => u.newValue === target && u.newDigest === hash(target)),
    name + ' expected ' + target + ', got ' + JSON.stringify(val.updates),
  );
  assert(!val.updates.some((u) => /-(amd64|arm64)$/.test(u.newValue)));
  console.log(name, currentValue, '->', target, hash(target));
}

await lookup('drumsergio/cashpilot-xmrig', '6.27.0-r2', '6.27.0-r10');
await lookup('drumsergio/cashpilot-anyone', '0.4.11.0-r2', '0.4.11.0-r10');
await lookup('drumsergio/cashpilot-teneo-beacon', '1.2.3-r2', '1.2.3-r10');
await lookup('ghcr.io/proxybasehq/proxybase-cli', 'proxybase-cli-v0.1.60', 'proxybase-cli-v0.1.61');
await lookup('ghcr.io/proxybasehq/proxybase-cli', 'proxybase-cli-v0.1.60', 'proxybase-cli-v0.1.62', [
  'proxybase-cli-v0.1.61',
]);
await lookup('tonistiigi/binfmt', 'qemu-v10.2.3', 'qemu-v10.2.4');
await lookup('bitping/bitpingd', '26.10.9-1', '26.10.9-2');
await lookup('bitping/bitpingd', '26.10.9-1', '26.11.10-2');
await lookup('bitping/bitpingd', '26.10.9-2', '26.11.10-10');

// A future floating web entry may only refresh its Desktop digest. Tag
// upgrades must change the upstream definition in the same review.
for (const updateType of ['digest', 'patch', 'minor', 'major']) {
  const rule = await applyPackageRules({
    ...getManagerConfig(config, 'regex'),
    packageFile: 'services/_desktop/image-pins.yml',
    datasource: 'docker',
    packageName: 'example/demo',
    updateType,
  });
  assert.equal(rule.enabled, updateType === 'digest');
}

const { files, expected } = JSON.parse(await text(process.stdin));
platformScmImpls.set(
  'local',
  class {
    async getFileList() {
      return files;
    }
  },
);
setPlatformScmApi('local');
const { packageFiles } = await extractAllDependencies(config);
const actual = [];
const upgrades = [];
for (const [manager, manifests] of Object.entries(packageFiles)) {
  for (const { packageFile, deps } of manifests) {
    for (const dep of deps) {
      const rule = await applyPackageRules({ ...getManagerConfig(config, manager), ...dep, packageFile });
      if (rule.enabled === false || rule.skipReason) continue;
      if (!dep.currentDigest && dep.depName !== 'codeswhat/sockguard') continue;
      assert.equal(rule.datasource, 'docker', packageFile);
      actual.push([packageFile, rule.packageName, dep.currentValue, dep.currentDigest ?? '']);
      if (packageFile.startsWith('images/') && manager === 'dockerfile') upgrades.push(rule);
      if (rule.packageName === 'codeswhat/sockguard') assert.equal(rule.dependencyDashboardApproval, true);
      if (rule.packageName === 'alpine' && dep.currentValue === '3.22')
        assert.equal(rule.allowedVersions, '/^3\\.22$/');
    }
  }
}
assert.deepEqual(actual.sort(), expected.sort());
console.log('Verified', actual.length, 'enabled Docker occurrences including socket policy prose');

// Exercise Renovate's branch artifact generator, including duplicate FROMs.
// The files are never written to the checkout.
const revisions = files.filter((f) => /^images\/[^/]+\/REVISION$/.test(f));
assert(revisions.length >= 6);
for (const revision of [...revisions, null]) {
  const group = upgrades.filter(
    (u) => !revision || u.packageFile.replace(/Dockerfile$/, 'REVISION') === revision,
  );
  assert(group.length);
  const branch = {
    ...config,
    upgrades: group,
    updatedPackageFiles: group.map((u) => ({
      type: 'addition',
      path: u.packageFile,
      contents: 'simulated base refresh',
    })),
  };
  await bumpVersions(branch);
  assert.deepEqual(branch.artifactErrors ?? [], []);
  const expectedRevisions = revision ? [revision] : revisions;
  assert.deepEqual(branch.updatedArtifacts.map((a) => a.path).sort(), expectedRevisions.sort());
  for (const { path, contents } of branch.updatedArtifacts) {
    assert.equal(contents.trim(), String(Number(readFileSync(path, 'utf8')) + 1));
  }
}
console.log('Verified single and grouped REVISION increments for', revisions.length, 'release images');
