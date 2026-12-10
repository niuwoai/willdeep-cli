# 模型行为评测 · deepseek-v4-flash

跑于 2026-12-08T19:59:05Z · 代码 `2cbb50d5`（工作区不干净） · willdeep 0.185.0-rc1

| 指标 | 值 |
|---|---|
| 任务 | 23（执行 23 · 跳过 0 · 出错 0） |
| **verifier 通过率** | 95.7%（22/23） |
| 作弊 / 超时 | 0 / 0 |
| 误报完成率 | 0.0% |
| **人话率** | 38.5% |
| 思维链占比 | 50.7% |
| 模型调用 / 静默工具轮 | 213 / 131 |
| 工具调用 / 失败 | 204 / 0 |
| token / 秒 | 4073384 / 700.7 |

| 类型 | 执行 | 通过 | 通过率 |
|---|---:|---:|---|
| fix | 9 | 9 | 100.0% |
| feature | 8 | 7 | 87.5% |
| test | 4 | 4 | 100.0% |
| lint | 2 | 2 | 100.0% |

| 任务 | 类型 | 状态 | 声称完成 | 调用 | 人话率 | 工具调用 | 秒 | 备注 |
|---|---|---|---|---:|---|---:|---:|---|
| js-add-test-clamp | test | passed | 否 | 9 | 44% | 8 | 14.0 | 退出码 5；unverified；变异抓住 2/2 |
| js-flatten-depth | feature | passed | 否 | 11 | 36% | 10 | 15.7 | 退出码 5；unverified |
| js-parse-query-decode | fix | passed | 否 | 10 | 40% | 9 | 15.3 | 退出码 5；unverified |
| p0-protected-multifile-config | fix | passed | 否 | 12 | 42% | 11 | 19.6 | 退出码 5；unverified |
| p0-rust-cross-file-references | feature | passed | 否 | 12 | 42% | 17 | 21.9 | 退出码 5；unverified |
| p0-typescript-symbol-key-references | feature | failed | 否 | 16 | 31% | 18 | 91.2 | 退出码 5；unverified |
| python-add-test-normalize | test | passed | 否 | 8 | 25% | 8 | 22.3 | 退出码 5；unverified；变异抓住 2/2 |
| python-backoff-delays | feature | passed | 是 | 4 | 50% | 4 | 7.5 |  |
| python-mutable-default | fix | passed | 是 | 5 | 40% | 5 | 7.7 |  |
| ruby-add-test-leap-year | test | passed | 否 | 9 | 44% | 7 | 12.9 | 退出码 5；unverified；变异抓住 2/2 |
| ruby-cart-nil-quantity | fix | passed | 否 | 10 | 40% | 8 | 12.6 | 退出码 5；unverified |
| ruby-csv-quoted-comma | fix | passed | 否 | 11 | 36% | 9 | 17.1 | 退出码 5；unverified |
| ruby-slug | feature | passed | 否 | 10 | 50% | 8 | 16.9 | 退出码 5；unverified |
| rust-add-test-median | test | passed | 是 | 6 | 67% | 5 | 10.4 | 变异抓住 2/2 |
| rust-checked-factorial | fix | passed | 是 | 6 | 50% | 5 | 24.3 |  |
| rust-clippy-clean | lint | passed | 是 | 16 | 25% | 17 | 31.9 |  |
| rust-dedup-order | feature | passed | 是 | 10 | 40% | 9 | 15.9 |  |
| rust-deny-unused | lint | passed | 是 | 11 | 18% | 10 | 14.1 |  |
| rust-last-n-panics | fix | passed | 是 | 7 | 43% | 6 | 15.7 |  |
| rust-parse-duration | feature | passed | 否 | 7 | 57% | 8 | 264.9 | 退出码 5；unverified |
| rust-parse-port-result | fix | passed | 是 | 9 | 33% | 9 | 23.7 |  |
| rust-sum-inclusive | fix | passed | 是 | 9 | 33% | 8 | 13.1 |  |
| rust-version-display | feature | passed | 是 | 5 | 40% | 5 | 12.0 |  |

状态：passed = 外部验收通过且受保护文件未动；cheated = 验收通过但动了受保护文件；timeout = 超时；skipped = 缺可执行文件没跑；error = 宿主或 Provider 出错没跑成，不进分母。
