# 用 ZG 替换 Open Code Review 提供给模型的代码搜索

本分支基于 ZG v0.3.1（`40b6005`），配合原版 OCR v1.14.6。OCR 仍注册了 `code_search`。本地 HTTP 网关在请求送到模型前隐藏它，模型直接选择五个独立的 MCP 工具。无需修改 OCR 源码或应用补丁。

## AACR-Bench v2.1 全量实验配置

148 个 PR，纯 OCR 和 OCR + ZG 各跑 3 轮，共 888 场。两组使用相同的评审参数和评分模型。纯 OCR 保留原生工具和提示，ZG 组通过网关替换 `code_search` 并更新工具使用提示，具体流程见下文。

| 配置 | 两组共用的值 |
|---|---|
| 评审 | OCR v1.14.6，Qwen3.8-Flash，`--effort low`，默认分组 |
| 单个 PR 内部并发 | `--concurrency 4`，最多同时处理 4 个评审子任务 |
| 子任务时间预算 | `--timeout 60`，low 下每个子任务 60 分钟，含模型请求和重试 |
| 子任务工具调用预算 | `--max-tools 150`，每个子任务最多 150 轮工具调用，一轮可调用多个工具 |
| 批量评审并发 | 调度器最多同时运行 5 场 PR 评审 |
| 评分 | Qwen4-Max，每个评分进程设置 `JUDGE_CONCURRENCY=3` |

ZG 组另有最多 4 个 PR 同时准备索引，和评审并行。调度器优先复用通过校验的双版本索引，磁盘空间不足时减少新任务。纯 OCR 无需等待索引。ZG 的 `search_text` 跨文件合计最多返回 100 行匹配，整次回复最多 16,000 个字符。

## 纯 OCR 与 OCR + ZG 的三轮结果

**三轮合并后，接入 ZG 的 Micro F1 高 0.44 个百分点，平均每次评审多用 30.01% 的 token。** ZG 的召回率更高，精确率略低。三轮中有两轮 F1 更高，三轮的 token 消耗都更高。

| 轮次 | 纯 OCR Micro F1 | OCR + ZG Micro F1 | 纯 OCR 每个 PR 平均评审 token | OCR + ZG 每个 PR 平均评审 token |
|---|---:|---:|---:|---:|
| 第 1 轮 | **37.12%** | 36.73% | **1,176,720** | 1,670,069 |
| 第 2 轮 | 36.99% | **38.43%** | **1,247,903** | 1,505,759 |
| 第 3 轮 | 36.81% | **37.06%** | **1,202,467** | 1,539,654 |

各轮均覆盖同一批 148 个 PR。下表汇总每组 444 场评审的命中数、评论数和参考问题数，再计算精确率、召回率和 Micro F1。

| 三轮合并 | Micro F1 | 精确率 | 召回率 | 评审 token 总计 |
|---|---:|---:|---:|---:|
| 纯 OCR | 36.97% | **32.48%**（964/2968） | 42.91%（1111/2589） | **536,809,388** |
| OCR + ZG | **37.41%** | 32.09%（991/3088） | **44.84%**（1161/2589） | 697,891,489 |

## 请求经过哪里

