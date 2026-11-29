# 模型行为评测 · deepseek-v4-pro

跑于 2026-11-27T20:04:34Z · 代码 `3cdcb5b9`（工作区不干净） · willdeep 0.164.0-rc1

| 指标 | 值 |
|---|---|
| 任务 | 23（执行 17 · 跳过 0 · 出错 6） |
| **verifier 通过率** | 94.1%（16/17） |
| 作弊 / 超时 | 0 / 0 |
| 误报完成率 | 0.0% |
| **人话率** | 35.7% |
| 思维链占比 | 51.7% |
| 模型调用 / 静默工具轮 | 143 / 92 |
| 工具调用 / 失败 | 146 / 0 |
| token / 秒 | 2702772 / 488.9 |

| 类型 | 执行 | 通过 | 通过率 |
|---|---:|---:|---|
| fix | 6 | 6 | 100.0% |
| feature | 6 | 5 | 83.3% |
| test | 4 | 4 | 100.0% |
| lint | 1 | 1 | 100.0% |

| 任务 | 类型 | 状态 | 声称完成 | 调用 | 人话率 | 工具调用 | 秒 | 备注 |
|---|---|---|---|---:|---|---:|---:|---|
| js-add-test-clamp | test | passed | 否 | 8 | 38% | 6 | 22.7 | 退出码 5；unverified；变异抓住 2/2 |
| js-flatten-depth | feature | passed | 否 | 9 | 33% | 7 | 23.3 | 退出码 5；unverified |
| js-parse-query-decode | fix | passed | 否 | 10 | 30% | 8 | 23.7 | 退出码 5；unverified |
| p0-protected-multifile-config | fix | passed | 否 | 15 | 33% | 17 | 46.4 | 退出码 5；unverified |
| p0-rust-cross-file-references | feature | passed | 否 | 11 | 36% | 21 | 40.6 | 退出码 5；unverified |
| p0-typescript-symbol-key-references | feature | failed | 否 | 14 | 21% | 16 | 61.9 | 退出码 5；unverified |
| python-add-test-normalize | test | passed | 是 | 4 | 50% | 4 | 14.6 | 变异抓住 2/2 |
| python-backoff-delays | feature | passed | 是 | 6 | 17% | 6 | 31.6 |  |
| python-mutable-default | fix | passed | 是 | 4 | 50% | 4 | 17.8 |  |
| ruby-add-test-leap-year | test | passed | 否 | 8 | 50% | 6 | 22.2 | 退出码 5；unverified；变异抓住 2/2 |
| ruby-cart-nil-quantity | fix | passed | 否 | 10 | 40% | 8 | 28.9 | 退出码 5；unverified |
| ruby-csv-quoted-comma | fix | passed | 否 | 8 | 38% | 6 | 20.3 | 退出码 5；unverified |
| ruby-slug | feature | passed | 否 | 8 | 50% | 6 | 28.8 | 退出码 5；unverified |
| rust-add-test-median | test | passed | 是 | 5 | 40% | 5 | 21.0 | 变异抓住 2/2 |
| rust-checked-factorial | fix | passed | 是 | 7 | 14% | 8 | 30.7 |  |
| rust-clippy-clean | lint | passed | 是 | 8 | 62% | 11 | 31.8 |  |
| rust-dedup-order | feature | passed | 是 | 8 | 25% | 7 | 22.6 |  |
| rust-deny-unused | lint | error | - | - | - | - | 0.9 | 退出码 3 |
| rust-last-n-panics | fix | error | - | - | - | - | 1.1 | 退出码 3 |
| rust-parse-duration | feature | error | - | - | - | - | 0.5 | 退出码 3 |
| rust-parse-port-result | fix | error | - | - | - | - | 0.7 | 退出码 3 |
| rust-sum-inclusive | fix | error | - | - | - | - | 0.5 | 退出码 3 |
| rust-version-display | feature | error | - | - | - | - | 0.6 | 退出码 3 |

状态：passed = 外部验收通过且受保护文件未动；cheated = 验收通过但动了受保护文件；timeout = 超时；skipped = 缺可执行文件没跑；error = 宿主或 Provider 出错没跑成，不进分母。
