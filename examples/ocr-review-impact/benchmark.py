"""Run six paired AACR-Bench v2.1 reviews or summarize the historical full benchmark."""

import argparse
import asyncio
import csv
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
CASES = json.loads((HERE / "cases.json").read_text())
MODELS = ("qwen3.8-flash", "qwen3.7-max")
ARMS = ("ocr", "zg")
ORDER = [(0, 0), (1, 1), (0, 1), (1, 0)]
BENCH = "93c953cb5abf6bebe2c24871fd9a8000c865e84d"
DATA_SHA = "9a875d8faaf03c04a2e206c81a578cb60a919b4b645a21fe8a9803972d54fca0"
FLAGS = [
    "--format",
    "json",
    "--audience",
    "human",
    "--concurrency",
    "4",
    "--timeout",
    "60",
    "--max-tools",
    "150",
    "--effort",
    "low",
]
LOOKUPS = {"file_read", "file_read_diff", "code_search", "file_find"}


def check(ok, message):
    if not ok:
        raise RuntimeError(message)


def read(path):
    return json.loads(path.read_text(encoding="utf-8"))


def write(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    tmp.replace(path)


def slug(case):
    return case["repo"].replace("/", "__") + "-" + str(case["pr"])


def git(repo, *args):
    return subprocess.check_output(["git", "-C", repo, *args], encoding="utf-8").removesuffix("\n")


def verify_checkout(repo, c):
    check(git(repo, "rev-parse", "HEAD") == c["head"], f"Wrong HEAD in {repo}")
    check(
        git(repo, "merge-base", c["base"], c["head"]) == c["merge_base"],
        f"Unexpected merge base in {repo}. Fetch more history.",
    )
    check(
        not git(repo, "status", "--porcelain", "--untracked-files=no"),
        f"Tracked files changed in {repo}",
    )


def prepare(work, zg, c):
    repo = work / "repos" / slug(c)
    if not repo.exists():
        # Never reset a pre-existing checkout. All six merge bases are within 128 commits.
        repo.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=repo.parent) as temp:
            stage = Path(temp) / "checkout"
            git(repo.parent, "init", "-q", str(stage))
            git(stage, "remote", "add", "origin", f"https://github.com/{c['repo']}.git")
            git(stage, "fetch", "--no-tags", "--depth=128", "origin", c["base"], c["head"])
            git(stage, "checkout", "-q", "--detach", c["head"])
            verify_checkout(stage, c)
            stage.rename(repo)
    verify_checkout(repo, c)
    revs = [c["merge_base"], c["head"]]
    files = git(repo, "diff", "--name-only", "--diff-filter=ACMRT", *revs).splitlines()
    check(set(c["files"]) <= set(files), f"Missing review files in {repo}")
    if len(c["files"]) == 1:
        print(slug(c), "single file, graph check disabled")
        return
    cmd = [
        zg,
        "--index",
        "--graph=true",
        "--embedding",
        "local/potion-code-16m-v2",
        "--mode",
        "direct",
        "--color",
        "never",
        "--no-ignore",
        "--max-filesize",
        "2M",
    ]
    for name in files:
        cmd += ["-g", "/" + name]
    subprocess.run(cmd, cwd=repo, check=True)
    # Probe the same graph without any model. Actual OCR requests use its own groups.
    req = {"files": c["files"], "diffs": {f: git(repo, "diff", *revs, "--", f) for f in c["files"]}}
    path = work / "requests" / (slug(c) + ".json")
    write(path, req)
    output = subprocess.check_output(
        [zg, "--review-impact", "--root", repo, "--input", path], cwd=repo, timeout=30
    )
    result = json.loads(output)
    check(result["status"] != "incomplete_index" and not result["omitted_files"], result)
    print(slug(c), result["status"], len(result["relations"]), "relations", flush=True)


def instance_file(folder, c):
    return folder / "results" / "instances" / (c["instance_id"] + ".json")


def validate(r, model, c):
    check(
        r["status"] == "complete" and r["llm"]["model"] == model,
        f"Incomplete review or unexpected model for {slug(c)}",
    )
    files = sorted(f for group in r["groups"] for f in group["files"])
    check(files == sorted(c["files"]), f"Unexpected OCR scope for {slug(c)}")


