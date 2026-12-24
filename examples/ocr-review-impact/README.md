# OCR 何时可以结束查码？用 ZG 减少代码评审的 token 消耗

Open Code Review（OCR）每次继续查码，都要把已有对话和工具返回的源码再次发给模型。这个实验让本地程序在第二轮查码后判断，是否可以让模型直接提交评论。

**在 20 个 PR 的端到端实验中，评审总 token 减少 62.20%，扣除缓存读取后减少 20.90%。** 整体 Micro F1 从 41.85% 升至 48.08%，但文件分组相同的 13 个 PR 从 48.14% 降至 46.63%。这批样本支持继续验证节省用量的效果，尚不能证明评审质量稳定。

[20 个 PR 的实现](#ocr-如何决定何时停止查码) · [实验结果](#实验结果) · [逐个 PR 的结果](#逐个-pr-的结果) · [运行分支里的实现](#运行一次评审) · [复现实验](#复现实验)

## OCR 如何决定何时停止查码

20 个 PR 的实验用修改过的 OCR 调用本地 Python 程序。ZG 提供调用图，Python 用 Tree-sitter 分析局部变量，OCR 根据判断结果决定下一次请求还提供哪些工具。模型继续使用 OCR 的原生工具，不需要主动调用 ZG。

1. **评审前建图。** 从 PR 的 head 提交取出变更文件，用 ZG 建立调用图。记录图中每个调用的位置、所在作用域、接收者和函数名。运行时核对文件内容和建图时的哈希。
2. **前两轮照常查码。** OCR 按默认方式分组。每个文件组独立查码，一轮可以并行调用多个工具。第二轮的结果返回后，OCR 启动 `--zg-review-impact` 指定的本地程序，通过标准输入发送 JSON。`files` 是评审文件清单，`diffs` 是当前组的差异，`seen` 是 `file_read` 和 `code_search` 返回的新版本源码，按文件路径、行号、行文本记录。
3. **逐组判断。** 本地程序通过标准输出返回 JSON，只有 `status` 为 `eligible` 且 `allow_finish` 为 `true` 才算通过。只有每个文件组都同意提前结束，整个 PR 才会停止查码。超过 4 组、任一组未通过、源码不匹配或检查超时，OCR 都保留原来的查码能力。
4. **提交评论。** 通过后，OCR 从第三次主评审请求开始只保留 `code_comment` 和 `task_done`，要求模型沿用已有证据提交确认的问题。模型仍能提交多条评论，也可以直接结束。原有的评论过滤和评分流程不变。

| 判断顺序 | 文件组通过的条件 |
|---|---|
| 先检查局部变量 | 新增行使用的变量，在同一函数前面有未修改的赋值，或受已有的提前退出条件约束。**找到一处就通过**，无须证明模型读过该来源行。 |
| 再检查调用图 | 如果没有局部变量线索，图中必须有新增调用。每个新增调用都要在同一文件、同一作用域找到接收者和函数名相同的既有调用，或在工具返回的其他源码行找到同名标识符。 |

实验程序的核心逻辑可以简化为以下伪代码。每个文件组只做一次判断，任一组未通过就不再尝试提前结束。

```python
def can_finish(group):
    if group.local_variable_links:
        return True
    calls = group.added_calls_in_zg_graph
    return bool(calls) and all(
        call.has_prior_use_in_scope or call.name_seen_elsewhere
        for call in calls
    )

if 1 <= len(groups) <= 4 and all_groups_ready and all(map(can_finish, groups)):
    tools = ["code_comment", "task_done"]
```

**实际触发了哪些规则？** 20 个 PR 中有 15 个提前结束查码，涉及 30 个文件组中的 23 个。11 个 PR 只靠局部变量通过，3 个只靠调用图通过，1 个的不同文件组分别用了两种规则。有 7 个提前结束的 PR 仍存在找不到上述两种线索的新增调用。程序没有给模型追加源码，也没有要求模型主动使用 ZG。现有对照无法单独量化调用图的贡献。

以 [PowerShell #24910](https://github.com/PowerShell/PowerShell/pull/24910) 为例，程序在 `CompletionCompleters.cs` 第 483 行找到 `moduleInfo` 的赋值，第 497 行看到新增的 `nestedModulesToFilterOut.Contains(moduleInfo)`，于是允许结束查码。此时模型还没核查集合如何比较两个模块对象。两轮纯 OCR 都在第三轮查了 `Equals`，随后指出按对象引用比较的风险，提前结束的这一轮漏掉了它。

**复现时请注意版本区别。** 本分支附带的 [Rust 接口](../../rust/crates/zg-engine/src/api/review_impact.rs) 和 [OCR 补丁](./ocr-a5f10efa.patch) 对应下文 6 个 PR 的跨文件核验实验。该接口要求跨文件调用点或定义已经出现在工具回复中。直接运行本分支的命令不会启用上述 Python 判断程序。

## 实验结果

### 扩展判断条件后的 20 个 PR

从 AACR-Bench v2.1 排除先前试过的 6 个 PR，按增删行数最多的语言归类。每种语言按变更规模分成两半，各取一个 PR，共 10 种语言。选样时不读取评分。

OCR main `a5f10efa`，Qwen3.8-Flash low 评审，Qwen4-Max 评分。复用同配置的两轮完整纯 OCR 评审。实验组每个 PR 从头评审一次，分组、查码、提交和过滤全部重新运行。共核对 60 份评审记录。

| 配置 | 查码次数 | 评审总 token | 扣除缓存读取后 | 命中参考问题 | Micro F1 |
|---|---:|---:|---:|---:|---:|
| 纯 OCR 第一轮 | 470 | 6,169,411 | 1,467,459 | 47/92 | 40.77% |
| 纯 OCR 第二轮 | 418 | 5,957,815 | 1,315,511 | 45/92 | 43.01% |
| OCR + ZG 扩展实验 | **171** | **2,292,063** | **1,100,639** | **49/92** | **48.08%** |

对比时，纯 OCR 合并两轮的评论和参考问题计数后计算 Micro F1，查码次数与 token 取每轮平均。查码次数统计单次工具调用，一轮可包含多次调用。评审用量包含分组、主评审和评论过滤，不含建图和评分。每个 PR 按相同方式配对比较。

- **用量。** 查码从 444 次减少到 171 次，总 token 从 6,063,613 降至 2,292,063。19 个 PR 用量减少，扣除缓存读取后有 17 个减少。净节省量的 98.7% 来自主评审第三次及之后的请求。
- **质量。** 12 个 PR 的 F1 提高，1 个持平，7 个下降。整体提高 6.23 个百分点，按 PR 配对重抽 10,000 次得到的 95% 区间为 −0.55 至 +11.60 个百分点。实验组只跑了一轮。
- **分组一致时的表现。** 三次评审的文件分组完全相同且触发提前提交的 10 个 PR，总 token 减少 70.61%，F1 从 53.44% 降到 50.49%。其余样本中有 7 个 PR 的分组发生变化，不能把整体提分归因于 ZG。

在提前结束的 15 个 PR 中，实验组多命中 5 条纯 OCR 两轮均未命中的参考问题。核查提交前的上下文，这些评论的证据都来自 diff 或 OCR 原生工具。反过来，实验组漏掉 2 条纯 OCR 两轮都命中的问题。除了上面的 PowerShell，另一条是 [Linera #4639](https://github.com/linera-io/linera-protocol/pull/4639)。分页终止条件已经在 diff 里，模型没有指出记录数恰好为整页倍数时会多发一次空请求。

[查看 20 个 PR 的明细](#逐个-pr-的结果)

### 分支内的跨文件核验在 6 个 PR 上的表现

从 AACR-Bench v2.1 选取 [6 个 PR](./cases.json)，其中 4 个在此前的评审中已经出现过相关调用。每个模型对每个 PR 分别用纯 OCR 和 OCR + ZG 评审一次，共 24 场。两组只改变 ZG 开关，均使用 low，由 Qwen4-Max 评分。

| 评审模型 | 配置 | 查码次数 | 评审总 token | 命中参考问题 | Micro F1 |
|---|---|---:|---:|---:|---:|
| Qwen3.8-Flash | 纯 OCR | 72 | 966,547 | 15/35 | 45.41% |
| Qwen3.8-Flash | OCR + ZG | **43** | **623,397** | **17/35** | **48.53%** |
| Qwen3.7-Max | 纯 OCR | 74 | 1,016,568 | 9/35 | **33.96%** |
| Qwen3.7-Max | OCR + ZG | **50** | **710,795** | 9/35 | 32.58% |

- **Flash** 的总 token 减少 35.5%。多命中的两条问题都来自 [Gemini CLI #4828](https://github.com/google-gemini/gemini-cli/pull/4828)，原始 diff 已包含相关证据。去掉这个 PR 后，F1 从 54.05% 降到 50.99%。
- **Max** 的总 token 减少 30.1%，但约三分之二的降幅来自 ZG 没有提前结束查码的 3 个 PR。两组都命中 9 条参考问题，开启 ZG 后多提交了 2 条评论，精确率下降。

[6 个 PR 的实测结果](./results.csv)

## 分支里的跨文件核验如何工作

例如，PR 修改了 `service.py` 中的 `clean()`，而 `app.py` 调用了它。如果模型还没看到 `app.py` 中的调用行，OCR 就保留查码工具。若改的是调用行，ZG 会反过来检查模型是否看过定义的起始行。

1. OCR 仍用原生工具查码。前两轮都查过代码且工具回复完整时，[OCR 补丁](./ocr-a5f10efa.patch)把 diff、评审文件列表和模型已见的新版本源码行交给[本地 ZG](../../rust/crates/zg-engine/src/api/review_impact.rs)。
2. ZG 在评审范围内确认至少一条相关跨文件调用，且所有相关位置都已出现时，OCR 只保留提交评论和结束任务的工具。评论仍经过 OCR 原有的过滤流程。
3. 如果只有一个文件、索引不完整、同名调用仍有疑问，或 ZG 未在 10 秒内返回，OCR 继续正常评审。

ZG 只检查源码行是否出现在模型上下文中。模型可能仍未理解代码，也可能需要查看评审范围以外的文件。

## 运行一次评审

以下命令运行分支内的跨文件核验，适用于 macOS 或 Linux 的 Bash，在这个 ZG 分支的根目录执行。准备好 Git、Make、Python 3.11+、Rustup 和 Go 1.26.10+。Rust 工具链由仓库固定，其他原生依赖见[构建说明](../../rust/README.md#native-and-cuda-builds)。首次构建和建图可能下载依赖和本地模型。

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

本节的脚本可以重跑 6 个 PR 的跨文件核验。20 个 PR 使用的 Python 判断程序与配套 OCR 补丁未包含在本分支。

### 离线复算

在分支根目录运行以下命令，无需模型或 API Key。第一条汇总 6 个 PR 的 24 场评审，第二条读取[历史估算](#历史估算)的原始计数。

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

## 逐个 PR 的结果

下表对应 20 个 PR 的扩展实验。判断依据是实际让 OCR 收起查码工具的条件。分组相同指三次评审中每组的文件成员都一致。纯 OCR 的 F1 合并两轮计数计算，token 取两轮平均。

| PR | 提前结束的依据 | 分组相同 | 纯 OCR F1 | 加 ZG 后 F1 | 纯 OCR token | 加 ZG 后 token |
|---|---|---|---:|---:|---:|---:|
| [lvgl #7602](https://github.com/lvgl/lvgl/pull/7602) | 局部变量 | 是 | **100.00%** | 66.67% | 136,054 | **32,238** |
| [mpv #16061](https://github.com/mpv-player/mpv/pull/16061) | 局部变量 | 否 | 28.57% | **44.44%** | 359,053 | **98,084** |
| [ClickHouse #80391](https://github.com/ClickHouse/ClickHouse/pull/80391) | 未触发 | 是 | **33.33%** | 25.00% | 152,373.5 | **121,050** |
| [electron #46982](https://github.com/electron/electron/pull/46982) | 局部变量 | 否 | 0.00% | **50.00%** | 614,905.5 | **102,660** |
| [PowerShell #24910](https://github.com/PowerShell/PowerShell/pull/24910) | 局部变量 | 是 | **60.00%** | 0.00% | 371,532.5 | **44,950** |
| [aspnetcore #59322](https://github.com/dotnet/aspnetcore/pull/59322) | 未触发 | 是 | **52.17%** | 44.44% | 187,767.5 | **107,583** |
| [ollama #8938](https://github.com/ollama/ollama/pull/8938) | 调用关系 | 是 | 40.00% | 40.00% | 138,892 | **53,302** |
| [gofr #1355](https://github.com/gofr-dev/gofr/pull/1355) | 局部变量 | 是 | 80.00% | **85.71%** | 117,153 | **70,051** |
| [elasticsearch #118895](https://github.com/elastic/elasticsearch/pull/118895) | 未触发 | 否 | 44.44% | **50.00%** | 336,936.5 | **313,324** |
| [keycloak #35645](https://github.com/keycloak/keycloak/pull/35645) | 两种均有 | 否 | 48.00% | **54.55%** | 227,343.5 | **91,679** |
| [Checkmate #1897](https://github.com/bluewave-labs/Checkmate/pull/1897) | 未触发 | 是 | 35.59% | **41.10%** | **97,642.5** | 151,414 |
| [svelte #16232](https://github.com/sveltejs/svelte/pull/16232) | 未触发 | 否 | 8.70% | **33.33%** | 629,939.5 | **240,571** |
| [filament #15267](https://github.com/filamentphp/filament/pull/15267) | 局部变量 | 是 | **66.67%** | 50.00% | 108,385.5 | **47,195** |
| [appwrite #9999](https://github.com/appwrite/appwrite/pull/9999) | 调用关系 | 否 | 42.75% | **52.09%** | 456,410 | **162,833** |
| [browser-use #857](https://github.com/browser-use/browser-use/pull/857) | 调用关系 | 是 | 44.44% | **66.67%** | 180,145.5 | **70,845** |
| [vllm #12608](https://github.com/vllm-project/vllm/pull/12608) | 局部变量 | 是 | **28.57%** | 0.00% | 393,115.5 | **102,382** |
| [linera-protocol #4639](https://github.com/linera-io/linera-protocol/pull/4639) | 局部变量 | 是 | **50.00%** | 33.33% | 138,895.5 | **49,153** |
| [union #3414](https://github.com/unionlabs/union/pull/3414) | 局部变量 | 是 | 53.50% | **55.12%** | 753,397 | **193,719** |
| [cline #4786](https://github.com/cline/cline/pull/4786) | 局部变量 | 是 | 38.10% | **53.33%** | 82,773.5 | **47,439** |
| [immich #14777](https://github.com/immich-app/immich/pull/14777) | 局部变量 | 否 | 38.30% | **54.79%** | 580,897.5 | **191,591** |

## 历史估算

以下估算不计入前面两组端到端实验。我们复用了 Qwen3.8-Flash 之前的两类评审记录。一类让模型自行决定何时结束查码，另一类在两轮查码后就收起搜索和读取工具，让模型直接提交评论。

只有两类记录的前两轮查码完全相同，且早期 ZG 原型判断相关代码都已出现时，才用直接提交的结果替换原结果。两次实验合计有 17 个 PR 至少替换了一次。按此估算，F1 从 37.25% 变为 37.24%，总 token 减少 2.47%，扣除缓存读取后用量增加 0.05%。

[148 个 PR 的历史数据](./full-results.csv)
