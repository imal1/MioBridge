import { randomUUID } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import type { StateStore } from '@miobridge/core';
import type { UpgradeOutcome } from './service.js';

const key = 'jobs/main-upgrade.json';

interface UpgradeTask {
  id: string;
  targetVersion: string;
  state: 'running' | 'failed' | UpgradeOutcome;
  message: string;
  log: string[];
  pid: number;
  processStart?: string;
}

type Observe = (state: UpgradeOutcome, message: string) => void;

// Linux can recycle a dead worker's PID, including after a host reboot.
async function processStart(pid: number) {
  if (process.platform !== 'linux') return undefined;
  const [bootId, stat] = await Promise.all([
    readFile('/proc/sys/kernel/random/boot_id', 'utf8'),
    readFile(`/proc/${pid}/stat`, 'utf8'),
  ]);
  // comm (field 2) can contain parentheses. starttime is field 22.
  return `${bootId.trim()}/${stat.slice(stat.lastIndexOf(')') + 2).split(' ')[19]}`;
}

function update(task: UpgradeTask, state: UpgradeTask['state'], message: string): UpgradeTask {
  return { ...task, state, message, log: [...task.log.slice(-199), message] };
}

export class MainUpgradeJobs {
  constructor(private readonly store: StateStore, private readonly currentVersion: string,
    private readonly resolveTarget: () => Promise<string>,
    private readonly launch: (id: string, targetVersion: string) => Promise<number>,
    private readonly installedVersion?: () => Promise<string | null>) {}

  private async read(): Promise<UpgradeTask | null> {
    const raw = await this.store.get(key);
    return raw ? JSON.parse(raw) as UpgradeTask : null;
  }

  private save(task: UpgradeTask) { return this.store.set(key, JSON.stringify(task)); }

  // Call under the task lock to serialize recovery with worker claims and new starts.
  private async recover() {
    let task = await this.read();
    if (task && ['installed', 'manual', 'partial'].includes(task.state) && this.installedVersion) {
      const installed = await this.installedVersion();
      // A later CLI install or rollback supersedes this Web receipt.
      if (installed && installed !== task.targetVersion) return null;
    }
    if (task?.state === 'running') {
      let alive: boolean;
      try {
        process.kill(task.pid, 0);
        alive = !task.processStart || task.processStart === await processStart(task.pid);
      } catch (error) {
        if (!['ESRCH', 'EPERM', 'ENOENT'].includes((error as NodeJS.ErrnoException).code ?? '')) throw error;
        alive = false;
      }
      if (!alive) {
        // The worker may have committed its final receipt just before exiting.
        const latest = await this.read();
        if (latest?.state !== 'running' || latest.pid !== task.pid || latest.id !== task.id) return latest;
        task = update(latest, 'failed', '升级进程已中断，请核对当前版本和任务日志。');
        await this.save(task);
      }
    }
    return task;
  }

  private status(task: UpgradeTask | null) {
    if (!task) return { currentVersion: this.currentVersion, task: null };
    const { pid: _pid, processStart: _processStart, ...publicTask } = task;
    return { currentVersion: this.currentVersion, task: publicTask };
  }

  async get() {
    return this.store.withLock(key, async () => this.status(await this.recover()));
  }

  async check() { return { targetVersion: await this.resolveTarget() }; }

  async start(targetVersion: string) {
    const existing = (await this.get()).task;
    if (existing?.state === 'running') return { currentVersion: this.currentVersion, task: existing };
    if (targetVersion !== await this.resolveTarget()) throw new Error('目标版本已变化，请重新检查更新');
    return this.store.withLock(key, async () => {
      const previous = await this.recover();
      if (previous?.state === 'running' || (previous?.targetVersion === targetVersion &&
        ['installed', 'manual', 'partial'].includes(previous.state))) return this.status(previous);
      // After an interrupted install the new CLI may already run with old Dashboard assets.
      const retrying = previous?.state === 'failed' && previous.targetVersion === targetVersion;
      if (targetVersion === this.currentVersion && !retrying) throw new Error('当前已是目标版本');
      const id = randomUUID();
      const message = '正在启动主控升级';
      const task: UpgradeTask = { id, targetVersion, message, log: [message], state: 'running', pid: process.pid };
      // The worker takes this same lock before writing its first progress receipt.
      try {
        task.pid = await this.launch(id, targetVersion);
        const start = await processStart(task.pid);
        if (start) task.processStart = start;
      } catch (error) {
        const failed = update(task, 'failed', error instanceof Error ? error.message : String(error));
        await this.save(failed);
        return this.status(failed);
      }
      await this.save(task);
      return this.status(task);
    });
  }

  async run(id: string, target: string, perform: (progress: (message: string) => void, observe: Observe) => Promise<string>) {
    let task = await this.store.withLock(key, async () => {
      const claimed = await this.read();
      if (!claimed || claimed.id !== id || claimed.targetVersion !== target || claimed.state !== 'running') {
        throw new Error('升级任务与当前记录不一致');
      }
      claimed.pid = process.pid;
      const start = await processStart(process.pid);
      if (start) claimed.processStart = start;
      await this.save(claimed);
      return claimed;
    });
    let writes = Promise.resolve();
    const record = (state: UpgradeTask['state'], message: string) => {
      task = update(task, state, message);
      const snapshot = task;
      writes = writes.then(() => this.save(snapshot));
      // The ordered write chain is awaited before the worker exits.
      void writes.catch(() => {});
    };
    try {
      return await perform(message => record('running', message), record);
    } catch (error) {
      if (task.state === 'running') record('failed', error instanceof Error ? error.message : String(error));
      throw error;
    } finally { await writes; }
  }
}