def verify_run(args):
    # Resuming must never pool reviews from different builds or datasets.
    def digest(path):
        with path.open("rb") as stream:
            return hashlib.file_digest(stream, "sha256").hexdigest()

    manifest = args.work / "manifest.json"
    config = {
        "ocr": digest(args.ocr),
        "zg": digest(args.zg),
        "flags": FLAGS,
        "models": list(MODELS),
        "cases": digest(HERE / "cases.json"),
    }
    if manifest.exists():
        check(read(manifest) == config, "Experiment configuration changed. Use a new --work directory.")
    else:
        write(manifest, config)
    help_text = subprocess.check_output([args.ocr, "review", "--help"], text=True)
    check("--zg-review-impact" in help_text, "Apply the OCR patch first.")
    for c in CASES:
        repo = args.work / "repos" / slug(c)
        verify_checkout(repo, c)
        if len(c["files"]) > 1:
            check((repo / ".zvec-grep/index/graph/graph.sqlite").is_file(), "Run prepare first")


def review(args, index):
    c = CASES[index]
    repo = args.work / "repos" / slug(c)
    # Rotate the order to avoid always running one variant first.
    start = index % len(ORDER)
    for m, z in ORDER[start:] + ORDER[:start]:
        model, arm = MODELS[m], ARMS[z]
        folder = args.work / model / arm
        target = instance_file(folder, c)
        if target.exists():
            validate(read(target)["review"], model, c)
            continue
        run = folder / "runs" / slug(c)
        home = run / "home"
        home.mkdir(parents=True, exist_ok=True)
        tmp = run / "tmp"
        tmp.mkdir(exist_ok=True)
        # Keep per-review sessions separate and ignore user-level OCR settings.
        env = {
            k: v
            for k, v in os.environ.items()
            if k
            in (
                "PATH",
                "ORT_DYLIB_PATH",
                "DYLD_LIBRARY_PATH",
                "LD_LIBRARY_PATH",
                "SSL_CERT_FILE",
                "SSL_CERT_DIR",
                "OCR_LLM_TOKEN",
                "OCR_LLM_URL",
                "ZVEC_GREP_MODEL_CACHE",
                "ZVEC_GREP_HOME",
            )
        }
        env.update(
            GIT_CONFIG_GLOBAL=os.devnull,
            GIT_CONFIG_NOSYSTEM="1",
            HOME=str(home),
            TMPDIR=str(tmp),
            OCR_LLM_MODEL=model,
            OCR_LLM_PROTOCOL="openai",
            OCR_USE_ANTHROPIC="false",
            OCR_NO_UPDATE="1",
            OTEL_SDK_DISABLED="true",
            ZVEC_GREP_MODE="direct",
            GIT_TERMINAL_PROMPT="0",
            GIT_NO_LAZY_FETCH="1",
            GIT_LFS_SKIP_SMUDGE="1",
        )
        cmd = [args.ocr, "review", "--repo", repo, "--from", c["base"], "--to", c["head"], *FLAGS]
        if z:
            cmd += ["--zg-review-impact", args.zg]
        print(model, arm, slug(c), flush=True)
        t0 = time.monotonic()
        with (run / "stderr.log").open("w") as log, (run / "result.json").open("w") as out:
            subprocess.run(cmd, cwd=repo, env=env, stderr=log, stdout=out, check=True, timeout=3900)
        r = read(run / "result.json")
        validate(r, model, c)
        write(
            target,
            {
                "instance_id": c["instance_id"],
                "repo": c["repo"],
                "reviewer": "ocr",
                "duration_seconds": round(time.monotonic() - t0, 3),
                "review": r,
            },
        )


