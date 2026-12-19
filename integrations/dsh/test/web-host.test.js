import assert from 'node:assert/strict';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { bundled as binary, native } from '../scripts/test-runtime.mjs';
import { test } from 'node:test';
import { execFileSync } from 'node:child_process';
import { mountAgentContext } from '../lib/mount.js';
import { apply, attachVault } from '../lib/web-host.js';

test('Cordis 4.2 shares vaults between plugin contexts only within the same host', async () => {
  function context(root) {
    return {
      [Symbol.for('cordis.root')]: root,
      get root() {
        throw new Error('cannot get property "root" without inject');
      },
    };
  }
  function listing(root) {
    const routes = new Map();
    const ctx = context(root);
    ctx.effect = (fn) => fn();
    ctx.connection = { fetch: { register: (route) => routes.set(route.path, route) } };
    apply(ctx);
    return async () => (await routes.get('/api/agent-context/vaults').fetch()).json();
  }

  const root = {};
  const list = listing(root);
  const other = listing({});
  const dispose = attachVault(context(root), { serverName: 'one', vaultRoot: '/unused' });
  assert.deepEqual(await list(), ['one']);
  assert.deepEqual(await other(), []);
  dispose();
  assert.deepEqual(await list(), []);
});

test('the Web bridge preserves error status and handles non-JSON responses', async (t) => {
  const routes = new Map();
  const ctx = {
    effect: (fn) => fn(),
    connection: { fetch: { register: (route) => routes.set(route.path, route) } },
  };
  apply(ctx);
  t.after(attachVault(ctx, { serverName: 'demo', url: 'http://localhost', webToken: 'fixture' }));
  const upstream = t.mock.method(globalThis, 'fetch');
  for (const [status, content, expected, outgoing = status] of [
    [500, null, { error: 'HTTP 500' }],
    [503, '  ', { error: 'HTTP 503' }],
    [502, 'upstream unavailable', { error: 'upstream unavailable' }],
    [409, '{"error":"stale","version":3}', { error: 'stale', version: 3 }],
    [200, '{"board":[]}', { board: [] }],
    [200, 'not JSON', { error: 'not JSON' }, 502],
  ]) {
    upstream.mock.mockImplementationOnce(async () => new Response(content, { status }));
    const reply = await routes.get('/api/agent-context/request').fetch(
      new Request('http://localhost/api/agent-context/request', {
        method: 'POST',
        headers: { 'content-type': 'application/json', 'x-agent-context': '1' },
        body: JSON.stringify({ vault: 'demo', path: '/api/catalog', method: 'GET' }),
      }),
    );
    assert.equal(reply.status, outgoing);
    assert.deepEqual(await reply.json(), expected);
  }
});

test(
  'the DSH page serves each registered vault through the Web API and preserves conflict checks',
  native,
  async () => {
    const dir = mkdtempSync(join(tmpdir(), 'context-page-'));
    const env = { ...process.env, HOME: dir, USERPROFILE: dir, AGENT_CONTEXT_HOME: join(dir, 'service') };
    delete env.AGENT_CONTEXT_ROOT;
    const routes = new Map(),
      root = {};
    const ctx = {
      root,
      effect: (fn) => fn(),
      mcpManager: { register() { return () => {}; } },
      connection: {
        fetch: {
          register(route) {
            routes.set(route.path, route);
            return () => routes.delete(route.path);
          },
        },
      },
    };
    const disposers = [];
    try {
      for (const name of ['one', 'two']) {
        const vaultRoot = join(dir, name);
        for (const sub of ['wiki', 'raw']) mkdirSync(join(vaultRoot, sub), { recursive: true });
        const registration = mountAgentContext(ctx, { serverName: name, vaultRoot, binaryPath: binary }, { env, port: 0 });
        disposers.push(attachVault({ root }, registration));
      }
      const status = () => JSON.parse(execFileSync(binary, ['status', '--json'], { env }));
      const started = status();
      assert.equal(started.vaults.length, 2);
      apply(ctx);
      const listing = routes.get('/api/agent-context/vaults');
      assert.deepEqual(await (await listing.fetch()).json(), ['one', 'two']);
      const api = (vault, path, method = 'GET', body) =>
        routes.get('/api/agent-context/request').fetch(
          new Request('http://localhost/api/agent-context/request', {
            method: 'POST',
            headers: { 'content-type': 'application/json', 'x-agent-context': '1' },
            body: JSON.stringify({ vault, path, method, body }),
          }),
        );
      assert.equal(
        (
          await api('one', '/api/document', 'PUT', {
            path: 'wiki/page.md',
            text: '# Shared',
            expected_revision: null,
          })
        ).status,
        200,
      );
      assert.equal(readFileSync(join(dir, 'one/wiki/page.md'), 'utf8'), '# Shared');
      assert.equal(
        (
          await api('one', '/api/document', 'PUT', {
            path: 'wiki/page.md',
            text: 'stale',
            expected_revision: null,
          })
        ).status,
        409,
      );
      assert.equal((await api('two', '/api/catalog')).status, 200);
      assert.equal(existsSync(join(dir, 'two/wiki/page.md')), false);
      assert.notEqual(
        (
          await api('one', '/api/document', 'PUT', {
            path: 'raw/one.md',
            text: 'denied',
            expected_revision: null,
          })
        ).status,
        200,
      );
      assert.equal(
        (await api('one', '/api/board', 'POST', { key: 'test', value: 'hello', expect_version: 0 })).status,
        200,
      );
      assert.equal(
        (await api('one', '/api/board', 'DELETE', { key: 'test', expect_version: 1 })).status,
        200,
      );
      const full = await (await api('one', '/api/catalog')).json();
      const rev = full.revisions;
      const poll = '/api/catalog?if_board=' + rev.board + '&if_raw=' + rev.raw + '&if_wiki=' + rev.wiki;
      const unmodified = await (await api('one', poll)).json();
      assert.deepEqual(Object.keys(unmodified).sort(), ['revisions', 'root']);
      const created = await (await api('one', '/api/board', 'POST', {key: 'poll', value: 'working', expect_version: 0})).json();
      const changed = await (await api('one', poll)).json();
      assert.equal(changed.board[0].revision, created.revision);
      assert.equal(changed.wiki, undefined);
      assert.equal(changed.raw, undefined);
      assert.equal((await api('one','/api/board','DELETE',{key:'poll',expect_revision:'stale'})).status,409);
      assert.equal((await api('one','/api/board','DELETE',{key:'poll',expect_revision:created.revision})).status,200);
      assert.equal((await api('one', 'https://example.com')).status, 400);
      disposers[0]();
      assert.equal((await api('one', '/api/catalog')).status, 404);
      assert.deepEqual(await (await listing.fetch()).json(), ['two']);
      disposers[1]();
      assert.equal(status().pid, started.pid);
    } finally {
      for (const dispose of disposers) dispose();
      if (existsSync(join(env.AGENT_CONTEXT_HOME, 'config.json'))) execFileSync(binary, ['stop'], { env });
      rmSync(dir, { recursive: true, force: true });
    }
  },
);
