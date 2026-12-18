"""Model request adaptation for OCR v1.14.6. No tool call rewriting on replies."""

import json
import re
import secrets
import threading
import urllib.error
import urllib.request
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

NAMES = [
    "search_text",
    "semantic_search",
    "find_callers",
    "find_callees",
    "find_definition",
]
HINT = (
    "Use the search tools as needed. Choose find_callers to trace affected callers and check how they use changed behavior. "
    "Choose find_callees to inspect downstream side effects and error propagation. "
    "Choose find_definition with symbol to check the actual declaration, signature and source, especially for ambiguous names. "
    "Use search_text for literals or regex; semantic_search finds code by meaning. "
    "When you need to look up a function or method definition, you MUST first call find_definition with symbol set to the function or method name. "
    "When you need to find who calls a function or method, you MUST first call find_callers with symbol set to its name. "
    "For these two tasks, do not substitute text search or file_read for the required lookup. Use them afterwards to inspect context or fill gaps if needed."
)

HEADING = "### Available Tools (reference only — do not call)"
BLOCK = re.compile(r"(?m)^- \*\*(\w+)\*\*: ")


def catalog(text):
    start = text.index(HEADING) + len(HEADING)
    end = text.index("\n## ", start)
    content = text[start:end]
    matches = list(BLOCK.finditer(content))
    blocks = {
        m[1]: content[
            m.start() : (
                matches[i + 1].start() if i + 1 < len(matches) else len(content)
            )
        ].strip()
        for i, m in enumerate(matches)
    }
    return start, end, blocks


def updated(text):
    return text.replace(
        "use code_search/file_read to verify or inspect the old version.",
        "use zvec_grep_rg to verify text in the new version, or file_read with side=old to inspect the old version.",
    ).replace("code_search", "search_text")


def prepare(body):
    tools = {t["function"]["name"]: t for t in body.get("tools", [])}
    main = "code_search" in tools
    planned = False

    def order(items):
        return [
            s
            for n in items
            if n not in NAMES
            for s in (NAMES if n == "code_search" else [n])
        ]

    if main:
        if not set(NAMES) <= tools.keys():
            raise ValueError("Missing MCP tools in main review")
        body["tools"] = [tools[n] for n in order(tools)]
        for t in body["tools"]:
            f = t["function"]
            if "description" in f:
                f["description"] = updated(f["description"])
        if "code_search" in str(body["tools"]):
            raise ValueError("Unexpected code_search reference")
    for m in body["messages"]:
        if m["role"] not in ("system", "user") or not isinstance(m.get("content"), str):
            continue
        s = m["content"]
        if m["role"] == "system" and HEADING in s:
            i, j, blocks = catalog(s)
            if not set(NAMES + ["code_search"]) <= blocks.keys():
                raise ValueError("Missing tools in plan catalog")
            s = (
                s[:i]
                + "\n"
                + "\n\n".join(blocks[n] for n in order(blocks))
                + "\n\n"
                + s[j:]
            )
            planned = True
        if "code_search" in s:
            s = "".join(
                part if part.startswith("<review_files>") else updated(part)
                for part in re.split(
                    "(<review_files>.*?</review_files>)", s, flags=re.DOTALL
                )
            )
        m["content"] = s
    if main or planned:
        next(m for m in body["messages"] if m["role"] == "system")["content"] += (
            "\n" + HINT
        )
    return main, planned


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


@contextmanager
def gateway(base_url, token):
    local_key = secrets.token_hex(32)
    endpoint = base_url.rstrip("/") + "/chat/completions"

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            if self.path != "/v1/chat/completions":
                return self.send_error(404)
            if not secrets.compare_digest(
                self.headers.get("Authorization", ""), "Bearer " + local_key
            ):
                return self.send_error(403)
            try:
                size = int(self.headers["Content-Length"])
                if size <= 0:
                    raise ValueError("Missing body")
                body = json.loads(self.rfile.read(size))
                prepare(body)
            except (ValueError, TypeError, KeyError, AttributeError, StopIteration):
                return self.send_error(
                    400, "Unexpected OCR request or missing MCP tools"
                )
            req = urllib.request.Request(
                endpoint,
                data=json.dumps(body).encode(),
                headers={
                    "Authorization": "Bearer " + token,
                    "Content-Type": "application/json",
                },
            )
            try:
                response = urllib.request.build_opener(NoRedirect()).open(
                    req, timeout=1800
                )
            except urllib.error.HTTPError as error:
                response = error
            except OSError:
                return self.send_error(502)
            with response:
                self.send_response(response.status)
                self.send_header(
                    "Content-Type",
                    response.headers.get("Content-Type", "application/json"),
                )
                self.end_headers()
                while chunk := response.read1(65536):
                    self.wfile.write(chunk)

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}/v1", local_key
        finally:
            server.shutdown()
            thread.join()