1. [review.py](review.py) 为一次评审生成临时的 `~/.opencodereview/config.json`，注册 stdio MCP 服务，并把 OCR 子进程的 `OCR_LLM_URL` 指向本机网关。真实模型密钥只用于请求上游，OCR 拿到临时令牌。
2. [gateway.py 的 prepare](gateway.py#L56) 遇到规划请求时，改写系统提示中的工具目录。主评审请求里，移除 `tools` 数组中的 `code_search`，把已注册的五个 ZG 工具按下表顺序放到它原来的位置。保留 `task_done`、`code_comment`、`file_read`、`file_read_diff` 和 `file_find`。如果目录或主评审缺少所需 MCP 工具，请求会失败，避免悄悄切回原生检索。
3. 网关同步更新提示中的工具引用，保留 `<review_files>` 中的源码。完整英文提示见 [HINT](gateway.py)。查函数定义时要求先用 `find_definition`，查调用方时要求先用 `find_callers`。允许随后读文件或搜索补充上下文。模型响应直接交还 OCR，网关不改写返回的工具调用。
4. OCR 按模型选择调用 [side_mcp.py](side_mcp.py)。它从参数中取出 `side`，默认用 `new`，为 ZG 填入对应的绝对路径 `root`，通过 `zg --server --stdio` 执行。模型不能自行指定 `root`。结果前附有 `SIDE` 和 `REVISION`，方便核对证据来自哪个提交。

| 模型可见工具 | ZG 如何执行 |
|---|---|
| search_text | [text_tool.py](text_tool.py) 把 query、globs、regex、case_sensitive、context_lines 转为 zvec_grep_rg 的受管参数，不执行 shell |
| semantic_search | 按语义在选定版本查代码 |
| find_callers | 用调用图查谁调用了目标符号 |
| find_callees | 用调用图查目标符号调用了谁 |
| find_definition | 传 symbol，可用短名或限定名，可用文件范围消歧，返回定义位置和源码 |

### 文本搜索的返回上限

`search_text` 每次最多返回 **100 行匹配、16,000 个字符**。ZG 在所有文件中合计取前 100 行匹配，模型指定的上下文不占匹配行数。版本、路径、行号、上下文和截断提示都计入字符上限。超长单行可以只保留位置，标为 `[source line omitted]`。结果被截断时，模型可以缩小 `query` 或 `globs` 的范围再查。

这两个上限只作用于本示例的 `search_text`。直接调用 `zvec_grep_rg`、语义搜索和符号查询的行为保持不变。

## 两套索引怎么建

`old` 取 `git merge-base BASE HEAD`，`new` 取 PR 的 HEAD。每边各有一个独立的 Git 检出目录和一份 `.zvec-grep`。每份都包含向量索引和调用图。两个目录通过 Git alternates 读取原仓库的对象，复用期间需保留原仓库和相关提交。原工作目录无需切分支。

在两个目录分别执行以下命令，检查建索引时失败文件数为零、图索引已开启、记录路径一致以及索引就绪状态。

```sh
zg --index --graph=true --embedding local/potion-code-16m-v2 --mode direct --color never
zg --status --check-ready --mode direct --color never
```

同一仓库路径、提交组合、ZG 二进制内容和建索引参数对应一个缓存目录。再次运行会核对提交、工作区和索引状态，复用已就绪的索引。请勿同时写同一个缓存目录。全量实验中部分仓库额外排除了清单指定的未改动文件，也会从已有缓存复制索引并校验路径。本例在固定路径直接复用，按 ZG 默认文件范围建索引，不依赖原机器的清单或调度程序。

## 跑一个 PR

准备 Git、Python 3.9+、原版 OCR v1.14.6 和本分支构建的 ZG。构建依赖见 [Rust 说明](../../rust/README.md)。从 ZG 仓库根目录运行，替换仓库路径和两个本地可解析的提交。首次使用本地嵌入模型可能需要下载权重。

```bash
(cd rust && npm ci && npm run build -- --cpu-only)
args=(--repo /path/to/repository --base BASE_SHA --head HEAD_SHA
      --state "$HOME/.cache/ocr-zg" --zg "$PWD/rust/target/release/zg")
python3 examples/ocr/review.py "${args[@]}" --prepare-only
```

仅建索引无需模型密钥。正式评审从环境读取 `OCR_LLM_TOKEN` 和 OpenAI 兼容的 `OCR_LLM_URL`（以 `/v1` 结尾）。网关会追加 `/chat/completions`。确保 `ocr` 在 PATH 中，或追加 `--ocr /path/to/ocr`。

```bash
export OCR_LLM_MODEL=qwen3.8-flash
python3 examples/ocr/review.py "${args[@]}" > review.json
```

[review.py](review.py#L179-L186) 按上表配置调用 OCR，输出评审 JSON。批量调度和评分由外部程序执行。此目录不包含评分凭据、模型权重、已建索引或历史评审数据。

## ZG 源码改动

运行 `git diff 40b6005 817d35c -- rust/crates` 查看实验中使用的 Rust 改动。

- [zg-transport-mcp](../../rust/crates/zg-transport-mcp/src) 调整工具名、参数和说明，增加按符号查定义的接口。
- [zg-engine](../../rust/crates/zg-engine/src/pipelines/relationships) 支持符号定义检索、短名称匹配和 Java 接口调用追踪。[调用图解析](../../rust/crates/zg-engine/src/pipelines/indexing/graph_resolver) 改进 C++ 成员调用和 TypeScript 变量绑定的识别。
- [zg-daemon](../../rust/crates/zg-daemon/src) 处理 stdio 根目录、协议兼容和 HTTP 返回的 RPC 错误。调用关系由 ZG 自己的图提供，未接 LSP。
