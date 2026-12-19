import assert from 'node:assert/strict';
import { execFile, execFileSync } from 'node:child_process';
import { promisify } from 'node:util';
import { chmodSync, existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { bundled, exe, native } from '../scripts/test-runtime.mjs';
import { test } from 'node:test';
import { mountAgentContext } from '../lib/mount.js';

function fixture(t) {
  const home = mkdtempSync(join(tmpdir(), 'dsh-oneclick-'));
  const env = { HOME: home, USERPROFILE: home, PATH: join(home,'no-tools'), XDG_DATA_HOME: join(home,'data'),
    AGENT_CONTEXT_HOME: join(home,'config','agent-context'), XDG_CONFIG_HOME: join(home,'config') };
  if (process.env.SystemRoot) env.SystemRoot = process.env.SystemRoot;
  const cli = (...args) => execFileSync(bundled, args,{env,encoding:'utf8',stdio:'pipe'});
  t.after(() => {
    if (existsSync(join(env.AGENT_CONTEXT_HOME,'config.json'))) cli('stop');
    rmSync(home,{recursive:true,force:true});
  });
  const servers=[];
  const ctx={effect:fn=>fn(), mcpManager:{register(name,config){servers.push(config);return ()=>{};}}};
  const start=(config={})=>mountAgentContext(ctx,{serverName:'agent-context',...config},{env,homedir:home,port:0});
  return {home,env,cli,servers,start};
}
test('clean host, concurrent bootstrap, reattach, and real MCP handshake use one runtime',native,async t=>{
  const {home,env,cli,servers,start}=fixture(t);
  const launch=async()=>JSON.parse((await promisify(execFile)(bundled,['start','--init-if-missing','--port','0','--json'],{env})).stdout);
  const [a,b]=await Promise.all([launch(),launch()]);
  assert.equal(a.pid,b.pid);
  assert.equal(a.url,b.url);
  const first=start();
  assert.equal(first.source,'bundled');
  assert.ok(existsSync(join(first.vaultRoot,'AGENTS.md')));
  writeFileSync(join(first.vaultRoot,'wiki','existing.md'),'keep');
  assert.equal(start().vaultRoot,first.vaultRoot);
  assert.ok(existsSync(join(first.vaultRoot,'wiki','existing.md')));
  assert.equal(JSON.parse(cli('status','--json')).pid,a.pid);
  assert.ok(a.runtime.includes('dsh-oneclick-'));
  assert.notEqual(a.runtime, bundled);
  const config=servers[0];
  const call=async(method,params,id)=>{
    const response=await fetch(config.url,{method:'POST',headers:{...config.headers,'content-type':'application/json',accept:'application/json, text/event-stream'},
      body:JSON.stringify({jsonrpc:'2.0',id,method,params})});
    assert.ok(response.ok, String(response.status));
    return id ? (await response.json()).result : undefined;
  };
  assert.ok(await call('initialize',{protocolVersion:'2025-03-26',capabilities:{},clientInfo:{name:'smoke',version:'1'}},1));
  await call('notifications/initialized',{});
  assert.equal((await call('tools/list',{},2)).tools.length,8);
  assert.equal((await fetch(first.url+'/api/catalog',{headers:config.headers})).status,401);
});
test('stale remembered vault and invalid existing data never trigger replacement',native,t=>{
  const {home,env,start}=fixture(t);
  const dest=join(env.XDG_DATA_HOME,'agent-context','vault');
  mkdirSync(dest,{recursive:true});
  writeFileSync(join(dest,'mine'),'existing');
  assert.throws(()=>start(),/not an agent-context vault/);
  assert.ok(existsSync(join(dest,'mine')));
  mkdirSync(env.AGENT_CONTEXT_HOME,{recursive:true});
  writeFileSync(join(env.AGENT_CONTEXT_HOME,'web.json'),JSON.stringify({root:join(home,'gone')}));
  assert.throws(()=>start(),/saved web.json/);
});
test('old CLI on PATH is probed, explicit roots and the active service take priority',native,t=>{
  const {home,env,cli,start}=fixture(t);
  mkdirSync(env.PATH);
  const legacy=join(env.PATH,exe);
  writeFileSync(legacy,'#!/bin/sh\nexit 2\n');
  chmodSync(legacy,0o755);
  const original=join(home,'original');
  for(const dir of ['raw','wiki']) mkdirSync(join(original,dir),{recursive:true});
  const prior=JSON.parse(cli('start','--port','0','--root',original,'--json'));
  const registration=start();
  assert.equal(registration.source,'bundled');
  assert.equal(registration.vaultRoot,prior.root);
  assert.equal(registration.url,prior.url);
  assert.equal(existsSync(join(env.XDG_DATA_HOME,'agent-context','vault')),false);
});
