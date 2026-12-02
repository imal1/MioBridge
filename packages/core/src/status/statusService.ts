import { open } from 'node:fs/promises';
import { join } from 'node:path';
import { isSeq, parseDocument } from 'yaml';
import type { CoreLogger } from '../index.js';
import type { Config } from '../types/config.js';

export interface BuildMetadata { readonly version: string; readonly gitCommit?: string; readonly buildTime?: string }
export interface StatusInfo {
  clashExists: boolean; mihomoAvailable: boolean;
  uptime: number; version: string; gitCommit?: string; buildTime?: string; mihomoVersion?: string;
  clashLastUpdated?: string; clashSize?: number; nodesCount?: number;
}
export interface StatusKernel { checkHealth(): Promise<boolean>; getVersion(): Promise<{ version: string } | null> }
export interface StatusServiceOptions {
  readonly config: Pick<Config, 'staticDir' | 'clashFilename'>; readonly mihomo: StatusKernel;
  readonly metadata: BuildMetadata; readonly logger: CoreLogger; readonly uptime?: () => number;
}

async function clashStatus(path: string): Promise<Pick<StatusInfo, 'clashExists' | 'clashLastUpdated' | 'clashSize' | 'nodesCount'>> {
  let file;
  try { file = await open(path, 'r'); }
  catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') return { clashExists: false };
    throw error;
  }

  try {
    const stats = await file.stat();
    const document = parseDocument(await file.readFile('utf8'), { prettyErrors: false });
    const proxies = document.get('proxies', true);
    return {
      clashExists: true,
      clashLastUpdated: stats.mtime.toISOString(),
      clashSize: stats.size,
      ...(document.errors.length === 0 && isSeq(proxies) ? { nodesCount: proxies.items.length } : {}),
    };
  } finally {
    await file.close();
  }
}

export class StatusService {
  private readonly uptime: () => number;
  constructor(private readonly options: StatusServiceOptions) { this.uptime = options.uptime ?? (() => process.uptime()); }
  async getStatus(): Promise<StatusInfo> {
    const clash = join(this.options.config.staticDir, this.options.config.clashFilename);
    const [artifact, mihomoAvailable] = await Promise.all([clashStatus(clash), this.options.mihomo.checkHealth()]);
    const status: StatusInfo = {
      ...artifact, mihomoAvailable,
      uptime: this.uptime(), version: this.options.metadata.version,
      ...(this.options.metadata.gitCommit ? { gitCommit: this.options.metadata.gitCommit } : {}),
      ...(this.options.metadata.buildTime ? { buildTime: this.options.metadata.buildTime } : {}),
    };
    try { status.mihomoVersion = (await this.options.mihomo.getVersion())?.version ?? 'unknown'; }
    catch (error) { this.options.logger.warn('获取 mihomo 版本失败', { error }); }
    return status;
  }
}
