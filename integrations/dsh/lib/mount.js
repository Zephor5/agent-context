// Register one HTTP endpoint for the plugin's lifetime. The service itself
// outlives this registration and can have other clients.
import { ConfigError } from './resolve.js';
import { connect } from './vault.js';

export const SERVER_NAME_PATTERN = /^[A-Za-z0-9_-]{1,32}$/;

export function mountAgentContext(ctx, config = {}, options = {}) {
  const logger = ctx.logger;

  const serverName = typeof config.serverName === 'string' ? config.serverName.trim() : '';
  if (!SERVER_NAME_PATTERN.test(serverName)) {
    throw new ConfigError(
      `serverName must match ${SERVER_NAME_PATTERN.source}, got ${JSON.stringify(config.serverName ?? '')}`,
    );
  }

  const { binary, url, connection } = connect(config, options);
  ctx.effect(() => ctx.mcpManager.register(serverName, {
    transport: 'streamable-http',
    url: url + '/mcp',
    headers: { Authorization: 'Bearer ' + connection.mcp },
  }));

  logger?.info?.('agent-context: connected to shared service via ' + binary.source);
  return {
    registered: true, serverName, command: binary.path, vaultRoot: connection.root,
    source: binary.source, url, webToken: connection.web,
  };
}

export { ConfigError };
