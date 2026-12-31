import { createInterface } from 'node:readline';
import { startApplication } from './application.ts';
const [applicationRoot, dataRoot, control, portText] = process.argv.slice(2);
async function run() {
  if (!applicationRoot || !dataRoot || control !== '--launcher') throw Error('launcher required');
  const input = createInterface({ input: process.stdin });
  try {
    let ownerGone = false;
    const start = await new Promise<boolean>(resolve => {
      input.once('line', line => resolve(line === 'START'));
      input.once('close', () => {
        ownerGone = true;
        resolve(false);
      });
    });
    if (!start) throw Error('launcher absent');
    const port = portText === undefined ? 5175 : Number(portText);
    if (!Number.isInteger(port) || port < 0 || port > 65535) throw Error('port');
    const app = await startApplication({ applicationRoot, dataRoot, port });
    if (ownerGone) {
      await app.close();
      throw Error('launcher ended');
    }
    input.once('close', () => { void app.close(); });
    process.once('SIGINT', () => { void app.close(); });
    process.once('SIGTERM', () => { void app.close(); });
    process.stdout.write(JSON.stringify({ url: app.url, key: app.key }) + '\n');
    await app.closed;
  } finally {
    input.close();
  }
}

try {
  await run();
} catch {
  process.stderr.write('Application startup failed.\n');
  process.exitCode = 1;
}
