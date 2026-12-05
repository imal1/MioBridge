import { execFileSync, spawnSync } from 'node:child_process';
import { chmodSync, copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';

const root = resolve(import.meta.dirname, '../../../..');
const packageScript = join(root, 'scripts/package-cli-release.sh');
const installer = join(root, 'scripts/install.sh');
const temporaryRoots = new Set<string>();

function temporary(prefix: string): string {
  const path = mkdtempSync(join(tmpdir(), prefix));
  temporaryRoots.add(path);
  return path;
}

afterEach(() => {
  for (const path of temporaryRoots) rmSync(path, { recursive: true, force: true });
  temporaryRoots.clear();
});

function fixture(options: { readonly setupFails?: boolean } = {}) {
  const dir = temporary('miobridge-release-test-');
  const binaries = join(dir, 'binaries');
  const release = join(dir, 'release');
  mkdirSync(binaries);
  mkdirSync(release);
  const provider = join(dir, 'provider');
  mkdirSync(join(provider, 'artifact'), { recursive: true });
  writeFileSync(join(provider, 'provider.json'), '{"schemaVersion":2,"dashboardVersion":"test","artifactRoot":"artifact","reservedPaths":[]}\n');
  writeFileSync(join(provider, 'artifact', 'index.html'), '<main>MioBridge</main>\n');
  for (const arch of ['x64', 'arm64']) {
    const file = join(binaries, arch);
    writeFileSync(file, [
      '#!/bin/sh',
      'if [ -n "${CLI_CALL_LOG:-}" ]; then printf "%s %s\\n" "$1" "${MIOBRIDGE_VERSION:-}" >> "$CLI_CALL_LOG"; fi',
      ...(options.setupFails ? ['if [ "$1" = setup ]; then echo dependency-download-failed >&2; exit 1; fi'] : []),
      `echo ${arch}-v1`,
      '',
    ].join('\n'));
    chmodSync(file, 0o755);
    const agent = join(binaries, `agent-${arch}`);
    writeFileSync(agent, '#!/bin/sh\necho 1.2.3\n');
    chmodSync(agent, 0o755);
  }
  execFileSync('bash', [packageScript, '1.2.3'], {
    cwd: tmpdir(),
    env: {
      ...process.env,
      MIOBRIDGE_RELEASE_DIR: release,
      MIOBRIDGE_BINARY_X64: join(binaries, 'x64'),
      MIOBRIDGE_BINARY_ARM64: join(binaries, 'arm64'),
      MIOBRIDGE_AGENT_BINARY_X64: join(binaries, 'agent-x64'),
      MIOBRIDGE_AGENT_BINARY_ARM64: join(binaries, 'agent-arm64'),
      MIOBRIDGE_DASHBOARD_PROVIDER_DIR: provider,
    },
  });
  return { dir, release };
}

function fakePlatform(dir: string, machine: string) {
  const bin = join(dir, 'fake-bin');
  mkdirSync(bin);
  const uname = join(bin, 'uname');
  writeFileSync(uname, `#!/bin/sh\ncase "$1" in -s) echo Linux;; -m) echo ${machine};; *) echo Linux;; esac\n`);
  chmodSync(uname, 0o755);
  return `${bin}:${process.env.PATH}`;
}

describe('CLI release distribution', () => {
  it('cleans and rebuilds core before compiling release sources', () => {
    const sandbox = temporary('miobridge-release-clean-');
    const sandboxScript = join(sandbox, 'scripts', 'package-cli-release.sh');
    const coreDir = join(sandbox, 'packages', 'core');
    const log = join(sandbox, 'bun.log');
    const fakeBun = join(sandbox, 'bun');
    const release = join(sandbox, 'release');
    const provider = join(sandbox, 'provider');
    mkdirSync(join(sandbox, 'scripts'), { recursive: true });
    mkdirSync(join(coreDir, 'dist'), { recursive: true });
    mkdirSync(join(coreDir, 'resources'), { recursive: true });
    mkdirSync(join(sandbox, 'packages', 'cli', 'src'), { recursive: true });
    mkdirSync(join(provider, 'artifact'), { recursive: true });
    writeFileSync(join(provider, 'provider.json'), '{"schemaVersion":2,"dashboardVersion":"test","artifactRoot":"artifact","reservedPaths":[]}\n');
    writeFileSync(join(provider, 'artifact', 'index.html'), '<main>MioBridge</main>\n');
    writeFileSync(join(coreDir, 'dist', 'stale.js'), 'stale');
    writeFileSync(join(coreDir, 'resources', 'template.yaml'), 'rules:\n  - MATCH,DIRECT\n');
    writeFileSync(join(sandbox, 'packages', 'cli', 'src', 'main.ts'), 'fixture');
    copyFileSync(packageScript, sandboxScript);
    copyFileSync(installer, join(sandbox, 'scripts', 'install.sh'));
    writeFileSync(fakeBun, [
      '#!/bin/sh',
      'set -eu',
      'printf "%s\\n" "$*" >> "$FAKE_BUN_LOG"',
      'if [ "$1" = run ]; then',
      '  test ! -e "$3/dist/stale.js"',
      '  mkdir -p "$3/dist"',
      '  printf fresh > "$3/dist/index.js"',
      '  exit 0',
      'fi',
      'while [ "$#" -gt 0 ]; do',
      '  if [ "$1" = --outfile ]; then',
      '    shift',
      '    printf "#!/bin/sh\\nexit 0\\n" > "$1"',
      '    chmod 755 "$1"',
      '    exit 0',
      '  fi',
      '  shift',
      'done',
      'exit 1',
      '',
    ].join('\n'));
    chmodSync(fakeBun, 0o755);
    execFileSync('bash', [sandboxScript, '1.2.9'], {
      env: { ...process.env, FAKE_BUN_LOG: log, MIOBRIDGE_BUN_CMD: fakeBun, MIOBRIDGE_RELEASE_DIR: release, MIOBRIDGE_DASHBOARD_PROVIDER_DIR: provider },
    });
    expect(readFileSync(log, 'utf8').trim().split('\n')).toEqual([
      `run --cwd ${coreDir} build`,
      // cpu-features 是 ssh2 的可选原生加速，只在构建机编译过才存在；不 external 的话
      // 在 macOS 上交叉编译会因找不到 cpufeatures.node 直接失败（#51）。
      expect.stringContaining(`build ${join(sandbox, 'packages', 'cli', 'src', 'main.ts')} --compile --target=bun-linux-x64 --external cpu-features`),
      expect.stringContaining(`build ${join(sandbox, 'packages', 'cli', 'src', 'main.ts')} --compile --target=bun-linux-arm64 --external cpu-features`),
      expect.stringContaining(`build ${join(sandbox, 'agent', 'src', 'server.ts')} --compile --target=bun-linux-x64`),
      expect.stringContaining(`build ${join(sandbox, 'agent', 'src', 'server.ts')} --compile --target=bun-linux-arm64`),
    ]);
    expect(readFileSync(join(coreDir, 'dist', 'index.js'), 'utf8')).toBe('fresh');
  });

  it('packages deterministic architecture names, checksums, and executable binaries', () => {
    const { release } = fixture();
    const sums = readFileSync(join(release, 'SHA256SUMS'), 'utf8');
    for (const arch of ['x64', 'arm64']) {
      const archive = `miobridge-1.2.3-linux-${arch}.tar.gz`;
      expect(sums).toContain(archive);
      const listing = execFileSync('tar', ['-tvzf', join(release, archive)], { encoding: 'utf8' });
      const binaryLine = listing.split('\n').find((line) => line.endsWith(' miobridge'));
      expect(binaryLine?.startsWith('-rwx')).toBe(true);
      expect(listing).toContain(' template.yaml');
      expect(statSync(join(release, `miobridge-agent-1.2.3-linux-${arch}.gz`)).size).toBeGreaterThan(0);
    }
    expect(sums).toContain('install.sh');
    expect(sums).toContain('install-agent.sh');
    expect(statSync(join(release, 'install.sh')).mode & 0o111).not.toBe(0);
    expect(statSync(join(release, 'install-agent.sh')).mode & 0o111).not.toBe(0);
  });

  it.each([['x86_64', 'x64'], ['aarch64', 'arm64']])('maps %s and installs from an external cwd', (machine, expected) => {
    const { dir, release } = fixture();
    const installDir = join(dir, 'installed');
    const cwd = join(dir, 'external');
    mkdirSync(cwd);
    const output = execFileSync('sh', [installer, '--version', '1.2.3', '--base-url', `file://${release}`, '--install-dir', installDir, '--no-local-node'], {
      cwd,
      env: { ...process.env, HOME: dir, PATH: fakePlatform(dir, machine) },
      encoding: 'utf8',
    });
    expect(output).toContain('Installing required runtime dependencies through the CLI');
    expect(execFileSync(join(installDir, 'miobridge'), { encoding: 'utf8' }).trim()).toBe(`${expected}-v1`);
    expect(statSync(join(installDir, 'miobridge')).mode & 0o111).not.toBe(0);
    expect(readFileSync(join(dir, '.config/miobridge/dist/dashboard/artifact/index.html'), 'utf8')).toContain('MioBridge');
    expect(readFileSync(join(dir, '.config/miobridge/template.yaml'), 'utf8')).toContain('rules:');
  });

  it('rejects a bad checksum without replacing the installed version', () => {
    const { dir, release } = fixture();
    const installDir = join(dir, 'installed');
    mkdirSync(installDir);
    const binary = join(installDir, 'miobridge');
    writeFileSync(binary, '#!/bin/sh\necho previous\n');
    chmodSync(binary, 0o755);
    writeFileSync(join(release, 'SHA256SUMS'), `0000000000000000000000000000000000000000000000000000000000000000  miobridge-1.2.3-linux-x64.tar.gz\n`);
    const result = spawnSync('sh', [installer, '--version', '1.2.3', '--base-url', `file://${release}`, '--install-dir', installDir, '--skip-setup'], {
      cwd: tmpdir(), env: { ...process.env, PATH: fakePlatform(dir, 'x86_64') }, encoding: 'utf8',
    });
    expect(result.status).not.toBe(0);
    expect(result.stderr).toContain('checksum verification failed');
    expect(execFileSync(binary, { encoding: 'utf8' }).trim()).toBe('previous');
  });

  it('distinguishes a runtime setup failure from the completed CLI installation', () => {
    const { dir, release } = fixture({ setupFails: true });
    const installDir = join(dir, 'installed');
    const result = spawnSync('sh', [installer, '--version', '1.2.3', '--base-url', `file://${release}`, '--install-dir', installDir], {
      env: { ...process.env, HOME: dir, PATH: fakePlatform(dir, 'x86_64') }, encoding: 'utf8',
    });
    expect(result.status).not.toBe(0);
    expect(result.stderr).toContain('dependency-download-failed');
    expect(result.stderr).toContain('MioBridge CLI 1.2.3 is installed, but runtime dependency setup failed.');
    expect(result.stderr).toContain(`Retry with: ${join(installDir, 'miobridge')} setup --yes --local-node`);
    expect(execFileSync(join(installDir, 'miobridge'), { encoding: 'utf8' }).trim()).toBe('x64-v1');
  });

  it.each([[[], true], [['--no-start'], false]])('reconciles existing services before setup failure, respecting %j', (flags, reconcile) => {
    const { dir, release } = fixture({ setupFails: true });
    const installDir = join(dir, 'installed');
    mkdirSync(installDir);
    writeFileSync(join(installDir, 'miobridge'), 'previous release');
    const log = join(dir, 'calls.log');
    const result = spawnSync('sh', [installer, '--version', '1.2.3', '--base-url', `file://${release}`, '--install-dir', installDir, ...flags], {
      env: { ...process.env, HOME: dir, PATH: fakePlatform(dir, 'x86_64'), CLI_CALL_LOG: log }, encoding: 'utf8',
    });
    expect(result.status).not.toBe(0);
    expect(readFileSync(log, 'utf8').trim().split('\n')).toEqual(reconcile ? ['upgrade 1.2.3', 'setup'] : ['setup']);
  });

  it('preserves user config and customized templates while staging the new default', () => {
    const { dir } = fixture();
    const installDir = join(dir, 'installed');
    const configDir = join(dir, '.config/miobridge');
    mkdirSync(installDir);
    mkdirSync(configDir, { recursive: true });
    writeFileSync(join(installDir, 'miobridge'), 'owned');
    writeFileSync(join(installDir, '.miobridge-cli-version'), '1.2.3\n');
    writeFileSync(join(configDir, 'config.yaml'), 'preserve: true\n');
    writeFileSync(join(configDir, 'template.yaml'), 'rules:\n  - DOMAIN,custom.example,DIRECT\n');
    const { release } = fixture();
    execFileSync('sh', [installer, '--version', '1.2.3', '--base-url', `file://${release}`, '--install-dir', installDir, '--skip-setup'], {
      env: { ...process.env, HOME: dir, PATH: fakePlatform(dir, 'x86_64') },
    });
    expect(readFileSync(join(configDir, 'config.yaml'), 'utf8')).toContain('preserve');
    expect(readFileSync(join(configDir, 'template.yaml'), 'utf8')).toContain('custom.example');
    expect(readFileSync(join(configDir, 'template.yaml.new'), 'utf8')).toContain('GEOSITE,cn,DIRECT');
    expect(execFileSync(join(installDir, 'miobridge'), { encoding: 'utf8' }).trim()).toBe('x64-v1');
  });
});
