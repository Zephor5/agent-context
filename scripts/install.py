"""Bootstrap agent-context without changing PATH, shell profiles or another installation."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tempfile
from urllib.request import Request, urlopen

REPO = "Zephor5/agent-context"
API = f"https://api.github.com/repos/{REPO}/releases"
EXE = "agent-context.exe" if os.name == "nt" else "agent-context"
VERSION = r"\d+\.\d+\.\d+(?:-[a-zA-Z0-9.-]+)?"
CLIENTS = {"codex", "kiro", "kiro-crew", "antigravity", "agy"}


class Failure(Exception):
    def __init__(self, code, next_step):
        self.code = code
        self.next_step = next_step


def emit(obj, status=0):
    print(json.dumps({"schema": 1, **obj}, ensure_ascii=False))
    return status


def asset_name(system, machine):
    arch = {"x86_64": "x64", "amd64": "x64", "arm64": "arm64", "aarch64": "arm64"}.get(machine.lower())
    os_name = {"Darwin": "darwin", "Linux": "linux", "Windows": "win32"}.get(system)
    if not arch or not os_name or (system == "Windows" and arch != "x64"):
        raise Failure("unsupported_platform", "build_from_source")
    return f"agent-context-{os_name}-{arch}" + (".exe" if system == "Windows" else "")


def fetch(url, limit):
    try:
        with urlopen(Request(url, headers={"User-Agent": "agent-context-setup"}), timeout=60) as response:
            if not response.geturl().startswith("https://"):
                raise Failure("insecure_redirect", "check_release")
            data = response.read(limit + 1)
    except OSError:
        raise Failure("download_failed", "check_network_or_use_source")
    if len(data) > limit:
        raise Failure("oversized_download", "check_release")
    return data


def release(version):
    # Plugin releases share this repository. Never use /releases/latest.
    if version:
        if not re.fullmatch(VERSION, version):
            raise Failure("invalid_version", "use_exact_cli_version")
        tag = "cli-v" + version
        entry = json.loads(fetch(f"{API}/tags/{tag}", 2_000_000))
        if entry.get("tag_name") != tag or entry.get("draft"):
            raise Failure("wrong_release", "check_release")
        return entry
    releases = json.loads(fetch(API + "?per_page=100", 12_000_000))
    stable = [r for r in releases if not r.get("draft") and not r.get("prerelease")
              and re.fullmatch(r"cli-v\d+\.\d+\.\d+", r.get("tag_name", ""))]
    if not stable:
        raise Failure("no_stable_cli", "use_source_or_pin_a_published_rc")
    return max(stable, key=lambda r: tuple(map(int, r["tag_name"][5:].split("."))))


def download(entry):
    name = asset_name(platform.system(), platform.machine())
    asset = next((a for a in entry["assets"] if a["name"] == name), None)
    url = f"https://github.com/{REPO}/releases/download/{entry['tag_name']}/{name}"
    if not asset or asset.get("browser_download_url") != url:
        raise Failure("asset_missing", "check_release")
    data = fetch(url, 128 * 1024 * 1024)
    if not data or asset.get("digest") != "sha256:" + hashlib.sha256(data).hexdigest():
        raise Failure("digest_mismatch", "do_not_run_asset")
    return data


def build():
    repo = Path(__file__).resolve().parents[1]
    if not (repo / "Cargo.toml").is_file() or not shutil.which("cargo"):
        raise Failure("build_unavailable", "use_checkout_with_rust_or_published_cli")
    run = subprocess.run(["cargo", "build", "--locked", "--release", "--bin", "agent-context",
                          "--message-format=json"], cwd=repo, stdout=subprocess.PIPE,
                         stderr=subprocess.PIPE, check=False)
    if not run.returncode:
        for line in run.stdout.splitlines():
            message = json.loads(line)
            if message.get("executable") and message.get("target", {}).get("name") == "agent-context":
                return Path(message["executable"]).read_bytes()
    raise Failure("build_failed", "run_cargo_build_locked_release")


def compatible(path):
    try:
        probe = subprocess.run([str(path), "capabilities", "--json"], capture_output=True,
                               timeout=10, check=True)
        data = json.loads(probe.stdout)
        return data["name"] == "agent-context" and data["setup"]["schema"] == 1
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError):
        return False


def install(data, directory):
    # Use a build-specific slot. The previous executable remains available
    # for rollback, including on Windows where a running exe is locked.
    dest = directory / hashlib.sha256(data).hexdigest()[:16] / EXE
    if dest.is_symlink() or dest.parent.is_symlink():
        raise Failure("unsafe_destination", "inspect_install_directory")
    dest.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    if not dest.exists():
        with tempfile.TemporaryDirectory(dir=dest.parent) as tmp:
            stage = Path(tmp) / EXE
            stage.write_bytes(data)
            stage.chmod(0o700)
            if not compatible(stage):
                raise Failure("unsupported_cli", "choose_setup_capable_cli")
            try:
                os.link(stage, dest)
            except FileExistsError:
                pass
    if dest.read_bytes() != data or not compatible(dest):
        raise Failure("install_conflict", "inspect_install_directory")
    return dest


def remembered(directory):
    pointer = directory / "current"
    if not pointer.is_file() or pointer.is_symlink():
        return None
    slot = pointer.read_text(encoding="ascii").strip()
    if not re.fullmatch("[a-f0-9]{16}", slot):
        raise Failure("install_conflict", "inspect_install_directory")
    path = directory / slot / EXE
    if not path.is_file():
        return None
    if path.is_symlink() or path.parent.is_symlink() or hashlib.sha256(path.read_bytes()).hexdigest()[:16] != slot:
        raise Failure("install_conflict", "inspect_install_directory")
    return path


def remember(path):
    directory = path.parent.parent
    with tempfile.TemporaryDirectory(dir=directory) as tmp:
        pending = Path(tmp) / "current"
        pending.write_text(path.parent.name, encoding="ascii")
        pending.replace(directory / "current")


class Parser(argparse.ArgumentParser):
    def error(self, message):
        raise Failure("invalid_arguments", "show_installer_help")


def main():
    parser = Parser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--client", required=True, action="append", help="codex,kiro,agy")
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--version", help="pin an exact published CLI version, including a prerelease")
    group.add_argument("--source", action="store_true", help="build the local checkout with Cargo")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--apply", action="store_true")
    mode.add_argument("--dry-run", action="store_true")
    mode.add_argument("--check", action="store_true")
    mode.add_argument("--rollback", action="store_true")
    parser.add_argument("--root", type=Path, help="existing vault")
    parser.add_argument("--port", type=int)
    parser.add_argument("--rules", action="store_true")
    parser.add_argument("--auto-capture", action="store_true", help="requires standing authorization")
    parser.add_argument("--json", action="store_true", help="JSON output is the default")
    args = parser.parse_args()
    if ((args.check or args.rollback) and (args.source or args.version)) or (args.rollback and (args.rules or args.auto_capture or args.port is not None)):
        raise Failure("invalid_arguments", "check_or_rollback_uses_installed_cli")
    clients = [c for group in args.client for c in group.split(",")]
    if not set(clients) <= CLIENTS or (args.port is not None and not 0 <= args.port <= 65535):
        raise Failure("invalid_arguments", "check_client_and_port")
    options = ["setup", "--client", ",".join(clients), "--json"]
    if args.root:
        options.extend(["--root", str(args.root.absolute())])
    if args.port is not None:
        options.extend(["--port", str(args.port)])
    if args.rules:
        options.append("--rules")
    if args.auto_capture:
        options.append("--auto-capture")

    directory = Path(os.environ.get("AGENT_CONTEXT_HOME") or
                     (Path(os.environ.get("XDG_DATA_HOME") or
                           (os.environ.get("LOCALAPPDATA") if os.name == "nt" else None)
                           or Path.home() / ".local/share") / "agent-context"))
    if not directory.is_absolute():
        raise Failure("invalid_home", "use_absolute_data_directory")

    path = None
    installed = False
    if not args.source and not args.version:
        for candidate in [remembered(directory / "bin"), shutil.which(EXE), Path.home() / ".cargo/bin" / EXE]:
            if candidate and Path(candidate).is_absolute() and compatible(candidate):
                path = Path(candidate)
                break
    if not path and (args.check or args.rollback):
        raise Failure("not_installed", "locate_setup_capable_cli")
    if not path and not args.apply:
        return emit({"ok": True, "mode": "preview", "changed": False, "clients": clients,
                     "install": "source" if args.source else "release", "directory": str(directory),
                     "next": "apply", "verified": False})
    if not path:
        data = build() if args.source else download(release(args.version))
        path = install(data, directory / "bin")
        installed = True
    operation = "--apply" if args.apply else "--check" if args.check else "--rollback" if args.rollback else "--dry-run"
    run = subprocess.run([str(path), *options, operation],
                         capture_output=True, timeout=120)
    try:
        result = json.loads(run.stdout)
    except ValueError:
        raise Failure("cli_failed", "check_cli_version")
    if installed and run.returncode == 0:
        remember(path)
    return emit({**result, "cli_path": str(path)}, run.returncode)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Failure as exc:
        sys.exit(emit({"ok": False, "code": exc.code, "next": exc.next_step}, 2))
    except (OSError, ValueError, KeyError, subprocess.SubprocessError):
        sys.exit(emit({"ok": False, "code": "install_failed", "next": "inspect_release_and_local_permissions"}, 2))
