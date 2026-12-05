import { createHash } from 'node:crypto';
import { chmod, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { execFileSync } from 'node:child_process';
import { describe, expect, it, vi } from 'vitest';
import { createNodeSelfMaintenanceAdapters } from '../src/self/nodeAdapters.js';
import { SelfMaintenanceService, type SelfMaintenanceAdapters, type SelfMaintenanceOptions } from '../src/self/service.js';

const archiveData = new TextEncoder().encode('archive');
const binaryData = new TextEncoder().encode('binary');
const digest = createHash('sha256').update(archiveData).digest('hex');

function harness(
  overrides: Partial<SelfMaintenanceAdapters> = {},
  options: Partial<Omit<SelfMaintenanceOptions, 'adapters'>> = {},
) {
  const installed: string[] = [];
  const removed: string[] = [];
  const versions: string[] = [];
  const dashboards: string[] = [];
  const written: string[] = [];
  const adapters: SelfMaintenanceAdapters = {
    platform: async () => ({ os: 'linux', architecture: 'x64', distro: 'test' }),
    latestVersion: async () => 'v1.2.3',
    download: async url => url.endsWith('SHA256SUMS')
      ? new TextEncoder().encode(`${digest}  miobridge-1.2.3-linux-x64.tar.gz\n`)
      : archiveData,
    sha256: async data => createHash('sha256').update(data).digest('hex'),
    extractTarGzipEntry: async () => binaryData,
    installAtomic: async (path, _data, validate) => { await validate(`${path}.tmp`); installed.push(path); },
    installDashboard: async path => { dashboards.push(path); },
    writeFileAtomic: async path => { written.push(path); },
    probeVersion: async () => '1.2.3',
    writeVersion: async (_path, version) => { versions.push(version); },
    remove: async path => { removed.push(path); },
    ...overrides,
  };
  const service = new SelfMaintenanceService({ currentVersion: '1.0.0', executablePath: '/home/user/.local/bin/miobridge', dashboardPath: '/home/user/.config/miobridge/dist/dashboard', configDir: '/home/user/.config/miobridge', adapters, ...options });
  return { service, installed, removed, versions, dashboards, written };
}

describe('CLI self maintenance', () => {
  it('resolves, verifies, validates, and atomically installs the latest release', async () => {
    const latestVersion = vi.fn(async () => 'v1.2.3');
    const { service, installed, versions, dashboards } = harness({ latestVersion });
    await expect(service.upgrade()).resolves.toBe('MioBridge and dashboard upgraded from 1.0.0 to 1.2.3.');
    expect(latestVersion).toHaveBeenCalledWith('imal1/miobridge');
    expect(installed).toEqual(['/home/user/.local/bin/miobridge']);
    expect(dashboards).toEqual(['/home/user/.config/miobridge/dist/dashboard']);
    expect(versions).toEqual(['1.2.3']);
  });

  it('refreshes the release-owned Mihomo template so Clash generation keeps working', async () => {
    const { service, written } = harness();
    await service.upgrade();
    expect(written).toEqual(['/home/user/.config/miobridge/template.yaml']);
  });

  it('finishes the upgrade even when the release has no template entry', async () => {
    const events: string[] = [];
    const { service } = harness({
      extractTarGzipEntry: async (_data, entry) => {
        if (entry === 'template.yaml') throw new Error('Release archive entry not found: template.yaml');
        return binaryData;
      },
    }, { progress: message => events.push(message) });
    await expect(service.upgrade()).resolves.toContain('upgraded from 1.0.0 to 1.2.3');
    expect(events.some(event => event.startsWith('Could not install the Mihomo template'))).toBe(true);
  });

  it('does not replace the executable when checksum verification fails', async () => {
    const installAtomic = vi.fn();
    const { service } = harness({ sha256: async () => '0'.repeat(64), installAtomic });
    await expect(service.upgrade()).rejects.toThrow('Checksum verification failed');
    expect(installAtomic).not.toHaveBeenCalled();
  });

  it('removes only CLI-owned files and preserves runtime data by construction', async () => {
    const { service, removed } = harness();
    await expect(service.uninstall()).resolves.toContain('Configuration and data were preserved');
    expect(removed).toEqual([
      '/home/user/.local/bin/miobridge',
      '/home/user/.local/bin/.miobridge-cli-version',
    ]);
  });

  it('removes the complete runtime directory only with explicit purge', async () => {
    const { service, removed } = harness();
    await expect(service.uninstall({ purge: true })).resolves.toContain('managed dependencies removed');
    expect(removed).toEqual([
      '/home/user/.local/bin/miobridge',
      '/home/user/.local/bin/.miobridge-cli-version',
      '/home/user/.config/miobridge',
    ]);
  });

  it('reports each upgrade phase through the progress callback', async () => {
    const events: string[] = [];
    const { service } = harness({}, { progress: message => events.push(message) });
    await service.upgrade();
    const phases = ['Resolving', 'Downloading', 'Verifying', 'Installing'];
    const indexes = phases.map(phase => events.findIndex(event => event.startsWith(phase)));
    // 每个阶段都要出现，且按顺序出现——用户必须能区分「在下载」和「卡死了」。
    expect(indexes.every(index => index >= 0)).toBe(true);
    expect([...indexes]).toEqual([...indexes].sort((a, b) => a - b));
  });

  it('skips the resolve phase when a target version is pinned', async () => {
    const events: string[] = [];
    const latestVersion = vi.fn();
    const { service } = harness({ latestVersion }, { targetVersion: '1.2.3', progress: message => events.push(message) });
    await service.upgrade();
    expect(latestVersion).not.toHaveBeenCalled();
    expect(events.some(event => event.startsWith('Resolving'))).toBe(false);
  });

  it('repairs missing Dashboard assets on a Web retry even if the CLI was already replaced', async () => {
    const { service, dashboards } = harness({}, { currentVersion: '1.2.3' });
    const observe = vi.fn();
    await service.upgrade(observe, { reinstall: true });
    expect(dashboards).toHaveLength(1);
    expect(observe).toHaveBeenCalledWith('installed', expect.any(String));
  });

  it('applies an already installed release to its stale Dashboard without downloading again', async () => {
    const download = vi.fn();
    const reconcileVersion = vi.fn(async () => true);
    const { service } = harness({ download }, { currentVersion: '1.2.3', serviceControl: {
      detect: vi.fn(), restart: vi.fn(), refreshUnit: vi.fn(), reconcileVersion,
    } });
    await expect(service.upgrade()).resolves.toContain('now serves MioBridge 1.2.3');
    expect(reconcileVersion).toHaveBeenCalledWith('1.2.3');
    expect(download).not.toHaveBeenCalled();
  });

  it('checks the normalized pinned target without downloading or installing', async () => {
    const latestVersion = vi.fn();
    const download = vi.fn();
    const { service, installed } = harness({ latestVersion, download }, { targetVersion: 'v1.2.3' });
    await expect(service.targetVersion()).resolves.toBe('1.2.3');
    expect(latestVersion).not.toHaveBeenCalled();
    expect(download).not.toHaveBeenCalled();
    expect(installed).toEqual([]);
  });

  it('reports a post-install Agent failure and keeps the original CLI error', async () => {
    const failure = new Error('Agent health check failed');
    const observe = vi.fn();
    const { service, versions } = harness({}, { afterInstall: async () => { throw failure; } });
    await expect(service.upgrade(observe)).rejects.toBe(failure);
    expect(versions).toEqual(['1.2.3']);
    expect(observe.mock.calls).toEqual([['partial', failure.message]]);
  });

  it('activates the installed Dashboard before the independent Agent deployment can fail', async () => {
    const events: string[] = [];
    const { service } = harness({ writeVersion: async () => { events.push('installed'); } }, {
      serviceControl: { detect: async () => 'systemd', refreshUnit: vi.fn(), restart: async version => { events.push(version); } },
      afterInstall: async () => { events.push('agent'); throw new Error('agent failed'); },
    });
    const observe = vi.fn();
    await expect(service.upgrade(observe)).rejects.toThrow('agent failed');
    expect(events).toEqual(['installed', '1.2.3', 'agent']);
    expect(observe).toHaveBeenCalledWith('partial', expect.stringContaining('Dashboard service definition refreshed and restarted'));
  });

  it('reports manual intervention when dashboard detection fails', async () => {
    const observe = vi.fn();
    const serviceControl = {
      detect: async () => { throw new Error('systemd unavailable'); },
      refreshUnit: vi.fn(), restart: vi.fn(),
    };
    const { service } = harness({}, { serviceControl });
    await expect(service.upgrade(observe)).resolves.toBe('MioBridge and dashboard upgraded from 1.0.0 to 1.2.3.');
    expect(observe).toHaveBeenCalledWith('manual', expect.stringContaining('systemd unavailable'));
    expect(serviceControl.restart).not.toHaveBeenCalled();
  });

  it('relays download progress and retry notices', async () => {
    const events: string[] = [];
    const { service } = harness({
      download: async (url, hooks) => {
        if (url.endsWith('SHA256SUMS')) return new TextEncoder().encode(`${digest}  miobridge-1.2.3-linux-x64.tar.gz\n`);
        hooks?.onRetry?.(1, new Error('socket hang up'));
        hooks?.onProgress?.(archiveData.length, archiveData.length);
        return archiveData;
      },
    }, { progress: message => events.push(message) });
    await service.upgrade();
    expect(events.some(event => event.includes('retry'))).toBe(true);
    expect(events.some(event => /100%/.test(event))).toBe(true);
  });

  it('restarts a running systemd dashboard after the upgrade', async () => {
    const refreshUnit = vi.fn(async () => undefined);
    const restart = vi.fn(async () => undefined);
    const observe = vi.fn();
    const { service } = harness({}, {
      serviceControl: { detect: async () => 'systemd', refreshUnit, restart },
      afterInstall: async () => '需升级 Agent 的子服务器：上海',
    });
    await expect(service.upgrade(observe)).resolves.toContain('definition refreshed and restarted');
    expect(observe).toHaveBeenCalledWith('installed', expect.stringContaining('需升级 Agent 的子服务器：上海'));
    expect(restart.mock.invocationCallOrder[0]).toBeLessThan(observe.mock.invocationCallOrder[0]!);
    expect(refreshUnit).toHaveBeenCalledOnce();
    expect(restart).toHaveBeenCalledOnce();
    expect(refreshUnit.mock.invocationCallOrder[0]).toBeLessThan(restart.mock.invocationCallOrder[0]!);
  });

  it('leaves stopped dashboards alone', async () => {
    const refreshUnit = vi.fn(async () => undefined);
    const restart = vi.fn(async () => undefined);
    const { service } = harness({}, { serviceControl: { detect: async () => 'none', refreshUnit, restart } });
    await expect(service.upgrade()).resolves.toBe('MioBridge and dashboard upgraded from 1.0.0 to 1.2.3.');
    expect(refreshUnit).not.toHaveBeenCalled();
    expect(restart).not.toHaveBeenCalled();
  });

  it('warns about an unmanaged running dashboard instead of touching it', async () => {
    const refreshUnit = vi.fn(async () => undefined);
    const restart = vi.fn(async () => undefined);
    const { service } = harness({}, { serviceControl: { detect: async () => 'external', refreshUnit, restart } });
    // 前台进程挂在用户自己的终端上，杀掉它无法原地重启，只能明确警告。
    const observe = vi.fn();
    await expect(service.upgrade(observe)).resolves.toContain('restart it manually');
    expect(observe).toHaveBeenCalledWith('manual', expect.stringContaining('restart it manually'));
    expect(refreshUnit).not.toHaveBeenCalled();
    expect(restart).not.toHaveBeenCalled();
  });

  it('does not fail the finished upgrade when the restart fails', async () => {
    const refreshUnit = vi.fn(async () => undefined);
    const restart = vi.fn(async () => { throw new Error('systemctl busy'); });
    const { service } = harness({}, { serviceControl: { detect: async () => 'systemd', refreshUnit, restart } });
    // 二进制和 dashboard 已经装好了，重启失败只能降级为带指引的警告。
    const observe = vi.fn();
    const message = await service.upgrade(observe);
    expect(observe).toHaveBeenCalledWith('manual', expect.stringContaining('systemctl busy'));
    expect(message).toContain('upgraded from 1.0.0 to 1.2.3');
    expect(message).toContain('miobridge dashboard start');
  });

  it('does not restart when refreshing the managed unit fails', async () => {
    const refreshUnit = vi.fn(async () => { throw new Error('daemon-reload failed'); });
    const restart = vi.fn(async () => undefined);
    const { service } = harness({}, { serviceControl: { detect: async () => 'systemd', refreshUnit, restart } });
    const message = await service.upgrade();
    expect(message).toContain('refresh/restart failed: daemon-reload failed');
    expect(restart).not.toHaveBeenCalled();
  });

  it('extracts the executable from the release tarball', async () => {
    const root = await mkdtemp(join(tmpdir(), 'miobridge-self-tar-'));
    try {
      const binary = join(root, 'miobridge');
      const archive = join(root, 'release.tar.gz');
      const dashboard = join(root, 'dashboard');
      await mkdir(join(dashboard, 'artifact'), { recursive: true });
      await writeFile(join(dashboard, 'provider.json'), '{"schemaVersion":2}\n');
      await writeFile(join(dashboard, 'artifact', 'index.html'), '<main>current</main>\n');
      await writeFile(binary, '#!/bin/sh\necho 1.2.3\n');
      await chmod(binary, 0o755);
      execFileSync('tar', ['-czf', archive, '-C', root, 'miobridge', 'dashboard']);
      vi.stubGlobal('DecompressionStream', undefined);
      try {
        const adapters = createNodeSelfMaintenanceAdapters();
        const archiveData = await readFile(archive);
        const extracted = await adapters.extractTarGzipEntry(archiveData, 'miobridge');
        expect(new TextDecoder().decode(extracted)).toContain('echo 1.2.3');
        const installedDashboard = join(root, 'installed-dashboard');
        await adapters.installDashboard(installedDashboard, archiveData);
        expect(await readFile(join(installedDashboard, 'artifact', 'index.html'), 'utf8')).toContain('current');
      } finally {
        vi.unstubAllGlobals();
      }
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  });
});
