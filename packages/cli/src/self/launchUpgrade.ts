import { spawn } from 'node:child_process';
import { once } from 'node:events';

export async function launchUpgrade(id: string, targetVersion: string, systemd: boolean): Promise<number> {
  // A detached process still belongs to the Dashboard unit's cgroup. Give the worker
  // its own scope so restarting that unit cannot interrupt installation or its receipt.
  const command = systemd ? 'systemd-run' : process.execPath;
  const args = systemd ? ['--user', '--scope', '--quiet', '--', process.execPath, 'upgrade'] : ['upgrade'];
  const child = spawn(command, args, {
    env: { ...process.env, MIOBRIDGE_UPGRADE_TASK: id, MIOBRIDGE_VERSION: targetVersion },
    detached: true, stdio: 'ignore',
  });
  await once(child, 'spawn');
  child.unref();
  return child.pid!;
}
