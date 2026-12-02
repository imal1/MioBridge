import { PassThrough } from 'node:stream';
import { describe, expect, it, vi } from 'vitest';
import { promptForCredentials } from '../src/auth/prompt.js';
import { chineseHelpText, helpText, runCli } from '../src/command.js';

function terminal() {
  const input = Object.assign(new PassThrough(), { isTTY: true, setRawMode: vi.fn() });
  const output = { write: vi.fn(() => true) };
  const abort = new AbortController();
  return { input, output, abort, prompt: () => promptForCredentials(abort.signal, input, output) };
}

const password = ' 测试-Password-42 ';

describe('administrator credentials', () => {
  it.each([['init', 'init'], ['reset-password', 'reset']])('routes auth %s to the core mode after confirmation', async (command, mode) => {
    const tty = terminal();
    const save = vi.fn();
    const output = { stdout: vi.fn(), stderr: vi.fn() };
    const result = runCli(['auth', command], {
      createCore: vi.fn(), output,
      async configureCredentials(selectedMode) {
        const credentials = await tty.prompt();
        save(credentials.username, credentials.password, selectedMode);
      },
    });
    await vi.waitFor(() => expect(tty.output.write).toHaveBeenCalledTimes(1));
    expect(tty.input.setRawMode).toHaveBeenCalledWith(true);
    tty.input.write(`admin\r${password}\r${password}\r`);
    expect(await result).toBe(0);
    expect(save).toHaveBeenCalledExactlyOnceWith('admin', password, mode);
    expect(tty.input.setRawMode).toHaveBeenLastCalledWith(false);
    expect(JSON.stringify([tty.output.write.mock.calls, output.stdout.mock.calls])).not.toContain(password.trim());
    expect(output.stderr).not.toHaveBeenCalled();
  });

  it.each(['mismatch', 'Ctrl-C', 'EOF', 'SIGTERM'])('hides partial input and restores terminal on %s', async reason => {
    const tty = terminal();
    const result = tty.prompt();
    tty.input.write(`admin\r${password}\r`);
    await vi.waitFor(() => expect(tty.output.write).toHaveBeenCalledTimes(3));
    tty.input.write(reason === 'mismatch' ? 'different-secret' : password);
    if (reason === 'mismatch') tty.input.write('\r');
    if (reason === 'Ctrl-C') tty.input.write('\x03');
    if (reason === 'EOF') tty.input.end();
    if (reason === 'SIGTERM') tty.abort.abort();
    await expect(result).rejects.toThrow();
    expect(tty.input.setRawMode).toHaveBeenLastCalledWith(false);
    const transcript = JSON.stringify(tty.output.write.mock.calls);
    expect(transcript).not.toContain(password.trim());
    expect(transcript).not.toContain('different-secret');
  });

  it('rejects noninteractive input before prompting', async () => {
    const tty = terminal();
    tty.input.isTTY = false;
    await expect(tty.prompt()).rejects.toThrow();
    expect(tty.output.write).not.toHaveBeenCalled();
  });

  it.each(['init', 'reset-password'])('rejects arguments to auth %s without printing them', async command => {
    const output = { stdout: vi.fn(), stderr: vi.fn() };
    const configureCredentials = vi.fn();
    expect(await runCli(['auth', command, password], { createCore: vi.fn(), output, configureCredentials })).toBe(2);
    expect(configureCredentials).not.toHaveBeenCalled();
    expect(JSON.stringify(output.stderr.mock.calls)).not.toContain(password.trim());
    for (const help of [helpText, chineseHelpText]) expect(help).toContain(`auth ${command}`);
  });
});
