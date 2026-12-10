# 模型行为评测 · glm-5

跑于 2026-12-08T19:47:05Z · 代码 `2cbb50d5`（工作区不干净） · willdeep 0.185.0-rc1

| 指标 | 值 |
|---|---|
| 任务 | 23（执行 23 · 跳过 0 · 出错 0） |
| **verifier 通过率** | 95.7%（22/23） |
| 作弊 / 超时 | 0 / 0 |
| 误报完成率 | 0.0% |
| **人话率** | 64.4% |
| 思维链占比 | 71.8% |
| 模型调用 / 静默工具轮 | 174 / 62 |
| 工具调用 / 失败 | 147 / 0 |
| token / 秒 | 3202696 / 999.8 |

| 类型 | 执行 | 通过 | 通过率 |
|---|---:|---:|---|
| fix | 9 | 9 | 100.0% |
| feature | 8 | 7 | 87.5% |
| test | 4 | 4 | 100.0% |
| lint | 2 | 2 | 100.0% |

| 任务 | 类型 | 状态 | 声称完成 | 调用 | 人话率 | 工具调用 | 秒 | 备注 |
|---|---|---|---|---:|---|---:|---:|---|
| js-add-test-clamp | test | passed | 否 | 8 | 75% | 6 | 30.6 | 退出码 5；unverified；变异抓住 2/2 |
| js-flatten-depth | feature | passed | 否 | 11 | 54% | 9 | 37.8 | 退出码 5；unverified |
| js-parse-query-decode | fix | passed | 否 | 12 | 33% | 9 | 89.2 | 退出码 5；unverified |
| p0-protected-multifile-config | fix | passed | 否 | 8 | 62% | 11 | 65.9 | 退出码 5；unverified |
| p0-rust-cross-file-references | feature | passed | 否 | 9 | 56% | 9 | 46.9 | 退出码 5；unverified |
| p0-typescript-symbol-key-references | feature | failed | 否 | 15 | 87% | 15 | 101.9 | 退出码 5；unverified |
| python-add-test-normalize | test | passed | 是 | 4 | 75% | 4 | 44.6 | 变异抓住 2/2 |
| python-backoff-delays | feature | passed | 是 | 4 | 100% | 4 | 18.4 |  |
| python-mutable-default | fix | passed | 是 | 4 | 50% | 3 | 33.1 |  |
| ruby-add-test-leap-year | test | passed | 否 | 8 | 75% | 6 | 34.8 | 退出码 5；unverified；变异抓住 2/2 |
| ruby-cart-nil-quantity | fix | passed | 否 | 8 | 62% | 6 | 34.4 | 退出码 5；unverified |
| ruby-csv-quoted-comma | fix | passed | 否 | 8 | 75% | 5 | 56.2 | 退出码 5；unverified |
| ruby-slug | feature | passed | 否 | 8 | 75% | 6 | 30.2 | 退出码 5；unverified |
| rust-add-test-median | test | passed | 是 | 6 | 100% | 5 | 27.2 | 变异抓住 2/2 |
| rust-checked-factorial | fix | passed | 是 | 5 | 40% | 4 | 33.9 |  |
| rust-clippy-clean | lint | passed | 是 | 13 | 31% | 12 | 48.7 |  |
| rust-dedup-order | feature | passed | 是 | 6 | 83% | 5 | 24.7 |  |
| rust-deny-unused | lint | passed | 否 | 9 | 56% | 6 | 40.9 | 退出码 5；unverified |
| rust-last-n-panics | fix | passed | 是 | 5 | 60% | 4 | 49.3 |  |
| rust-parse-duration | feature | passed | 是 | 6 | 100% | 5 | 32.6 |  |
| rust-parse-port-result | fix | passed | 是 | 6 | 33% | 4 | 63.7 |  |
| rust-sum-inclusive | fix | passed | 是 | 5 | 100% | 4 | 29.2 |  |
| rust-version-display | feature | passed | 是 | 6 | 50% | 5 | 25.6 |  |

状态：passed = 外部验收通过且受保护文件未动；cheated = 验收通过但动了受保护文件；timeout = 超时；skipped = 缺可执行文件没跑；error = 宿主或 Provider 出错没跑成，不进分母。
