# 模型行为评测 · glm-5

跑于 2026-11-29T19:48:32Z · 代码 `e2f681d5` · willdeep 0.166.0-rc2

| 指标 | 值 |
|---|---|
| 任务 | 23（执行 23 · 跳过 0 · 出错 0） |
| **verifier 通过率** | 95.7%（22/23） |
| 作弊 / 超时 | 0 / 0 |
| 误报完成率 | 0.0% |
| **人话率** | 62.3% |
| 思维链占比 | 73.3% |
| 模型调用 / 静默工具轮 | 191 / 72 |
| 工具调用 / 失败 | 168 / 0 |
| token / 秒 | 3554236 / 1079.7 |

| 类型 | 执行 | 通过 | 通过率 |
|---|---:|---:|---|
| fix | 9 | 9 | 100.0% |
| feature | 8 | 7 | 87.5% |
| test | 4 | 4 | 100.0% |
| lint | 2 | 2 | 100.0% |

| 任务 | 类型 | 状态 | 声称完成 | 调用 | 人话率 | 工具调用 | 秒 | 备注 |
|---|---|---|---|---:|---|---:|---:|---|
| js-add-test-clamp | test | passed | 否 | 7 | 86% | 5 | 32.5 | 退出码 5；unverified；变异抓住 2/2 |
| js-flatten-depth | feature | passed | 否 | 11 | 54% | 9 | 36.4 | 退出码 5；unverified |
| js-parse-query-decode | fix | passed | 否 | 14 | 43% | 11 | 53.6 | 退出码 5；unverified |
| p0-protected-multifile-config | fix | passed | 否 | 8 | 75% | 9 | 36.7 | 退出码 5；unverified |
| p0-rust-cross-file-references | feature | passed | 否 | 10 | 70% | 12 | 43.9 | 退出码 5；unverified |
| p0-typescript-symbol-key-references | feature | failed | 否 | 19 | 47% | 22 | 213.4 | 退出码 5；unverified |
| python-add-test-normalize | test | passed | 是 | 4 | 75% | 4 | 26.9 | 变异抓住 2/2 |
| python-backoff-delays | feature | passed | 是 | 4 | 25% | 4 | 29.9 |  |
| python-mutable-default | fix | passed | 是 | 4 | 75% | 4 | 23.3 |  |
| ruby-add-test-leap-year | test | passed | 否 | 9 | 67% | 7 | 33.7 | 退出码 5；unverified；变异抓住 2/2 |
| ruby-cart-nil-quantity | fix | passed | 否 | 8 | 88% | 5 | 50.3 | 退出码 5；unverified |
| ruby-csv-quoted-comma | fix | passed | 否 | 17 | 41% | 15 | 73.9 | 退出码 5；unverified |
| ruby-slug | feature | passed | 否 | 8 | 62% | 6 | 33.6 | 退出码 5；unverified |
| rust-add-test-median | test | passed | 是 | 6 | 83% | 4 | 27.4 | 变异抓住 2/2 |
| rust-checked-factorial | fix | passed | 是 | 6 | 50% | 4 | 44.2 |  |
| rust-clippy-clean | lint | passed | 是 | 13 | 15% | 12 | 44.6 |  |
| rust-dedup-order | feature | passed | 是 | 5 | 100% | 5 | 22.2 |  |
| rust-deny-unused | lint | passed | 是 | 8 | 50% | 6 | 38.1 |  |
| rust-last-n-panics | fix | passed | 是 | 6 | 100% | 4 | 37.4 |  |
| rust-parse-duration | feature | passed | 是 | 5 | 60% | 5 | 37.9 |  |
| rust-parse-port-result | fix | passed | 是 | 7 | 100% | 6 | 46.6 |  |
| rust-sum-inclusive | fix | passed | 是 | 6 | 100% | 4 | 28.0 |  |
| rust-version-display | feature | passed | 是 | 6 | 100% | 5 | 65.2 |  |

状态：passed = 外部验收通过且受保护文件未动；cheated = 验收通过但动了受保护文件；timeout = 超时；skipped = 缺可执行文件没跑；error = 宿主或 Provider 出错没跑成，不进分母。
