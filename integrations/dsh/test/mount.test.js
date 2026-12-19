/**
 * Registration behaviour against a fake cordis context: the exact register
 * payload, disposal through ctx.effect, missing executable diagnostics, and
 * preserving an existing vault.
 *
 * Run with `node --test test/` — this file imports nothing outside node:*.
 */

import assert from 'node:assert/strict';
import { chmodSync, mkdirSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { after, describe, it } from 'node:test';

import { ConfigError } from '../lib/resolve.js';
import { mountAgentContext as mount } from '../lib/mount.js';

const url = 'http://127.0.0.1:17420';
const mcp = 'a'.repeat(64), web = 'b'.repeat(64);
function mountAgentContext(ctx, config, options) {
  return mount(ctx, config, {
    ...options,
    invoke(_, args) {
      if (args[0] === 'capabilities') return { name: 'agent-context', api: 1, streamableHttp: true };
      assert.deepEqual(args, ['start', '--json', '--credentials', '--root', config.vaultRoot, '--add-vault']);
      return { running: true, api: 1, url, connection: { root: config.vaultRoot, mcp, web } };
    },
  });
}

const workspace = mkdtempSync(join(tmpdir(), 'dsh-agent-context-mount-'));
after(() => rmSync(workspace, { recursive: true, force: true }));

let counter = 0;
function tempDir(label) {
  const dir = join(workspace, `${label}-${counter++}`);
  mkdirSync(dir, { recursive: true });
  return dir;
}

function vaultDir(label) {
  const dir = tempDir(label);
  mkdirSync(join(dir, 'raw'));
  mkdirSync(join(dir, 'wiki'));
  return dir;
}

function binary(label) {
  const dir = tempDir(label);
  const file = join(dir, 'agent-context');
  writeFileSync(file, '#!/bin/sh\nexit 0\n');
  chmodSync(file, 0o755);
  return file;
}

/**
 * Minimal stand-in for the host: records registrations, holds the disposers
 * ctx.effect() collects, and captures log lines.
 */
function createCtx() {
  const state = { registrations: [], effects: [], unregistered: [], info: [], warn: [] };
  const ctx = {
    logger: {
      info: message => state.info.push(String(message)),
      warn: message => state.warn.push(String(message)),
    },
    effect(callback) {
      const disposer = callback();
      state.effects.push(disposer);
      return disposer;
    },
    mcpManager: {
      register(serverName, options) {
        state.registrations.push({ serverName, options });
        return () => state.unregistered.push(serverName);
      },
    },
  };
  return { ctx, state };
}

/** Isolation: no PATH, and a home directory without ~/.cargo/bin. */
function searchNothing() {
  return { env: { PATH: '' }, homedir: tempDir('home'), nativeRoot: tempDir('no-bundle') };
}

describe('mountAgentContext', () => {
  it('registers one HTTP server with exactly the documented payload', () => {
    const vault = vaultDir('vault');
    const command = binary('bin');
    const { ctx, state } = createCtx();

    const outcome = mountAgentContext(
      ctx,
      { serverName: 'agent-context', vaultRoot: vault, binaryPath: command },
      searchNothing(),
    );

    assert.equal(state.registrations.length, 1);
    const [{ serverName, options }] = state.registrations;
    assert.equal(serverName, 'agent-context');
    assert.deepEqual(options, {
      transport: 'streamable-http', url: url + '/mcp',
      headers: { Authorization: 'Bearer ' + mcp },
    });
    assert.ok(!JSON.stringify(options).includes(web));
    assert.ok(!JSON.stringify(outcome).includes(mcp));
    assert.ok(!JSON.stringify(state.info).includes(mcp));
    assert.deepEqual(outcome, {
      registered: true,
      serverName: 'agent-context',
      command,
      vaultRoot: vault,
      source: 'config', url, webToken: web,
    });
  });

  it('does not silently override an explicitly pinned legacy program', () => {
    const { ctx, state } = createCtx();
    assert.throws(() => mount(ctx, {
      serverName: 'agent-context', vaultRoot: vaultDir('old'), binaryPath: binary('old'),
    }, { ...searchNothing(), invoke() { throw new Error('legacy cli'); } }), /binaryPath lacks/);
    assert.deepEqual(state.registrations, []);
  });

  it('unregisters the server when the plugin fiber is disposed', () => {
    const { ctx, state } = createCtx();
    mountAgentContext(
      ctx,
      { serverName: 'wiki', vaultRoot: vaultDir('vault-dispose'), binaryPath: binary('bin-dispose') },
      searchNothing(),
    );

    // ctx.effect() received the disposer that register() returned.
    assert.equal(state.effects.length, 1);
    assert.equal(typeof state.effects[0], 'function');
    assert.deepEqual(state.unregistered, []);

    state.effects[0]();
    assert.deepEqual(state.unregistered, ['wiki']);
  });

  it('accepts a custom server name', () => {
    const { ctx, state } = createCtx();
    const outcome = mountAgentContext(
      ctx,
      { serverName: ' my-wiki ', vaultRoot: vaultDir('vault-name'), binaryPath: binary('bin-name') },
      searchNothing(),
    );
    assert.equal(outcome.serverName, 'my-wiki');
    assert.equal(state.registrations[0].serverName, 'my-wiki');
  });

  it('resolves the binary from PATH when none is configured', () => {
    const command = binary('bin-path');
    const { ctx, state } = createCtx();
    const outcome = mountAgentContext(
      ctx,
      { serverName: 'agent-context', vaultRoot: vaultDir('vault-path'), binaryPath: '' },
      { env: { PATH: join(command, '..') }, homedir: tempDir('home') },
    );
    assert.equal(outcome.source, 'path');
    assert.equal(outcome.command, command);
  });
});

describe('mountAgentContext activation', () => {
  it('reports a missing local and packaged executable', () => {
    const { ctx, state } = createCtx();
    assert.throws(() => mountAgentContext(ctx, { serverName: 'agent-context' }, searchNothing()), /no executable/);
    assert.deepEqual(state.registrations, []);
    assert.deepEqual(state.effects, []);
  });

  it('writes nothing into the vault and creates no directories', () => {
    const vault = vaultDir('vault-readonly');
    const before = readdirSync(vault).sort();
    const rawBefore = readdirSync(join(vault, 'raw')).sort();
    const { ctx } = createCtx();

    mountAgentContext(
      ctx,
      { serverName: 'agent-context', vaultRoot: vault, binaryPath: binary('bin-readonly') },
      searchNothing(),
    );

    assert.deepEqual(readdirSync(vault).sort(), before);
    assert.deepEqual(readdirSync(join(vault, 'raw')).sort(), rawBefore);
  });
});

describe('mountAgentContext configuration errors', () => {
  it('rejects an unusable server name without registering', () => {
    for (const serverName of ['', '   ', 'has space', 'bad/name', undefined, 'x'.repeat(65)]) {
      const { ctx, state } = createCtx();
      assert.throws(
        () =>
          mountAgentContext(
            ctx,
            { serverName, vaultRoot: vaultDir('vault-bad-name'), binaryPath: binary('bin-bad-name') },
            searchNothing(),
          ),
        ConfigError,
      );
      assert.deepEqual(state.registrations, []);
    }
  });

  it('rejects a bad vaultRoot without registering', () => {
    for (const vaultRoot of ['relative/vault', '~/vault', join(workspace, 'missing'), tempDir('not-a-vault')]) {
      const { ctx, state } = createCtx();
      assert.throws(
        () =>
          mountAgentContext(
            ctx,
            { serverName: 'agent-context', vaultRoot, binaryPath: binary('bin-bad-vault') },
            searchNothing(),
          ),
        ConfigError,
      );
      assert.deepEqual(state.registrations, []);
    }
  });

  it('rejects a bad binaryPath without falling back or registering', () => {
    const onPath = binary('bin-available');
    const options = { env: { PATH: join(onPath, '..') }, homedir: tempDir('home') };
    const { ctx, state } = createCtx();

    assert.throws(
      () =>
        mountAgentContext(
          ctx,
          {
            serverName: 'agent-context',
            vaultRoot: vaultDir('vault-bad-bin'),
            binaryPath: join(workspace, 'nowhere', 'agent-context'),
          },
          options,
        ),
      ConfigError,
    );
    assert.deepEqual(state.registrations, []);
    assert.deepEqual(state.effects, []);
  });

  it('works without a logger', () => {
    const { ctx } = createCtx();
    delete ctx.logger;
    const outcome = mountAgentContext(ctx, { serverName: 'agent-context', vaultRoot: vaultDir('quiet'), binaryPath: binary('quiet') }, searchNothing());
    assert.equal(outcome.registered, true);
  });
});
