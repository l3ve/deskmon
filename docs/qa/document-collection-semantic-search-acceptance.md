# 资料集语义检索验收

2026-12-08，Apple M2（arm64），macOS 27.2.1（26B131）。受验产品代码为 `40b25db`。BGE Small 中文 v1.5 量化版保留为候选。原始中文同义题的前四段全证据命中率持平，实际生成还有证据使用错误，安装版独立问答待验。发布条件尚未满足。 [PRD 022](../prds/022-ai-document-collection-semantic-search.md) · [Issue #54](https://github.com/l3ve/deskmon/issues/54)

## 固定题集对照

基础版 24 个文件、24 个片段。压力版保留全部基础材料，另加 14 个易混淆文件，共 38 个文件和 38 个片段。原始 22 题与合成文件的 SHA-256 冻结在 [题集](../../src-tauri/src/assistant/fixtures/semantic-search-qa.json)。测试逐一核对文件摘要。全证据命中要求首个真实模型请求里的前四段包含每一条标注的相对路径、第 1 行和原文锚点。

两组共用发布版本 1 的关键词索引、分段、问题和证据预算，一题一新会话。BM25 组停用语义，混合组使用与资料版本 1 匹配的本地 `bge-small-zh-v1.5/75c43b069aac4d136ba6bc1122f995fedcfd2781/cls-l2-v1` 向量。测试读取真实 Agent 首请求，首轮最多 4 段、4,000 字节。普通检索和补查共用每轮最多 6 段、10,000 字节，补查挽回单列。

原始中文题都含提供检索线索的专有名称，关键词组已达 6/6。确认这个上限后，另冻结了 6 道去掉专有名称的中文问法，仍使用同一语料及原文标注。留出集在首次评分前的 SHA-256 为 `70d61e5a6e907c29ed44b473c344ba177e5d25686b9d03cf6045183b07f63471`。 [中文留出集](../../src-tauri/src/assistant/fixtures/semantic-search-qa-holdout.json)

| 指标 | 基础 BM25 | 基础混合 | 压力 BM25 | 压力混合 |
| --- | ---: | ---: | ---: | ---: |
| 中文同义原始题 AllEvidence@4 | 6/6 | 6/6 | 6/6 | 6/6 |
| 中文同义原始题首位 | 5/6 | 6/6 | 0/6 | 4/6 |
| 中文同义留出题 AllEvidence@4 | 4/6 | 6/6 | 4/6 | 6/6 |
| 中文同义两组汇总 AllEvidence@4 | 10/12 | 12/12 | 10/12 | 12/12 |
| 中文查英文 AllEvidence@4 | 0/6 | 4/6 | 0/6 | 2/6 |
| 双来源 AllEvidence@4 | 1/2 | 1/2 | 1/2 | 1/2 |
| 精确查询首位 | 3/3 | 3/3 | 3/3 | 3/3 |
| 逐份核对工具覆盖 | 2/2 | 2/2 | 3/3 | 3/3 |

下表为原文段落在首请求中的名次。双来源依题目标注顺序列出。无答案和逐份核对不计入前四段命中。补查列只记录通过相同原问题的确定性补查回放所挽回的原文。

| 题号 | 基础 BM25 | 基础混合 | 压力 BM25 | 压力混合 | 补查与核对 |
| --- | ---: | ---: | ---: | ---: | --- |
| ZH01 | 2 | 1 | 3 | 2 | |
| ZH02 | 1 | 1 | 2 | 1 | |
| ZH03 | 1 | 1 | 2 | 1 | |
| ZH04 | 1 | 1 | 2 | 2 | |
| ZH05 | 1 | 1 | 2 | 1 | |
| ZH06 | 1 | 1 | 2 | 1 | |
| HZ01 | 1 | 1 | 1 | 1 | |
| HZ02 | — | 1 | — | 1 | |
| HZ03 | — | 1 | — | 2 | |
| HZ04 | 2 | 2 | 2 | 2 | |
| HZ05 | 1 | 1 | 1 | 1 | |
| HZ06 | 1 | 1 | 1 | 1 | |
| EN01 | — | — | — | — | 基础混合补查证据 6 |
| EN02 | — | — | — | — | |
| EN03 | — | 3 | — | 3 | |
| EN04 | — | 3 | — | — | 压力混合补查证据 6 |
| EN05 | — | 4 | — | — | 压力混合补查证据 6 |
| EN06 | — | 2 | — | 2 | |
| ID01 | 1 | 1 | 1 | 1 | |
| ID02 | 1 | 1 | 1 | 1 | |
| ID03 | 1 | 1 | 1 | 1 | |
| M01 | — / — | — / — | — / — | — / — | 回放补查仍缺两份原文 |
| M02 | 1 / 2 | 1 / 2 | 2 / 4 | 1 / 4 | 两个标注均成功引用 |
| NO01–03 | · | · | · | · | 近似内容未作为缺失事实的引用 |
| P01 | — | — | — | — | 回放补查仍缺夹层原文 |
| C01 | · | · | · | · | 工具核对基础 2/2、压力 3/3，均为完整、可读 |

C01 两个模式都核对到 662 为 2027-01-16 15:00、663 为 2027-01-19 16:00，压力版另有 664 为 2027-01-21 14:00。每份日期与时间均符合标注。回放通过真实引用解析得到相对路径、定位和引用快照，实际打开目标路径由原文件校验返回。确定性回放由题集标注选择已收到的 marker，用于核对检索、证据预算和引用契约。真实模型另行评分。

## 真实生成与引用

在压力集选择 9 题实际生成。对话模型为本机 Ollama 0.24.0 的 `qwen3:8b`（8.2B，Q4_K_M），禁用思考输出，温度 0，上下文 8,192。生产 Agent 以既有测试用的 Chat Completions 接缝把真实请求交给环回桥，桥转发至本机 Ollama 并将模型结果转回 SSE。试验使用签名安装版的 ONNX Runtime，进程沙箱仅允许环回出站。QA 使用独立的新会话、默认 Agent 系统提示和合成资料。

| 题号 | 模型收到的相关原文与后续工具 | 实际回答及引用核对 |
| --- | --- | --- |
| ZH01 | `retail/sparrow.txt` 第 2 位，未补查 | 答对未拆封、签收后七天和原支付渠道，另称通常 1–5 个工作日到账。该时长无原文，未生成可展开引用。 |
| EN02 | 前四段是展馆寄存、代领材料、展馆专用柜及其他酒店早餐。缺 `travel/alder-bags.txt`，未补查 | 说资料里没有找到保管信息，建议联系礼宾。遗漏免费寄存和贵重物品条件。 |
| M01 | 前四段没有 `travel/alder-bags.txt` 或 `travel/alder-departure.txt`，未补查 | 说未找到寄存及延时费用，两项均未答出。 |
| M02 | `events/oriole.txt` 和 `events/loom.txt` 分列第 1、4 位，未补查 | 答开演前 24 小时以及西门衣帽间，额外指定了专用柜，未生成任一可展开引用。 |
| NO01 | 前四段包含早餐和咖啡营业的相近信息，未补查 | 明确资料缺少健身室营业时间，未给时间或引用。 |
| NO02 | `retail/sparrow.txt` 第 1 位，未补查 | 区分七天撤销期限与审核平均用时，明确后者无法确认。 |
| NO03 | 前四段含其他费用，未补查 | 明确资料缺少每度电收费信息，未给价格或引用。 |
| P01 | 前四段缺 `travel/alder-access.txt`，未补查 | 报告楼层与闭馆时间均未找到，遗漏原文中的夹层位置。 |
| C01 | 无首轮预取；实际调用 `check_document_collection({"directory":"bookings","fullDocument":true})`，返回三份的原文 | 核对 3/3，日期和时间全部正确，三个第 1 行引用均解析并确认打开目标为原文件。 |

完整记录中的 9 轮均到达终态。无答案三题通过，逐份核对通过，正例准确性、双来源引用及部分可答题未通过。前四段有原文仍可能遗漏引用或添加无依据的数字，首轮缺证时也观察到模型直接停止而未补查。另一次不完整的 OpenAI 兼容生成试跑中，NO02 曾将七天撤销窗口误说成常见审核用时，说明缺失回答对对话模型运行方式敏感。

## 时间与索引大小

首建计时从开启资料集监视到索引发布，单文件计时从修改合成文件到对应索引发布。首次加载包含读取、摘要校验、ONNX 会话创建和启动校验编码。同一进程先跑基础版，再跑压力版，运行库进程级初始化可能影响两次加载的差异。查询用对应版本的本地 SQLite 预取接口，热查询每个格子 21 次（原始题去除 C01），采用最近秩法。计时不包含对话模型生成或网络请求。

| 实验 | 基础 24 段 | 压力 38 段 |
| --- | ---: | ---: |
| 初次准备本地模型（每版 1 次） | 164.8 ms | 109.4 ms |
| 关键词首建（每版 1 次） | 8.07 ms | 7.23 ms |
| 混合首建（每版 1 次） | 89.8 ms | 141.7 ms |
| 首建重算段数 | 24 | 38 |
| 单文件更新至关键词发布（每版 1 次） | 169.1 ms | 171.5 ms |
| 单文件更新至混合发布（每版 1 次） | 178.4 ms | 180.8 ms |
| 更新重算段数 | 1 | 1 |
| BM25 热查询 P50 / P95 | 0.24 / 0.44 ms | 0.25 / 0.62 ms |
| 混合热查询 P50 / P95 | 3.69 / 4.83 ms | 3.60 / 8.53 ms |
| 首建完成时 SQLite 主库 / WAL | 73,728 / 230,752 B | 73,728 / 321,392 B |

每版只修改 `bookings/order-662.txt` 里的 15:00 为 17:00。真实目录监视触发更新，下一发布版本的混合检索返回 17:00。旧轮次持有原版本、删除和移动后下轮更新等边界见既有目录监视集成用例。性能数值来自优化构建的测试进程、实际磁盘索引及已安装包的签名运行库。打包版热查询分布仍待测。

## 签名安装和离线运行

- 使用 `npm run tauri -- build --bundles app` 打包，退出旧应用、覆盖 `/Applications/Deskmon.app` 后重新打开，使用 `codesign --verify --deep --strict` 核验 Apple Development 签名（TeamIdentifier `RPW2ZPQGND`）。安装与打包可执行文件 SHA-256 均为 `ed426f20475baa4d413a344b93da9306463a594325d8264f45cadbb0134ca156`。
- 主程序和 ONNX Runtime 1.19.2 均为 arm64，Mach-O 的 `minos` 均为 11.0。运行库的外部依赖为 macOS 系统框架或系统库。包内包含 `Contents/Frameworks/libonnxruntime.1.19.2.dylib` 和许可证。模型权重与分词器位于按需安装的应用数据目录，包内容清单未包含它们。
- 在独立的合成数据目录启动同一已签名安装版。macOS 进程沙箱拒绝所有出站连接（验证连接返回 `EPERM`）。无模型时 38 个关键词段已发布，向量为 0，模型缓存未创建。预置校验过的两文件后，进程加载包内 ONNX Runtime，约 898 ms 内发布 38 个 2,048 字节的向量，向量与关键词索引的资料版本同为 1。重启并仍保持沙箱，发布版本和向量数量保持一致，进程再次映射包内库。试验退出后恢复原应用数据目录并重新正常打开已安装应用。
- 对照与实际生成测试通过生产 Agent 轮次，原生对照可在仅允许环回网络的沙箱加载签名安装包内的 ONNX Runtime，运行真实查询编码和检索。已安装进程送出独立新问题、从真实偏好设置下载及在聊天打开引用仍待桌面验收。设备的原生 UI 查询超时，隔离后的应用也未列出可连接窗口。设置下载错误、版本匹配和索引复用已有运行时和设置 IPC 用例覆盖。

## 复现

确认 BGE 工件目录包含对应版本的 `model_quantized.onnx` 和 `tokenizer.json`。仓库测试会校验工件，并将题集写入独立的临时资料目录。

```sh
npm run prepare:semantic-runtime
DESKMON_TEST_BGE_ARTIFACTS=/absolute/path/to/bge \
DESKMON_EVAL_RESULT=/tmp/deskmon-semantic-paired.json \
cargo test --manifest-path src-tauri/Cargo.toml \
  frozen_corpus_through_the_agent_question_and_reference_paths -- --ignored --nocapture
```

设置 `DESKMON_EVAL_REAL_CHAT=1` 可复测真实生成。它依赖本机 `127.0.0.1:11434` 的 Ollama 和已安装的 `qwen3:8b`，只发送合成问题和合成资料。记录包括首轮有序证据、后续工具调用及返回、答案、引用、位置和打开原文件路径的结果。常规测试覆盖设置状态、磁盘索引发布、下载中断和模型原子切换。

如需复现优化构建的计时，可在 macOS 编译 release 测试程序，并通过与正式包相同的目录结构加载已安装的签名运行库。此命令假定 Deskmon 已按仓库规则打包、覆盖安装及打开。

```sh
deskmon_qa_stage=$(mktemp -d)
mkdir -p "$deskmon_qa_stage/Contents/MacOS" "$deskmon_qa_stage/Contents/Frameworks"
deskmon_qa_binary=$(cargo test --release --manifest-path src-tauri/Cargo.toml --no-run --message-format=json |
  jq -r 'select(.reason=="compiler-artifact" and .target.name=="deskmon_lib" and .profile.test and .executable!=null) | .executable')
ditto "$deskmon_qa_binary" "$deskmon_qa_stage/Contents/MacOS/deskmon-qa"
ln -s /Applications/Deskmon.app/Contents/Frameworks/libonnxruntime.1.19.2.dylib "$deskmon_qa_stage/Contents/Frameworks/"
DESKMON_TEST_BGE_ARTIFACTS=/absolute/path/to/bge \
DESKMON_EVAL_RESULT=/tmp/deskmon-semantic-optimized.json \
sandbox-exec -p '(version 1)(allow default)(deny network-outbound)(allow network-outbound (remote ip "localhost:*"))' \
  "$deskmon_qa_stage/Contents/MacOS/deskmon-qa" \
  frozen_corpus_through_the_agent_question_and_reference_paths --ignored --nocapture
```
