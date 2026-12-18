"""Expose the read-only ZG search tools over stdio for a frozen pair of Git worktrees."""

import argparse
import json
import os
import subprocess
import sys
import threading
from pathlib import Path

from text_tool import TOOL as TEXT_TOOL
from text_tool import dispatch, limit_reply

TOOLS = (
    "semantic_search",
    "find_callers",
    "find_callees",
    "zvec_grep_rg",
    "find_definition",
)


def worktree(path, revision):
    root = path.resolve(strict=True)

    def git(*args):
        return subprocess.check_output(
            ["git", "-C", str(root), *args], text=True
        ).strip()

    if Path(git("rev-parse", "--show-toplevel")).resolve() != root:
        raise ValueError(f"Expected the root of a Git worktree: {root}")
    if git("rev-parse", "--verify", "HEAD^{commit}") != revision:
        raise ValueError(
            f"Worktree does not match the frozen comparison commit {revision}: {root}"
        )
    git("diff", "--quiet", "HEAD", "--")
    return root, revision


def model_tool(tool):
    tool["description"] = (
        tool["description"]
        .replace(
            "For literal text or regex use code_search;",
            "For literal text or regex use zvec_grep_rg;",
        )
        .replace(
            "Index covers the PR target (new) version only. Empty results do not prove absence; "
            "use code_search/file_read to verify or inspect the old version.",
            "Use side to select the version. Empty results do not prove absence; "
            "use zvec_grep_rg or file_read on the same side to verify.",
        )
    )
    schema = tool["inputSchema"]
    schema["properties"].pop("root", None)
    schema["properties"]["side"] = {
        "type": "string",
        "enum": ["new", "old"],
        "default": "new",
        "description": "Search the reviewed new version or the frozen comparison base (old).",
    }
    if "required" in schema:
        schema["required"] = [name for name in schema["required"] if name != "root"]
    return tool


def serve(zg, sides):
    backend = subprocess.Popen(
        [str(zg), "--server", "--stdio"],
        cwd=sides["new"][0],
        env=dict(os.environ, ZVEC_GREP_MCP_TOOLSET="full"),
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
        bufsize=1,
    )
    pending = {}
    lock = threading.Lock()

    def emit(message):
        with lock:
            print(json.dumps(message, ensure_ascii=False), flush=True)

    def forward_requests():
        try:
            for line in sys.stdin:
                request = json.loads(line)
                method = request.get("method")
                side = None
                tool = None
                if method == "tools/call":
                    params = request.get("params", {})
                    tool = params.get("name")
                    arguments = params.setdefault("arguments", {})
                    try:
                        if not isinstance(arguments, dict):
                            raise TypeError(
                                "Expected a public search tool and an arguments object"
                            )
                        side = arguments.pop("side", "new")
                        if side not in ("new", "old") or "root" in arguments:
                            raise ValueError(
                                "Use side=new or side=old; root is set by the comparison"
                            )
                        if tool == "search_text":
                            tool_name, arguments = dispatch(arguments, sides[side][0])
                            params.update(name=tool_name, arguments=arguments)
                        elif tool not in TOOLS or tool == "zvec_grep_rg":
                            raise ValueError("Unknown ZG tool")
                        arguments["root"] = str(sides[side][0])
                    except (TypeError, ValueError) as exc:
                        emit(
                            {
                                "jsonrpc": "2.0",
                                "id": request.get("id"),
                                "error": {"code": -32602, "message": str(exc)},
                            }
                        )
                        continue
                if method and "id" in request:
                    pending[request["id"]] = (method, side, tool)
                backend.stdin.write(json.dumps(request) + "\n")
                backend.stdin.flush()
        finally:
            backend.stdin.close()

    threading.Thread(target=forward_requests, daemon=True).start()
    try:
        for line in backend.stdout:
            reply = json.loads(line)
            if "method" not in reply and "id" in reply:
                method, side, tool = pending.pop(reply["id"], (None, None, None))
                result = reply.get("result", {})
                if method == "tools/list" and "tools" in result:
                    tools = [
                        model_tool(t) for t in result["tools"] if t["name"] in TOOLS
                    ]
                    if {tool["name"] for tool in tools} != set(TOOLS):
                        raise RuntimeError(
                            "Expected the experimental ZG build with all five tools"
                        )
                    tools = [
                        TEXT_TOOL if t["name"] == "zvec_grep_rg" else t for t in tools
                    ]
                    for t in tools:
                        t["description"] = t["description"].replace(
                            "zvec_grep_rg", "search_text"
                        )
                    result["tools"] = sorted(
                        tools, key=lambda tool: tool["name"] == "find_definition"
                    )
                elif method == "tools/call" and "content" in result:
                    label = f"SIDE: {side}\nREVISION: {sides[side][1]}\n"
                    blocks = result["content"]
                    if blocks and blocks[0].get("type") == "text":
                        blocks[0]["text"] = label + blocks[0]["text"]
                    else:
                        blocks.insert(0, {"type": "text", "text": label})
                    if tool == "search_text" and not result.get("isError"):
                        blocks[0]["text"] = limit_reply(blocks[0]["text"])
            emit(reply)
    finally:
        if backend.poll() is None:
            backend.terminate()
        backend.wait()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--zg", type=Path, required=True)
    for name in ("new", "old"):
        parser.add_argument(f"--{name}-root", type=Path, required=True)
        parser.add_argument(
            f"--{name}-rev", required=True, help="Full frozen Git commit ID"
        )
    args = parser.parse_args()
    serve(
        args.zg.resolve(strict=True),
        {
            "new": worktree(args.new_root, args.new_rev),
            "old": worktree(args.old_root, args.old_rev),
        },
    )
