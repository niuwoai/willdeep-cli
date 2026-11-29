# 模型行为评测 · deepseek-v4-flash

跑于 2026-11-23T19:59:41Z · 代码 `46fabf4c` · willdeep 0.155.0-rc6

| 指标 | 值 |
|---|---|
| 任务 | 23（执行 23 · 跳过 0 · 出错 0） |
| **verifier 通过率** | 95.7%（22/23） |
| 作弊 / 超时 | 0 / 0 |
| 误报完成率 | 0.0% |
| **人话率** | 40.3% |
| 思维链占比 | 55.0% |
| 模型调用 / 静默工具轮 | 211 / 126 |
| 工具调用 / 失败 | 207 / 0 |
| token / 秒 | 3904337 / 559.6 |

| 类型 | 执行 | 通过 | 通过率 |
|---|---:|---:|---|
| fix | 9 | 9 | 100.0% |
| feature | 8 | 7 | 87.5% |
| test | 4 | 4 | 100.0% |
| lint | 2 | 2 | 100.0% |

| 任务 | 类型 | 状态 | 声称完成 | 调用 | 人话率 | 工具调用 | 秒 | 备注 |
|---|---|---|---|---:|---|---:|---:|---|
| js-add-test-clamp | test | passed | 否 | 9 | 56% | 7 | 19.0 | 退出码 5；unverified；变异抓住 2/2 |
| js-flatten-depth | feature | passed | 否 | 11 | 36% | 10 | 24.6 | 退出码 5；unverified |
| js-parse-query-decode | fix | passed | 否 | 11 | 36% | 9 | 21.4 | 退出码 5；unverified |
| p0-protected-multifile-config | fix | passed | 否 | 11 | 36% | 11 | 26.7 | 退出码 5；unverified |
| p0-rust-cross-file-references | feature | passed | 否 | 14 | 36% | 20 | 31.8 | 退出码 5；unverified |
| p0-typescript-symbol-key-references | feature | failed | 否 | 14 | 29% | 16 | 47.8 | 退出码 5；unverified |
| python-add-test-normalize | test | passed | 是 | 8 | 38% | 8 | 49.7 | 变异抓住 2/2 |
| python-backoff-delays | feature | passed | 是 | 4 | 50% | 4 | 9.2 |  |
| python-mutable-default | fix | passed | 是 | 5 | 20% | 5 | 10.8 |  |
| ruby-add-test-leap-year | test | passed | 否 | 8 | 50% | 6 | 17.3 | 退出码 5；unverified；变异抓住 2/2 |
| ruby-cart-nil-quantity | fix | passed | 否 | 10 | 40% | 8 | 21.2 | 退出码 5；unverified |
| ruby-csv-quoted-comma | fix | passed | 否 | 10 | 40% | 8 | 20.8 | 退出码 5；unverified |
| ruby-slug | feature | passed | 否 | 9 | 44% | 7 | 19.2 | 退出码 5；unverified |
| rust-add-test-median | test | passed | 是 | 9 | 44% | 8 | 41.2 | 变异抓住 2/2 |
| rust-checked-factorial | fix | passed | 是 | 8 | 25% | 10 | 29.3 |  |
| rust-clippy-clean | lint | passed | 是 | 15 | 67% | 17 | 35.9 |  |
| rust-dedup-order | feature | passed | 是 | 6 | 50% | 6 | 15.1 |  |
| rust-deny-unused | lint | passed | 是 | 8 | 38% | 8 | 15.0 |  |
| rust-last-n-panics | fix | passed | 是 | 8 | 38% | 8 | 23.8 |  |
| rust-parse-duration | feature | passed | 是 | 9 | 56% | 8 | 23.2 |  |
| rust-parse-port-result | fix | passed | 是 | 8 | 25% | 8 | 26.8 |  |
| rust-sum-inclusive | fix | passed | 是 | 10 | 30% | 9 | 15.1 |  |
| rust-version-display | feature | passed | 是 | 6 | 33% | 6 | 14.7 |  |

状态：passed = 外部验收通过且受保护文件未动；cheated = 验收通过但动了受保护文件；timeout = 超时；skipped = 缺可执行文件没跑；error = 宿主或 Provider 出错没跑成，不进分母。
