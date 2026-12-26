#!/usr/bin/env python3
"""PreToolUse hook untuk Antigravity (agy): blokir berkas rahasia dan minta konfirmasi perintah berisiko."""
# dibuat oleh setup_agents_umum.py

from __future__ import annotations

import fnmatch
import json
import re
import sys
from pathlib import PurePosixPath

SECRET_NAMES = (
    ".env",
    ".env.local",
    ".env.*.local",
    ".env.development",
    ".env.staging",
    ".env.production",
    ".envrc",
    "*.pem",
    "*.key",
    "*.p12",
    "*.pfx",
    "*.jks",
    "*.keystore",
    "id_rsa",
    "id_ed25519",
    ".netrc",
    ".pypirc",
    "credentials.json",
    "service-account*.json",
    "*.tfstate*",
)
ASK_COMMANDS = (
    "git push",
    "git reset --hard",
    "git clean",
    "npm publish",
    "pnpm publish",
    "yarn publish",
    "cargo publish",
    "twine upload",
    "gem push",
    "dotnet nuget push",
    "mvn deploy",
    "docker push",
    "kubectl apply",
    "kubectl delete",
    "terraform apply",
    "terraform destroy",
)
FILE_TOOLS = {
    "read_file",
    "view_file",
    "edit_file",
    "write_file",
    "replace_file_content",
    "multi_replace_file_content",
}
PATH_KEYS = ("Path", "TargetFile", "AbsolutePath", "path", "file_path")
SEGMENT_RE = re.compile(r"\s*(?:&&|\|\||;|\||\n)\s*")


def is_secret_path(raw: str) -> bool:
    norm = raw.replace("\\", "/")
    parts = [p for p in PurePosixPath(norm).parts if p not in ("", "/")]
    if not parts:
        return False
    if "secrets" in parts[:-1] or parts[-1] == "secrets":
        return True
    name = parts[-1]
    return any(fnmatch.fnmatch(name, pat) for pat in SECRET_NAMES)


def matched_ask_command(cmdline: str) -> str | None:
    for seg in SEGMENT_RE.split(cmdline.strip()):
        compact = " ".join(seg.split())
        for prefix in ASK_COMMANDS:
            if compact == prefix or compact.startswith(prefix + " "):
                return prefix
    return None


def main() -> int:
    try:
        payload = json.load(sys.stdin)
    except ValueError:
        print("{}")
        return 0

    call = payload.get("toolCall") or {}
    name = str(call.get("name") or "")
    args = call.get("args") or {}

    if name in FILE_TOOLS:
        for key in PATH_KEYS:
            value = args.get(key)
            if isinstance(value, str) and is_secret_path(value):
                print(json.dumps({"decision": "deny", "reason": f"Akses berkas rahasia diblokir: {value}"}))
                return 0
    elif name == "run_command":
        cmd = args.get("CommandLine") or args.get("command") or ""
        if isinstance(cmd, str) and (hit := matched_ask_command(cmd)):
            print(json.dumps({"decision": "ask", "reason": f"Perintah berisiko butuh konfirmasi: {hit}"}))
            return 0

    print(json.dumps({"decision": "allow"}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
