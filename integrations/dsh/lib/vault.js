// The CLI owns vault discovery, first-run races, the runtime lock and the
// connection contract. Only the Host may see the scoped connection details.
import { execFileSync } from 'node:child_process';
import { bundledBinary, ConfigError, resolveBinary, resolveVault } from './resolve.js';

function invoke(file, args, env) {
  return JSON.parse(execFileSync(file, args, {
    env, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true, timeout: 25000,
  }));
}

export function connect(config, options = {}) {
  const env = { ...(options.env ?? process.env) };
  for (const k of ['GIT_DIR', 'GIT_WORK_TREE', 'GIT_INDEX_FILE', 'GIT_COMMON_DIR']) delete env[k];
  const explicit = resolveVault(config.vaultRoot) ?? resolveVault(env.AGENT_CONTEXT_ROOT);
  delete env.AGENT_CONTEXT_ROOT;
  const binary = resolveBinary(config.binaryPath, options);
  if (!binary) throw new ConfigError('no executable for this platform; install the packaged plugin or set binaryPath');
  const call = options.invoke ?? invoke;
  const supports = (candidate) => {
    try {
      const info = call(candidate.path, ['capabilities', '--json'], env);
      return info.name === 'agent-context' && info.api === 1 && info.streamableHttp;
    } catch {
      return false;
    }
  };
  let selected = binary;
  if (!supports(binary)) {
    // Auto-discovered 0.1.x installations have no HTTP capability. Never
    // replace an explicitly pinned executable or hide real startup errors.
    if (binary.source === 'config') {
      throw new ConfigError('binaryPath lacks service API 1. Upgrade the CLI or clear binaryPath to use the bundled runtime.');
    }
    selected = bundledBinary(options);
    if (!selected || binary.source === 'bundled' || !supports(selected)) {
      throw new ConfigError('a shared-service capable CLI is required (API 1)');
    }
  }
  const args = ['start', '--json', '--credentials'];
  if (explicit) args.push('--root', explicit.root, '--add-vault');
  else args.push('--init-if-missing');
  if (options.port !== undefined) args.push('--port', String(options.port));
  let result;
  try {
    result = call(selected.path, args, env);
  } catch (err) {
    // execFile errors can contain private stdout. Only surface CLI diagnostics.
    throw new ConfigError(String(err.stderr || 'shared service failed to start; run agent-context doctor').trim());
  }
  const { api, running, url, connection } = result;
  if (api !== 1 || !running || !/^http:\/\/127\.0\.0\.1:\d+$/.test(url) ||
      !connection?.root || ![connection.mcp, connection.web].every(t => /^[0-9a-f]{64}$/.test(t))) {
    throw new ConfigError('invalid service endpoint or incompatible service API');
  }
  return { binary: selected, url, connection };
}
