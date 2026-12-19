// Keep browser requests on the Host bridge. Only this process sees the Web credential.
const hosts = new WeakMap();
function vaults(ctx) {
  // Cordis 4.2 exposes Context.root as a global symbol. Reading the old
  // string key first throws on plugin contexts before a fallback can run.
  const root = ctx[Symbol.for('cordis.root')] ?? ctx.root ?? ctx;
  if (!hosts.has(root)) hosts.set(root, new Map());
  return hosts.get(root);
}

function backend({url, webToken}) {
  const controller = new AbortController();
  return {
    async request({path, method, body}) {
      const response = await fetch(url + path, {
        method, redirect: 'error',
        signal: AbortSignal.any([controller.signal, AbortSignal.timeout(60000)]),
        headers: { 'content-type': 'application/json', 'x-agent-context': '1',
                   authorization: 'Bearer ' + webToken },
        ...(method === 'GET' || body === undefined ? {} : { body: JSON.stringify(body) }),
      });
      const text = await response.text();
      try {
        return { status: response.status, body: JSON.parse(text) };
      } catch {
        // Keep upstream failures distinct from transport errors. A successful
        // response without JSON cannot be consumed by the workbench.
        const status = response.status >= 400 ? response.status : 502;
        return { status, body: { error: text.trim() || 'HTTP ' + response.status } };
      }
    },
    close() { controller.abort(); },
  };
}

export function attachVault(ctx, registration) {
  const list = vaults(ctx);
  const server = backend(registration);
  list.set(registration.serverName, server);
  return () => {
    if (list.get(registration.serverName) === server) list.delete(registration.serverName);
    server.close();
  };
}

export const inject = ['connection'];
export function apply(ctx) {
  const list = vaults(ctx);
  const headers = { 'cache-control': 'no-store' };
  const json = (body, status = 200) => Response.json(body, { status, headers });
  ctx.effect(() =>
    ctx.connection.fetch.register({
      path: '/api/agent-context/vaults',
      methods: ['GET'],
      requestBody: 'buffered',
      fetch: async () => json([...list.keys()]),
    }),
  );
  ctx.effect(() =>
    ctx.connection.fetch.register({
      path: '/api/agent-context/request',
      methods: ['POST'],
      requestBody: 'buffered',
      async fetch(req) {
        if (
          req.headers.get('content-type')?.split(';')[0] !== 'application/json' ||
          req.headers.get('x-agent-context') !== '1'
        )
          return json({ error: 'Expected an Agent Context request' }, 415);
        const input = await req.json().catch(() => null);
        if (
          !input ||
          typeof input.path !== 'string' ||
          !/^\/api\/(catalog|document|board|preview|git)(\?|$)/.test(input.path) ||
          !['GET', 'POST', 'PUT', 'DELETE'].includes(input.method)
        )
          return json({ error: 'Invalid Web API request' }, 400);
        const server = list.get(input.vault);
        if (!server) return json({ error: 'Knowledge base unavailable' }, 404);
        try {
          const reply = await server.request({ path: input.path, method: input.method, body: input.body });
          return json(reply.body, reply.status);
        } catch (error) {
          return json({ error: error.message }, 503);
        }
      },
    }),
  );
}