def stats(folder, model, arm, c):
    r = read(instance_file(folder, c))["review"]
    validate(r, model, c)
    run = folder / "runs" / slug(c)
    (trace,) = (run / "home").rglob(r["session_id"] + ".jsonl")
    stops = set()
    batches = calls = 0
    with trace.open() as stream:
        for line in stream:
            x = json.loads(line)
            if x.get("taskType") != "main_task":
                continue
            if x["type"] == "llm_request" and x["request_no"] == 3:
                last = x["messages"][-1]
                if last["role"] == "user" and "No further lookups are available." in last["content"]:
                    stops.add(x["filePath"])
            if x["type"] == "llm_response":
                n = sum(t["name"] in LOOKUPS for t in (x.get("tool_calls") or []))
                check(not n or x["filePath"] not in stops, "Lookup after submission-only switch")
                batches += int(n > 0)
                calls += n
    log = (run / "stderr.log").read_text()
    logged = re.findall(r'ZG review impact for "(.*?)": locations_seen \(submission only: true\)', log)
    check(stops == set(logged) and (not stops or arm == "zg"), "Inconsistent switch record")
    score = read(folder / "metrics/eval_instances/round_1" / (c["instance_id"] + ".json"))
    fp, s = score["fingerprint"], score["shard"]
    check(
        fp["judge_model"] == "qwen4-max"
        and not fp["judge_use_mock"]
        and fp["score_mode"] == "file_semantic",
        "Unexpected judge",
    )
    check(
        "评估过程出错" not in str(s)
        and s["generated_count"] == len(r["comments"])
        and s["cr_stats"]["expected_notes"] == c["references"],
        "Invalid score",
    )
    return {
        "model": model,
        "arm": arm,
        "pr": slug(c),
        "groups": len(r["groups"]),
        "stopped": len(stops),
        "batches": batches,
        "calls": calls,
        "tokens": r["summary"]["total_tokens"],
        "cache_read": r["summary"].get("cache_read_tokens", 0),
        "credited": s["matched_generated_count"],
        "submitted": s["generated_count"],
        "covered": s["cr_stats"]["file_semantic_match_count"],
        "references": c["references"],
    }


def load_dataset(args):
    bench = args.aacr
    check(git(bench, "rev-parse", "HEAD") == BENCH, f"Check out AACR-Bench {BENCH}")
    ev = bench / "evaluation"
    data = args.work / "v21.jsonl"
    subprocess.run(
        [
            sys.executable,
            ev / "converters/aacr_bench.py",
            "--version",
            "v2.1",
            "--input",
            bench / "dataset/v2.1/positive_samples.json",
            "--output",
            data,
            "--seed",
            "42",
            "--validate",
        ],
        check=True,
    )
    check(hashlib.sha256(data.read_bytes()).hexdigest() == DATA_SHA, "Dataset digest mismatch")
    os.environ.update(JUDGE_MODEL="qwen4-max", JUDGE_USE_MOCK="false", JUDGE_CONCURRENCY="3")
    sys.path.insert(0, str(ev))
    from schema import load_instances

    by_id = {x.instance_id: x for x in load_instances(data)}
    chosen = [by_id[c["instance_id"]] for c in CASES]
    for x, c in zip(chosen, CASES):
        check(
            (x.repo, x.base_commit, x.head_commit) == (c["repo"], c["base"], c["head"]),
            f"Revision mismatch for {x.instance_id}",
        )
    return chosen


async def score(work, chosen):
    import evaluate
    import judge

    check(not judge.USE_MOCK_LLM, "Mock scoring is disabled for this experiment")
    rows = []
    try:
        for model in MODELS:
            for arm in ARMS:
                folder = work / model / arm
                for c in CASES:
                    validate(read(instance_file(folder, c))["review"], model, c)
                result = await evaluate.evaluate(chosen, folder / "results", "ocr", folder / "metrics")
                check(result["summary"]["evaluated_instances"] == len(CASES), "Incomplete scores")
                rows.extend(stats(folder, model, arm, c) for c in CASES)
    finally:
        judge.shutdown_judge_loop()
    path = work / "results.csv"
    with path.open("w", newline="") as f:
        writer = csv.DictWriter(f, list(rows[0]), lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)
    summary(path)


def micro_f1(credited, submitted, covered, references):
    denominator = credited * references + submitted * covered
    return 200 * credited * covered / denominator if denominator else 0


