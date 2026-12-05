import { execFileSync, spawn } from 'node:child_process';
import { existsSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import http from 'node:http';
import net from 'node:net';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

export const docsDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
export const distDir = path.join(docsDir, 'dist');
const wrangler = path.join(docsDir, 'node_modules', '.bin', 'wrangler');
const quietEnv = { ...process.env, WRANGLER_SEND_METRICS: 'false', CI: 'true' };

function freePort() {
  return new Promise((resolve, reject) => {
    const server = net.createServer();
    server.unref();
    server.on('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const { port } = server.address();
      server.close(() => resolve(port));
    });
  });
}

export function request(port, target, { method = 'GET', headers = {} } = {}) {
  return new Promise((resolve, reject) => {
    const req = http.request({ host: '127.0.0.1', port, path: target, method, headers }, (res) => {
      const chunks = [];
      res.on('data', (chunk) => chunks.push(chunk));
      res.on('end', () => resolve({ status: res.statusCode, headers: res.headers, body: Buffer.concat(chunks) }));
      res.on('error', reject);
    });
    req.on('error', reject);
    req.end();
  });
}

async function waitReady(port, child, log) {
  const deadline = Date.now() + 60_000;
  while (Date.now() < deadline) {
    if (child.exitCode !== null) {
      throw new Error(`wrangler dev exited with ${child.exitCode}\n${log.join('')}`);
    }
    try {
      await request(port, '/release.json');
      return;
    } catch {
      await new Promise((resolve) => setTimeout(resolve, 250));
    }
  }
  throw new Error(`wrangler dev did not answer within 60 s\n${log.join('')}`);
}

export async function startWorker(objects = []) {
  if (!existsSync(path.join(distDir, '404.html'))) {
    throw new Error('docs/dist is missing; run `npm run build` first');
  }
  const scratch = mkdtempSync(path.join(tmpdir(), 'trawl-worker-'));
  const state = path.join(scratch, 'state');
  objects.forEach((object, index) => {
    const file = path.join(scratch, `object-${index}`);
    writeFileSync(file, object.body);
    const args = ['r2', 'object', 'put', `trawl-sh/${object.key}`, '--file', file,
      '--content-type', object.uploadType, '--local', '--persist-to', state];
    if (object.uploadEncoding) args.push('--content-encoding', object.uploadEncoding);
    execFileSync(wrangler, args, { cwd: docsDir, env: quietEnv, stdio: 'pipe' });
  });

  const port = await freePort();
  const inspectorPort = await freePort();
  const log = [];
  const child = spawn(wrangler, ['dev', '--ip', '127.0.0.1', '--port', String(port),
    '--inspector-port', String(inspectorPort), '--persist-to', state,
    '--show-interactive-dev-session=false'], {
    cwd: docsDir, env: quietEnv, detached: true, stdio: ['ignore', 'pipe', 'pipe'],
  });
  child.stdout.on('data', (chunk) => log.push(chunk.toString()));
  child.stderr.on('data', (chunk) => log.push(chunk.toString()));

  const stop = async () => {
    if (child.exitCode === null) {
      const exited = new Promise((resolve) => child.once('exit', resolve));
      try {
        process.kill(-child.pid, 'SIGTERM');
      } catch {}
      await Promise.race([exited, new Promise((resolve) => setTimeout(resolve, 5000))]);
      try {
        process.kill(-child.pid, 'SIGKILL');
      } catch {}
    }
    rmSync(scratch, { recursive: true, force: true });
  };

  try {
    await waitReady(port, child, log);
  } catch (error) {
    await stop();
    throw error;
  }
  return { get: (target, options) => request(port, target, options), stop };
}
