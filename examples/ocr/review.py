"""Build both ZG indexes and run an unmodified OCR v1.14.6 on one local PR."""

import argparse
import hashlib
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
from contextlib import contextmanager
from pathlib import Path

from gateway import NAMES, gateway
from side_mcp import worktree

HERE = Path(__file__).resolve().parent
FLAGS = [
    "--index",
    "--graph=true",
    "--embedding",
    "local/potion-code-16m-v2",
    "--mode",
    "direct",
    "--color",
    "never",
]


def git(repo, *args):
    return subprocess.check_output(["git", "-C", repo, *args], text=True).strip()


def freeze(repo, root, rev):
    if not root.exists():
        root.mkdir()
        git(root, "init", "-q")
        objects = Path(
            git(repo, "rev-parse", "--path-format=absolute", "--git-path", "objects")
        )
        (root / ".git/objects/info/alternates").write_text(str(objects) + "\n")
        if (objects.parent / "shallow").exists():
            shutil.copyfile(objects.parent / "shallow", root / ".git/shallow")
        git(root, "-c", "core.hooksPath=/dev/null", "checkout", "--detach", "-q", rev)
    worktree(root, rev)
    if git(root, "ls-files", "--others", "--exclude=.zvec-grep/"):
        raise RuntimeError(f"Unexpected files in {root}")


def index(zg, root, env):
    marker = root / ".git/zg-ready"
    if not marker.exists():
        proc = subprocess.run(
            [zg, *FLAGS],
            check=False,
            cwd=root,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        print(proc.stdout, file=sys.stderr)
        if proc.returncode or not re.search(r"\b0 failed\b", proc.stdout):
            raise RuntimeError(f"Incomplete index in {root}")
    m = json.loads((root / ".zvec-grep/manifest.json").read_text())
    if (
        not m["index"]["descriptor"]["graphIndexing"]
        or Path(m["sourceRoot"]["recordedPath"]).resolve() != root
    ):
        raise RuntimeError(f"Invalid graph or root in {root}")
    subprocess.run(
        [zg, "--status", "--check-ready", "--mode", "direct", "--color", "never"],
        cwd=root,
        env=env,
        stdout=sys.stderr,
        check=True,
    )
    marker.touch()


@contextmanager
def daemon(zg, env):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        addr = f"127.0.0.1:{sock.getsockname()[1]}"

    def server(*args):
        subprocess.run(
            [zg, "--server", *args], env=env, stdout=sys.stderr, check=True, timeout=60
        )

    server("on", "--listen", addr, "--mcp-toolset", "full")
    try:
        yield
    finally:
        server("off")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("repo", "state", "zg"):
        parser.add_argument("--" + key, type=Path, required=True)
    parser.add_argument("--base", required=True)
    parser.add_argument("--head", required=True)
    parser.add_argument("--ocr", default="ocr")
    parser.add_argument("--prepare-only", action="store_true")
    a = parser.parse_args()
    os.umask(0o077)
    os.environ.update(
        GIT_LFS_SKIP_SMUDGE="1", GIT_NO_LAZY_FETCH="1", GIT_TERMINAL_PROMPT="0"
    )
    zg = a.zg.resolve(strict=True)
    state = a.state.resolve()
    repo = a.repo.resolve(strict=True)
    if state.is_relative_to(repo):
        parser.error("Choose a state directory outside the source repository")

    def commit(ref):
        return git(repo, "rev-parse", "--verify", "--end-of-options", ref + "^{commit}")

    base, head = commit(a.base), commit(a.head)
    revisions = {"old": git(repo, "merge-base", base, head), "new": head}
    key = hashlib.sha256(zg.read_bytes())
    key.update(json.dumps([str(repo), base, revisions, FLAGS]).encode())
    pair = state / key.hexdigest()
    pair.mkdir(parents=True, exist_ok=True)
    env = {
        k: v
        for k, v in os.environ.items()
        if not k.startswith(("OCR_", "OPENAI_", "ANTHROPIC_", "JUDGE_", "ZVEC_GREP_"))
    }
    cache = os.environ.get("ZVEC_GREP_MODEL_CACHE", str(state / "models"))
    env.update(
        ZVEC_GREP_MODEL_CACHE=str(Path(cache).resolve()),
        ZVEC_GREP_MCP_TOOLSET="full",
        RUST_MIN_STACK="67108864",
    )
    args = [str(HERE / "side_mcp.py"), "--zg", str(zg)]
    with tempfile.TemporaryDirectory(dir=state) as temp:
        profile = Path(temp)
        env["ZVEC_GREP_HOME"] = str(profile / "runtime")
        for side, rev in revisions.items():
            root = pair / side
            print(side, rev, root, file=sys.stderr)
            freeze(repo, root, rev)
            index(zg, root, env)
            args.extend(["--" + side + "-root", str(root), "--" + side + "-rev", rev])
        if a.prepare_only:
            return
        mcp = {
            "type": "stdio",
            "command": sys.executable,
            "args": args,
            "tools": NAMES,
            "env": [k + "=" + v for k, v in env.items() if k.startswith("ZVEC_GREP_")],
        }
        config = profile / ".opencodereview/config.json"
        config.parent.mkdir()
        config.write_text(json.dumps({"mcp_servers": {"zvec_grep": mcp}}))
        ocr = shutil.which(a.ocr)
        if not ocr:
            parser.error("OCR binary not found")
        new = pair / "new"
        cmd = [
            str(Path(ocr).resolve()),
            "review",
            "--repo",
            new,
            "--from",
            base,
            "--to",
            head,
            "--format",
            "json",
            "--audience",
            "agent",
            "--concurrency",
            "4",
            "--timeout",
            "60",
            "--max-tools",
            "150",
            "--effort",
            "low",
        ]
        with (
            gateway(os.environ["OCR_LLM_URL"], os.environ["OCR_LLM_TOKEN"]) as (
                url,
                token,
            ),
            daemon(zg, env),
        ):
            child = dict(
                env,
                HOME=temp,
                OCR_NO_UPDATE="1",
                OCR_USE_ANTHROPIC="false",
                OCR_LLM_MODEL=os.environ.get("OCR_LLM_MODEL", "qwen3.8-flash"),
                OCR_LLM_URL=url,
                OCR_LLM_TOKEN=token,
                AACR_WORKSPACE_ROOT=str(new),
            )
            subprocess.run(cmd, cwd=new, env=child, check=True)


if __name__ == "__main__":
    main()
