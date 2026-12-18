"""Named text search. Compile typed inputs to the managed ZG argument dialect."""

import json
import re
import shlex
from pathlib import PurePosixPath

MAX_MATCHES = 100
MAX_REPLY_CHARS = 16_000

# The managed rg backend appends this footer only if it omitted results.
# A search_text caller can narrow the query but cannot change the head bound.
_RG_FOOTER = (
    "\n\nMore matches were omitted by the explicit output bound. "
    "Remove or increase the trailing `head` bound to see them."
)

TOOL = {
    "name": "search_text",
    "description": "Search repository file contents. Supply a literal query or set regex=true for a regular expression. Use globs to restrict paths. Do not write shell commands.",
    "inputSchema": {
        "type": "object",
        "required": ["query"],
        "additionalProperties": False,
        "properties": {
            "query": {
                "type": "string",
                "minLength": 1,
                "description": "Text to match, without command or options.",
            },
            "globs": {
                "type": "array",
                "items": {"type": "string"},
                "description": "Repository-relative paths or patterns, e.g. src/**/*.ts. Prefix exclusions with !.",
            },
            "regex": {
                "type": "boolean",
                "default": False,
                "description": "Use regular expressions. No lookaround or backreferences.",
            },
            "case_sensitive": {"type": "boolean", "default": False},
            "context_lines": {
                "type": "integer",
                "minimum": 0,
                "default": 0,
                "description": "Lines above and below a match.",
            },
            "side": {
                "type": "string",
                "enum": ["new", "old"],
                "default": "new",
                "description": "Reviewed new version or frozen base.",
            },
        },
    },
}


def dispatch(args, root):
    p = dict(args)
    # Keep literal file paths distinct from path patterns.
    if "path" in p:
        if "file_path" in p and p["file_path"] != p["path"]:
            raise ValueError("Conflicting file paths")
        p["file_path"] = p.pop("path")
    filters = []
    for key in ("glob", "globs", "file_patterns"):
        if key not in p:
            continue
        v = p.pop(key)
        if isinstance(v, str):
            v = json.loads(v) if v.strip().startswith('["') else [v]
        if not isinstance(v, list) or (key == "glob" and not v):
            raise ValueError("Expected a path or list of paths")
        if filters and filters[0] != v:
            raise ValueError("Conflicting file patterns")
        filters.append(v)
    if filters:
        p["file_patterns"] = filters[0]
    for src, dst in [("query", "search_text"), ("regex", "use_perl_regexp")]:
        if src in p:
            if dst in p and p[src] != p[dst]:
                raise ValueError("Use only " + src)
            p[dst] = p.pop(src)
    if not set(p) <= {
        "search_text",
        "use_perl_regexp",
        "file_patterns",
        "file_path",
        "context_lines",
        "case_sensitive",
    }:
        raise ValueError(
            "Use query, globs, regex, case_sensitive, context_lines and side only."
        )
    p.setdefault("use_perl_regexp", False)
    return to_rg(p, root)


def relative(value):
    return (
        isinstance(value, str)
        and bool(value.strip())
        and not PurePosixPath(value).is_absolute()
        and ".." not in PurePosixPath(value).parts
    )


def to_rg(args, root):
    value = args.get("search_text")
    if not isinstance(value, str) or not value.strip():
        raise ValueError("Provide a non-empty query")
    if args.get("file_path") == "" and args.get("file_patterns"):
        del args["file_path"]
    path = args.get("file_path")
    if relative(path) and (root / path).is_dir():
        patterns = args.get("file_patterns", [])
        if path.startswith(("!", ":")) or re.search(r"[\*?\[\]{}]", path):
            raise ValueError("Use globs for directory patterns")
        args["file_patterns"] = [*patterns, args.pop("file_path")]
    path = args.get("file_path")
    if "file_path" in args:
        if (
            not relative(path)
            or PurePosixPath(path) == PurePosixPath(".")
            or path.endswith("/")
            or (root / path).is_dir()
        ):
            raise ValueError(
                "file_path must name a repository-relative file; use file_patterns for directories"
            )
        path = PurePosixPath(path).as_posix()
    filters = args.get("file_patterns", [])
    if not isinstance(filters, list):
        raise TypeError("file_patterns must be an array of paths or glob patterns")
    included, excluded = [], []
    for pattern in filters:
        if not isinstance(pattern, str):
            raise TypeError("Expected a string in file_patterns")
        exclude = False
        for prefix in (":(exclude)", ":!", ":^", "!"):
            if pattern.startswith(prefix):
                exclude = True
                pattern = pattern[len(prefix) :]
                break
        if not relative(pattern) or pattern.startswith(":"):
            raise ValueError("Expected a repository-relative path or glob: " + pattern)
        pattern = pattern.removeprefix("./")
        if not pattern or pattern == ".":
            pattern = "**"
        elif pattern.endswith("/") or (root / pattern).is_dir():
            pattern = pattern.rstrip("/") + "/**"
        (excluded if exclude else included).append(("!" if exclude else "") + pattern)
    if path and filters:
        # Anchor the literal name. Even filenames containing glob syntax stay literal.
        included.append("/" + re.sub(r"([\\*?\[\]{}])", r"\\\1", path))
    globs = included + excluded
    for key in ("case_sensitive", "use_perl_regexp"):
        if key in args and type(args[key]) is not bool:
            raise ValueError(key + " must be a boolean")
    context = args.get("context_lines", 0)
    if type(context) is not int or context < 0:
        raise ValueError("context_lines must be a nonnegative integer")
    command = ["rg", "-n", "-s" if args.get("case_sensitive") else "-i"]
    if not args["use_perl_regexp"]:
        command.append("-F")
    if context:
        command.extend(["-C", str(context)])
    for glob in globs:
        command.extend(["-g", glob])
    command.extend(["-e", value])
    if path and not filters:
        command.extend(["--", path])
    # Managed rg applies head globally before rendering context, unlike -m
    # (per file). This is parsed by ZG, never sent to a shell.
    return "zvec_grep_rg", {"command": f"{shlex.join(command)} | head -{MAX_MATCHES}"}


def limit_reply(text):
    """Bound the whole search_text reply, including revision and truncation notice."""
    omitted = text.endswith(_RG_FOOTER)
    if omitted:
        text = text.removesuffix(_RG_FOOTER)
    if not omitted and len(text) <= MAX_REPLY_CHARS:
        return text

    note = (
        f"\n\nResults truncated (limits: {MAX_MATCHES} matching lines, "
        f"{MAX_REPLY_CHARS:,} characters). Narrow query or globs for more."
    )
    room = MAX_REPLY_CHARS - len(note)
    if len(text) <= room:
        return text + note

    # A minified line can exceed the entire budget. Keep its location and
    # continue to the next hit. Never present a partial line as source.
    lines = []
    matched = False
    for line in text.split("\n"):
        if len(line) > room:
            if matched and len(line) <= MAX_REPLY_CHARS:
                break
            marker = re.match(r"  \d+[:-]\t", line)
            if not marker:
                break
            line = marker[0] + "[source line omitted]"
            if len(line) > room:
                break
        lines.append(line)
        matched = matched or bool(re.match(r"  \d+:\t", line))
        room -= len(line) + 1
    return "\n".join(lines) + note