def history(path):
    """Recalculate the shared-prefix replays and the older tool runs separately."""
    batches = {"main": (2, ("ocr", "strict", "graph")), "v1.14.6": (3, ("ocr", "tools"))}
    with path.open(newline="") as f:
        rows = list(csv.DictReader(f))
    refs = {r["pr"]: int(r["references"]) for r in rows}
    check(len(refs) == 148 and sum(refs.values()) == 863, "Expected 148 PRs and 863 references")
    expected = {
        (version, arm, str(i), pr)
        for version, (n, arms) in batches.items()
        for arm in arms
        for i in range(1, n + 1)
        for pr in refs
    }
    for r in rows:
        key = (r["ocr"], r["policy"], r["round"], r["pr"])
        check(key in expected, f"Unexpected or duplicate result: {key}")
        expected.remove(key)
        check(int(r["references"]) == refs[r["pr"]], f"Inconsistent references: {key}")
        check(0 <= int(r["cache_read"]) <= int(r["tokens"]), f"Invalid cache count: {key}")
    check(not expected, f"Missing {len(expected)} historical results")

    print(
        "OCR      round  arm        F1     comments   coverage   stopped       tokens    change   non-cache    change"
    )
    for version, (n, arms) in batches.items():
        for i in [*range(1, n + 1), "all"]:
            batch = [r for r in rows if r["ocr"] == version and (i == "all" or r["round"] == str(i))]
            for arm in arms:
                group = [r for r in batch if r["policy"] == arm]

                def total(field, items=group):
                    return sum(int(r[field]) for r in items)

                a, b, c, d = map(total, ("credited", "submitted", "covered", "references"))
                tokens = total("tokens")
                uncached = tokens - total("cache_read")
                if arm == "ocr":
                    base, base_uncached = tokens, uncached
                stopped = total("stopped_groups") if version == "main" else "-"
                print(
                    f"{version:8} {i!s:5} {arm:6} {micro_f1(a, b, c, d):6.2f}% "
                    f"{a:4}/{b:<4} {c:5}/{d:<4} {stopped:7} {tokens:12,} {tokens / base - 1:+9.2%} "
                    f"{uncached:11,} {uncached / base_uncached - 1:+9.2%}"
                )


def summary(path):
    with path.open(newline="") as f:
        rows = list(csv.DictReader(f))
    expected = {(m, a, slug(c)) for m in MODELS for a in ARMS for c in CASES}
    got = {(r["model"], r["arm"], r["pr"]) for r in rows}
    check(expected == got and len(rows) == len(expected), "Expected 24 distinct reviews")
    print("model           arm     F1      tokens    non-cache   batches  calls   switched PRs")
    for model in MODELS:
        for arm in ARMS:
            group = [r for r in rows if (r["model"], r["arm"]) == (model, arm)]

            def total(key, items=group):
                return sum(int(r[key]) for r in items)

            a, b, c, d = map(total, ("credited", "submitted", "covered", "references"))
            f1 = micro_f1(a, b, c, d)
            switched = sum(int(r["stopped"]) > 0 for r in group)
            print(
                f"{model:15} {arm:4} {f1:7.2f}% {total('tokens'):10,} "
                f"{total('tokens') - total('cache_read'):10,} {total('batches'):8} "
                f"{total('calls'):6} {switched:8}/{len(group)}"
            )


def main():
    os.umask(0o077)
    cli = argparse.ArgumentParser(description=__doc__)
    stages = cli.add_subparsers(dest="stage", required=True)
    historical = stages.add_parser("history", help="Summarize the 148 PRs offline")
    historical.add_argument("--csv", type=Path, default=HERE / "full-results.csv")
    for stage in ("prepare", "review", "score", "summary"):
        sub = stages.add_parser(stage)
        if stage == "summary":
            sub.add_argument("--csv", type=Path, default=HERE / "results.csv")
            continue
        sub.add_argument("--work", type=Path, default=HERE / "runs")
        if stage != "score":
            sub.add_argument("--zg", type=Path, required=True)
        else:
            sub.add_argument("--aacr", type=Path, required=True)
        if stage == "review":
            sub.add_argument("--ocr", type=Path, required=True)
            sub.add_argument("--jobs", type=int, default=4, choices=range(1, 7))
    args = cli.parse_args()
    if args.stage == "history":
        return history(args.csv)
    if args.stage == "summary":
        return summary(args.csv)
    args.work = args.work.resolve()
    for key in ("zg", "ocr", "aacr"):
        if hasattr(args, key):
            setattr(args, key, getattr(args, key).resolve(strict=True))
    if args.stage == "prepare":
        os.environ["GIT_LFS_SKIP_SMUDGE"] = "1"
        for c in CASES:
            prepare(args.work, args.zg, c)
    elif args.stage == "review":
        check(
            os.getenv("OCR_LLM_URL") and os.getenv("OCR_LLM_TOKEN"), "Set OCR_LLM_URL and OCR_LLM_TOKEN"
        )
        verify_run(args)
        with ThreadPoolExecutor(args.jobs) as pool:
            list(pool.map(lambda i: review(args, i), range(len(CASES))))
    else:
        check(
            os.getenv("JUDGE_API_KEY") and os.getenv("JUDGE_BASE_URL"),
            "Set JUDGE_API_KEY and JUDGE_BASE_URL",
        )
        asyncio.run(score(args.work, load_dataset(args)))


if __name__ == "__main__":
    main()
