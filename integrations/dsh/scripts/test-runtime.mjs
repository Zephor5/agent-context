// A development checkout may still contain the native/ cache from 0.2.2.
// Release CI sets REQUIRE_NATIVE and must exercise the freshly staged executable.
import { existsSync, readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

export const exe = process.platform === 'win32' ? 'agent-context.exe' : 'agent-context';
export const bundled = fileURLToPath(new URL('../native/' + process.platform + '-' + process.arch + '/' + exe, import.meta.url));
const manifest = new URL('../native/manifest.json', import.meta.url);
const version = JSON.parse(readFileSync(new URL('../package.json', import.meta.url))).agentContext.cliVersion;
const stale = existsSync(manifest) && JSON.parse(readFileSync(manifest)).version !== version;
export const native = {
  timeout: 45000,
  skip: !process.env.REQUIRE_NATIVE && (stale || !existsSync(bundled)) && 'stage the pinned CLI or build a native test executable',
};
