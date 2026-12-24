# 用 ZG 调用图判断 OCR 何时可以结束查码

OCR 查过两批代码后，ZG 核对变更涉及的跨文件调用点和定义是否已出现在上下文里。证据齐全时，OCR 结束查码，让模型提交评审意见。

**在 AACR-Bench v2.1 全部 148 个 PR 的两轮回放中，最接近当前分支的 ZG 方案减少了 2.47% 的评审 token，Micro F1 从 37.25% 到 37.24%。** 扣除缓存读取后，用量增加 0.05%。当前分支用两个模型各实跑了 6 个 PR，样本特意偏向容易触发的变更，不能将小样本的节省比例推广到全量。

[运行一次评审](#运行一次评审) · [单独验证 ZG](#单独验证-zg) · [复现实验](#复现实验) · [全量逐 PR 数据](./full-results.csv) · [双模型逐 PR 结果](#逐个-pr-的结果)

## 全量实验结果

两批实验都使用 Qwen3.8-Flash、low 和 Qwen4-Max 裁判。每轮 148 个 PR、863 条参考问题。表中 F1 按合并后的评论和参考问题计数计算，token 变化均与同版本纯 OCR 比较。

### OCR main 的两轮回放

| 评审方式 | 提前提交的文件组 | 第一轮 F1 | 第二轮 F1 | 合并 F1 | 参考问题覆盖 | 评审总 token | 总量变化 | 扣除缓存读取后的变化 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| 纯 OCR | 0/522 | 36.34% | 38.18% | 37.25% | 722/1,726 | 122,370,790 | — | — |
| ZG 核实全部候选位置 | 32/522 | 36.29% | 38.20% | 37.24% | 720/1,726 | 119,352,393 | −2.47% | +0.05% |
| ZG 仅核实调用图已确认的位置 | 65/522 | **37.03%** | **38.60%** | **37.81%** | **725/1,726** | **113,551,696** | **−7.21%** | **−0.82%** |

- **核实全部候选位置**（`strict`）最接近当前分支。遇到尚未查看的同名候选位置或解析不完整的文件，OCR 继续查码。两轮分别有 17 和 15 个文件组提前提交，合计涉及 17 个不同的 PR。总 token 分别减少 2.93% 和 2.00%，省下的主要是缓存读取。
- **仅核实调用图已确认的位置**（`graph`）允许跳过图中尚未确认的同名候选。两轮合计多覆盖 3 次参考问题，但可能跳过真实调用。当前分支没有开放这种模式。

回放使用 OCR main `a5f10efa` 的既有评审记录。522 个文件组中，511 个有两条从相同的前两批查码请求和回复出发的记录，一条继续查码，一条直接提交。根据当时已见的源码选择对应记录，再按 PR 汇总评分和用量。其余 11 组沿用纯 OCR。两行 ZG 结果共享这些记录。历史原型通过 Python 网关整理证据，当前 OCR 补丁保留原对话、直接调用本地 ZG，两者的结果分开报告。

### OCR v1.14.6 替换搜索工具的三轮实跑

这批实验让模型直接使用五个 ZG 工具，替换 OCR 的 `code_search`，并调整工具提示。每个 PR 每组各跑三次，合计 888 场已评分。三轮合并 F1 提高 0.44 个百分点，三轮的评审总 token 都增加。详见[当时的工具配置和运行方式](../ocr/README.md)。

| 评审方式 | 第一轮 F1 | 第二轮 F1 | 第三轮 F1 | 合并 F1 | 参考问题覆盖 | 评审总 token | 总量变化 |
|---|---:|---:|---:|---:|---:|---:|---:|
| 纯 OCR | **37.12%** | 36.99% | 36.81% | 36.97% | 1,111/2,589 | **536,809,388** | — |
| OCR + ZG 检索工具 | 36.73% | **38.43%** | **37.06%** | **37.41%** | **1,161/2,589** | 697,891,489 | +30.01% |

### 离线复算全量结果

在本分支根目录执行以下命令。脚本读取[各 PR 每轮的评分计数和 token](./full-results.csv)，核对每轮配对及参考问题数，输出逐轮和合并结果。无需模型或索引。

```bash
python3 examples/ocr-review-impact/benchmark.py history
```

CSV 的 `ocr` 列记录 OCR 版本，`policy` 列中的 `ocr` 表示纯 OCR，`strict` 和 `graph` 是两种回放，`tools` 是替换搜索工具的实跑。`stopped_groups` 只用于两轮回放。CSV 用于复算指标，不包含原始模型对话。

## 当前分支的双模型实跑

6 个 PR 各跑一轮。Flash 的 F1 提高 3.12 个百分点，Max 下降 1.38 个百分点。两种模型查码次数都减少了，**尚未验证两种模型都能稳定节省 token 且保持 F1**。

| 评审模型 | 纯 OCR F1 | OCR + ZG F1 | 纯 OCR 总 token | OCR + ZG 总 token | 总量变化 | 扣除缓存读取后的变化 | 触发提前提交的 PR |
|---|---:|---:|---:|---:|---:|---:|---:|
| Qwen3.8-Flash | 45.41% | **48.53%** | 966,547 | **623,397** | −35.5% | −10.5% | 4/6 |
| Qwen3.7-Max | **33.96%** | 32.58% | 1,016,568 | **710,795** | −30.1% | −5.8% | 3/6 |

下列命令离线复算[这 24 场评审的结果](./results.csv)。后面的复现实验也使用这 6 个 PR。

```bash
python3 examples/ocr-review-impact/benchmark.py summary
```

## ZG 和 OCR 各做什么

[ZG 原生接口](../../rust/crates/zg-engine/src/api/review_impact.rs)接收某个文件组的 diff、分析范围和 OCR 已经返回给模型的新版本源码行。它用语法树和本地调用图核对跨文件关系，标出还看不到的调用点或定义。比如，修改了函数体就检查相关调用行，修改了调用就检查对应的定义起始行。只看见定义行不能证明模型读过整个函数。

[OCR 补丁](./ocr-a5f10efa.patch)增加默认关闭的 `--zg-review-impact`。开启后，每个文件组仍使用 OCR 自带工具和原始提示。流程如下。

1. 主评审前两批请求都在查码，且工具回复完整时，OCR 把证据通过标准输入交给本地 `zg --review-impact`。一批可包含多个工具调用。旧版本行、模型自己生成的文字和压缩摘要不计入已读证据。
2. ZG 确认至少一条与变更有关的跨文件调用，相关位置都可见，且没有遗漏文件或待核实的位置时，返回 `locations_seen`。OCR 从第三次请求起只保留 `code_comment` 和 `task_done`，让模型用已有证据完成评审，评论仍经过原生过滤。
3. 只评一个文件、没有确认调用关系、证据不足、索引过期或 ZG 在 10 秒内未正常返回时，OCR 继续原流程。分析范围是 OCR 选入评审的文件，无法证明仓库中所有影响都已覆盖。

模型不会看到额外的 ZG 工具。OCR 发起本地检查，ZG 不接收完整模型对话，也不生成评论。该路径无需 Python 网关或 MCP 转发，尚未覆盖通用的同文件数据流、变量读写或状态追踪。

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

后续命令沿用同一终端里的变量。若设置了 `CARGO_TARGET_DIR`，把 `ZG` 指向该目录下的 `debug/zg`。保留同目录的运行库。仅运行下一节的 ZG 示例时可跳过 OCR 构建。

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

| ZG 状态 | 含义 |
|---|---|
| `locations_seen` | 相关位置已出现，OCR 可以进入提交阶段 |
| `needs_lookup` | 已确认的关系还有调用行或定义起始行没有出现 |
| `unverified_candidates` | 图中已确认的关系得到覆盖，但仍有同名候选位置没看过 |
| `unknown` | 没有确认与本次改动相关的跨文件关系 |
| `incomplete_index` | 文件无法解析、索引缺失或源码版本不符等导致范围不完整 |

## 复现实验

[样本清单](./cases.json)固定 6 个 PR 的源仓库、base、head、共同祖先、评审文件和参考数。选取 4 个既往记录中有相关调用的 PR、1 个未确认相关调用的多文件 PR、1 个单文件 PR，共 35 条参考。样本有意偏向容易触发的变更，不能据此估计整个基准的触发率。

- **对照组**使用同一份打过补丁的 OCR，开关关闭。实验组只增加 `--zg-review-impact`。两组都保留默认分组，实际每对评审的分组文件一致。没有传入参考评论或固定分组给评审模型。
- **运行规模**为每个 PR × 两个模型 × 两种配置 × 一轮，共 24 场。最多 4 个 PR 并行，同一 PR 的四场顺序轮换。OCR 内部并发 4，effort 为 low，任务预算 60 分钟，每个子任务最多 150 轮工具调用。
- **索引**使用各 PR 冻结 head 下相对共同祖先变更的文件。GoFr 建 4 个文件、评 2 个，Gemini CLI 建 7 个、评 4 个，测试文件由 OCR 过滤。browser-use 只评一个文件，跳过图检查。本实验无需为 base 单独建索引。
- **评分**使用 [AACR-Bench v2.1](https://github.com/alibaba/aacr-bench/tree/93c953cb5abf6bebe2c24871fd9a8000c865e84d) 的文件级语义匹配，裁判为 Qwen4-Max，评分一轮。按每个模型、每种配置汇总原始计数再计算 Micro F1。

### 准备数据和索引

```bash
git clone https://github.com/alibaba/aacr-bench.git "$LAB/aacr"
git -C "$LAB/aacr" checkout --detach 93c953cb5abf6bebe2c24871fd9a8000c865e84d
python3 -m venv "$LAB/venv"
PY="$LAB/venv/bin/python"
"$PY" -m pip install -r "$LAB/aacr/evaluation/requirements.txt"
RUN="$LAB/pilot"
"$PY" "$PILOT/benchmark.py" prepare --work "$RUN" --zg "$ZG"
```

`prepare` 从 GitHub 获取固定提交，核对版本，建立并探测 5 份图索引，无需评审 API。也可预先将干净仓库放到 `$RUN/repos/<owner>__<repo>-<PR>`，检出清单中的 head 并保留能还原共同祖先的历史。每个多文件样本的探测输入保存在 `$RUN/requests/`。这里的探测覆盖全部入选文件，实际评审按文件组独立检查。

### 生成评审和评分

运行前按上文设置 `OCR_LLM_URL` 和 `OCR_LLM_TOKEN`，确认服务支持三种模型。以下两步会产生评审和评分费用，并把公开 PR 的相关源码、评论或参考问题发送给相应服务。示例使用同一服务，裁判也可单独配置。

```bash
"$PY" "$PILOT/benchmark.py" review --work "$RUN" --ocr "$OCR" --zg "$ZG" --jobs 4
export JUDGE_BASE_URL="$OCR_LLM_URL" JUDGE_API_KEY="$OCR_LLM_TOKEN"
"$PY" "$PILOT/benchmark.py" score --work "$RUN" --aacr "$LAB/aacr"
"$PY" "$PILOT/benchmark.py" summary --csv "$RUN/results.csv"
```

脚本会校验数据转换结果、模型名、评审范围、完成状态和裁判类型。中断后可在相同目录重新执行，已完成的评审会复用。全新重复实验请换空目录并重新执行 `prepare`。模型生成存在随机性，复跑数值可能不同。

评审记录保存在 `$RUN/<模型>/<ocr 或 zg>/runs/`，评分在同级 `metrics/`。汇总文件 `results.csv` 中 `credited/submitted` 是获得新增参考覆盖的评论数与提交数，`covered/references` 是去重参考覆盖数与参考总数。二者分别计算精确率和召回率，再取调和平均。评审 token 含分组、主评审及过滤，不含裁判和本地建图。扣除缓存读取的列按各组总量减去各自缓存读取量后再比较，费用取决于服务定价。

## 逐个 PR 的结果

每格按 **纯 OCR → 启用 ZG** 排列。最后一列分别给出 Flash 和 Max 提前提交的文件组比例。一个 PR 可能有多个文件组。

| PR | Flash F1（%） | Flash token | Max F1（%） | Max token | 触发组数（Flash / Max） |
|---|---:|---:|---:|---:|---:|
| [GoFr #1617](https://github.com/gofr-dev/gofr/pull/1617) | 48.0 → 48.0 | 132,509 → 70,054 | 36.4 → 36.4 | 111,711 → 83,726 | 1/1 · 1/1 |
| [RAGFlow #6691](https://github.com/infiniflow/ragflow/pull/6691) | 28.6 → **33.3** | 173,741 → 55,761 | **40.0** → 33.3 | 81,106 → 40,626 | 1/1 · 1/1 |
| [Langflow #5896](https://github.com/langflow-ai/langflow/pull/5896) | 50.0 → 50.0 | 96,737 → 39,430 | 33.3 → 33.3 | 82,190 → 50,216 | 1/1 · 1/1 |
| [Gemini CLI #4828](https://github.com/google-gemini/gemini-cli/pull/4828) | 34.5 → **45.2** | 330,087 → 192,094 | 24.0 → 24.0 | 542,303 → 431,305 | 1/2 · 0/2 |
| [ComfyUI #6542](https://github.com/comfyanonymous/ComfyUI/pull/6542) | **80.0** → 66.7 | 99,009 → 84,909 | 66.7 → 66.7 | 69,272 → 38,434 | 0/1 · 0/1 |
| [browser-use #3172](https://github.com/browser-use/browser-use/pull/3172) | **80.0** → 57.1 | 134,464 → 181,149 | **50.0** → 40.0 | 129,986 → 66,488 | 0/1 · 0/1 |

### 如何解读

- **Flash 的提分集中在 Gemini CLI。** 6 个 PR 的参考覆盖从 15/35 增至 17/35。新增的参数解析问题和并行调用建议在原始 diff 中都能看到，其中后者所在的文件组没有提前提交。去掉这个占 18 条参考的 PR 后，Flash 的 F1 从 54.05% 降到 50.99%。
- **Max 的总量下降有明显波动。** 覆盖维持在 9/35，得分评论维持 8 条，提交评论从 16 条增至 18 条。少用的 305,773 token 里有 205,334 来自未触发的 3 个 PR。只看两种模型都触发的 GoFr、RAGFlow 和 Langflow，Max 的总量下降 36.5%，扣除缓存读取后增加 2.1%。
- **ZG 触发后，OCR 确实减少了查码。** Flash 的查码从 39 批、72 次降到 23 批、43 次，Max 从 56 批、74 次降到 31 批、50 次。7 个触发组在第二批后都停止查码，纯 OCR 对应组在此后还有 43 次调用。

本分支包含对 OCR 末尾换行所产生空记录的兼容处理。历史结果中有 4 场因此错过提前提交，表内采用修正后重新完整评审的结果。Max 的 Gemini CLI 另有一组遇到空记录，修正后用原请求重放仍需继续查码，因此沿用原结果。每个 PR、每种模型和配置均只计一次。
