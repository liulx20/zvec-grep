# 用 ZG 调用图判断 OCR 何时可以结束查码

Open Code Review（OCR）评审代码时，会多次搜索和读取文件。这个分支让 OCR 在前两轮查码后调用一次本地 ZG。若模型已经看过改动涉及的跨文件调用点和定义，OCR 就停止查码，让模型提交评论。

**当前分支只在 6 个 PR 上做过端到端对比。** 两种模型都减少了查码次数，但 F1 一升一降。现有结果无法证明 ZG 能稳定提高 F1，或在保持评审质量的同时降低整体 token 消耗。

[运行一次评审](#运行一次评审) · [复现实验](#复现实验) · [单独验证 ZG](#单独验证-zg) · [OCR 补丁](./ocr-a5f10efa.patch)

## 实验结果

### 当前分支在 6 个 PR 上的表现

从 AACR-Bench v2.1 选取 [6 个 PR](./cases.json)，其中 4 个在此前的评审中已经出现过相关调用。每个模型对每个 PR 分别用纯 OCR 和 OCR + ZG 评审一次，共 24 场。两组只改变 ZG 开关，均使用 low，由 Qwen4-Max 评分。

| 评审模型 | 配置 | 查码次数 | 评审总 token | 命中参考问题 | Micro F1 |
|---|---|---:|---:|---:|---:|
| Qwen3.8-Flash | 纯 OCR | 72 | 966,547 | 15/35 | 45.41% |
| Qwen3.8-Flash | OCR + ZG | **43** | **623,397** | **17/35** | **48.53%** |
| Qwen3.7-Max | 纯 OCR | 74 | 1,016,568 | 9/35 | **33.96%** |
| Qwen3.7-Max | OCR + ZG | **50** | **710,795** | 9/35 | 32.58% |

- **Flash** 的总 token 减少 35.5%。多命中的两条问题都来自 [Gemini CLI #4828](https://github.com/google-gemini/gemini-cli/pull/4828)，原始 diff 已包含相关证据。去掉这个 PR 后，F1 从 54.05% 降到 50.99%。
- **Max** 的总 token 减少 30.1%，但约三分之二的降幅来自 ZG 没有提前结束查码的 3 个 PR。两组都命中 9 条参考问题，开启 ZG 后多提交了 2 条评论，精确率下降。

### 用 148 个 PR 的历史记录估算节省量

这 148 个 PR 没有用当前分支重新评审。我们复用了 Qwen3.8-Flash 之前的两类评审记录。一类让模型自行决定何时结束查码，另一类在两轮查码后就收起搜索和读取工具，让模型直接提交评论。

只有两类记录的前两轮查码完全相同，且早期 ZG 原型判断相关代码都已出现时，才用直接提交的结果替换原结果。两次实验合计有 17 个 PR 至少替换了一次。按此估算，F1 从 37.25% 变为 37.24%，总 token 减少 2.47%，扣除缓存读取后用量增加 0.05%。

[6 个 PR 的实测结果](./results.csv) · [148 个 PR 的历史数据](./full-results.csv)

## ZG 如何判断可以结束查码

例如，PR 修改了 `service.py` 中的 `clean()`，而 `app.py` 调用了它。如果模型还没看到 `app.py` 中的调用行，OCR 就保留查码工具。若改的是调用行，ZG 会反过来检查模型是否看过定义的起始行。

1. OCR 仍用原生工具查码。前两轮都查过代码且工具回复完整时，[OCR 补丁](./ocr-a5f10efa.patch)把 diff、评审文件列表和模型已见的新版本源码行交给[本地 ZG](../../rust/crates/zg-engine/src/api/review_impact.rs)。
2. ZG 在评审范围内确认至少一条相关跨文件调用，且所有相关位置都已出现时，OCR 只保留提交评论和结束任务的工具。评论仍经过 OCR 原有的过滤流程。
3. 如果只有一个文件、索引不完整、同名调用仍有疑问，或 ZG 未在 10 秒内返回，OCR 继续正常评审。

ZG 只检查源码行是否出现在模型上下文中。模型可能仍未理解代码，也可能需要查看评审范围以外的文件。

## 运行一次评审

以下命令适用于 macOS 或 Linux 的 Bash，在这个 ZG 分支的根目录执行。准备好 Git、Make、Python 3.11+、Rustup 和 Go 1.26.10+。Rust 工具链由仓库固定，其他原生依赖见[构建说明](../../rust/README.md#native-and-cuda-builds)。首次构建和建图可能下载依赖和本地模型。

### 构建 ZG 和应用 OCR 补丁

```bash
ROOT="$PWD"
PILOT="$ROOT/examples/ocr-review-impact"
LAB="$(mktemp -d)"
echo "$LAB"

(cd "$ROOT/rust" && cargo build --locked -p zg --bin zg)
ZG="$ROOT/rust/target/debug/zg"

git clone https://github.com/alibaba/open-code-review.git "$LAB/ocr"
git -C "$LAB/ocr" checkout --detach a5f10efa1469f3e59fde8b6326e674a8eafb448c
git -C "$LAB/ocr" apply --check "$PILOT/ocr-a5f10efa.patch"
git -C "$LAB/ocr" apply "$PILOT/ocr-a5f10efa.patch"
make -C "$LAB/ocr" build
OCR="$LAB/ocr/dist/opencodereview"

"$ZG" --review-impact --help
"$OCR" review --help | grep -- --zg-review-impact
```

后续命令沿用同一终端里的变量。若设置了 `CARGO_TARGET_DIR`，把 `ZG` 指向该目录下的 `debug/zg`。保留同目录的运行库。只运行[本地示例](#单独验证-zg)时可以跳过 OCR 构建。

### 评审自己的代码

用受信任的本地程序和处于待评审 head 的干净工作区。这里以最近一次提交为例，在工作区建立带调用图的索引。使用其他范围时改为对应的 base 和 head。已有索引覆盖这次源码且内容一致时可复用。

```bash
REPO=/absolute/path/to/checkout
(cd "$REPO" && "$ZG" --index --graph=true --embedding local/potion-code-16m-v2 --mode direct)
export OCR_LLM_URL='https://your-provider.example/v1'
export OCR_LLM_PROTOCOL=openai OCR_USE_ANTHROPIC=false
export OCR_LLM_MODEL=qwen3.8-flash
read -rsp 'OCR API key > ' OCR_LLM_TOKEN
echo
export OCR_LLM_TOKEN

"$OCR" review --repo "$REPO" --from HEAD~1 --to HEAD \
  --effort low --concurrency 4 --timeout 60 --max-tools 150 \
  --format json --audience human --zg-review-impact "$ZG" \
  > "$LAB/review.json" 2> "$LAB/review.log"
grep 'ZG review impact' "$LAB/review.log"
```

将 `OCR_LLM_URL` 换成兼容 OpenAI 的 API 根地址，省略 `/chat/completions`。运行评审会把相关代码发送给配置的模型。日志中 `submission only: true` 表示该文件组停止查码。未到检查时机就提交评论的组可能没有这条日志。去掉 `--zg-review-impact "$ZG"` 即为对照配置。

## 复现实验

### 离线复算

在分支根目录运行以下命令，无需模型或 API Key。第一条汇总 24 场评审，第二条读取历史数据。全量回放对应输出中 `main` 下的 `ocr` 和 `strict` 两组。

```bash
python3 examples/ocr-review-impact/benchmark.py summary
python3 examples/ocr-review-impact/benchmark.py history
```

### 重新评审 6 个 PR

先按[构建步骤](#构建-zg-和应用-ocr-补丁)准备 ZG 和 OCR，再用以下命令获取 [AACR-Bench v2.1](https://github.com/alibaba/aacr-bench/tree/93c953cb5abf6bebe2c24871fd9a8000c865e84d)。脚本按[样本清单](./cases.json)检出固定提交，为 5 个多文件 PR 的变更文件建立调用图索引。单文件 PR 跳过建图。

```bash
git clone https://github.com/alibaba/aacr-bench.git "$LAB/aacr"
git -C "$LAB/aacr" checkout --detach 93c953cb5abf6bebe2c24871fd9a8000c865e84d
python3 -m venv "$LAB/venv"
PY="$LAB/venv/bin/python"
"$PY" -m pip install -r "$LAB/aacr/evaluation/requirements.txt"
RUN="$LAB/pilot"
"$PY" "$PILOT/benchmark.py" prepare --work "$RUN" --zg "$ZG"
```

按[评审自己的代码](#评审自己的代码)设置模型地址和密钥。以下步骤会将相关代码及评论发给配置的模型服务并产生费用。脚本使用 OCR 默认分组，内部并发 4，超时 60 分钟，每个子任务最多 150 轮工具调用。

```bash
"$PY" "$PILOT/benchmark.py" review --work "$RUN" --ocr "$OCR" --zg "$ZG" --jobs 4
export JUDGE_BASE_URL="$OCR_LLM_URL" JUDGE_API_KEY="$OCR_LLM_TOKEN"
"$PY" "$PILOT/benchmark.py" score --work "$RUN" --aacr "$LAB/aacr"
"$PY" "$PILOT/benchmark.py" summary --csv "$RUN/results.csv"
```

中断后可以在同一目录继续。要从头重跑，请改用空目录并重新执行 `prepare`。结果保存在 `$RUN/results.csv`。

评分先汇总所有 PR 的评论和参考问题计数，再计算 Micro F1。评审 token 包括分组、主评审和过滤，不含裁判和本地建图。

## 单独验证 ZG

不需要评审模型。下面创建一个两文件示例，假设 `clean` 的实现刚从 `return x` 改为 `return x.strip()`。调用方 `app.py` 在分析范围内，但它的代码还没有出现在评审上下文中。

```bash
mkdir -p "$LAB/demo"
cd "$LAB/demo"
printf 'def clean(x):\n    return x.strip()\n' > service.py
printf 'from service import clean\n\ndef run(s):\n    return clean(s)\n' > app.py
"$ZG" --index --graph=true --embedding local/potion-code-16m-v2 --mode direct
cat > "$LAB/request.json" <<'JSON'
{
  "files": ["app.py", "service.py"],
  "diffs": {"service.py": "@@ -1,2 +1,2 @@\n def clean(x):\n-    return x\n+    return x.strip()"},
  "seen": []
}
JSON
"$ZG" --review-impact --root "$LAB/demo" --input "$LAB/request.json"

python3 - "$LAB/request.json" <<'PY' | "$ZG" --review-impact --root "$LAB/demo"
import json, sys
with open(sys.argv[1]) as f:
    request = json.load(f)
request["seen"] = [["app.py", 4, "    return clean(s)"]]
print(json.dumps(request))
PY
cd "$ROOT"
```

第一次结果为 `needs_lookup`，`relations[0].missing_calls` 为 `[4]`。补入真实的第 4 行后，结果变为 `locations_seen`。路径相对仓库根目录，行号从 1 开始，源码须包含缩进。只在指定范围内核验，省略 `files` 时范围默认为 `diffs` 的键。
