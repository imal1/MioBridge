import { createInterface } from 'node:readline';
import { localized } from '../locale.js';

export async function promptForCredentials(
  signal: AbortSignal,
  input: NodeJS.ReadableStream & { readonly isTTY?: boolean; setRawMode(mode: boolean): unknown } = process.stdin,
  output: Pick<NodeJS.WriteStream, 'write'> = process.stderr,
): Promise<{ username: string; password: string }> {
  if (!input.isTTY) throw new Error(localized('Run this command in an interactive terminal.', '请在交互式终端运行此命令。'));
  const cancelled = () => new Error(localized('Credential entry cancelled.', '已取消输入凭据。'));
  if (signal.aborted) throw cancelled();

  // Raw terminal input disables kernel echo. Omitting readline's output also hides
  // paste, line edits and redraws. Only the prompts below go to the terminal.
  const terminal = createInterface({ input, terminal: true, historySize: 0, signal });
  const lines = terminal[Symbol.asyncIterator]();
  let interrupted = false;
  function interrupt() {
    interrupted = true;
    terminal.close();
  }
  terminal.once('SIGINT', interrupt);
  // readline can emit a final unterminated line on EOF. It cannot confirm a password.
  input.prependOnceListener('end', interrupt);
  async function ask(prompt: string): Promise<string> {
    output.write(prompt);
    const answer = await lines.next();
    if (answer.done || interrupted || signal.aborted) throw cancelled();
    return answer.value;
  }
  try {
    const username = await ask(localized('Username (input hidden): ', '用户名（输入隐藏）：'));
    const password = await ask(localized('\nPassword: ', '\n密码：'));
    const confirmation = await ask(localized('\nConfirm password: ', '\n确认密码：'));
    if (password !== confirmation) throw new Error(localized('Passwords do not match.', '两次输入的密码不一致。'));
    return { username, password };
  } finally {
    input.removeListener('end', interrupt);
    terminal.close();
    output.write('\n');
  }
}
