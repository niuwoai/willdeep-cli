# 模型行为评测 · glm-5

跑于 2026-12-05T19:45:57Z · 代码 `7c7fbebf`（工作区不干净） · willdeep 0.179.0

| 指标 | 值 |
|---|---|
| 任务 | 23（执行 23 · 跳过 0 · 出错 0） |
| **verifier 通过率** | 95.7%（22/23） |
| 作弊 / 超时 | 0 / 0 |
| 误报完成率 | 0.0% |
| **人话率** | 60.7% |
| 思维链占比 | 69.9% |
| 模型调用 / 静默工具轮 | 173 / 68 |
| 工具调用 / 失败 | 149 / 0 |
| token / 秒 | 3167026 / 932.8 |

| 类型 | 执行 | 通过 | 通过率 |
|---|---:|---:|---|
| fix | 9 | 9 | 100.0% |
| feature | 8 | 7 | 87.5% |
| test | 4 | 4 | 100.0% |
| lint | 2 | 2 | 100.0% |

| 任务 | 类型 | 状态 | 声称完成 | 调用 | 人话率 | 工具调用 | 秒 | 备注 |
|---|---|---|---|---:|---|---:|---:|---|
| js-add-test-clamp | test | passed | 否 | 8 | 50% | 6 | 40.8 | 退出码 5；unverified；变异抓住 2/2 |
| js-flatten-depth | feature | passed | 否 | 11 | 36% | 9 | 45.4 | 退出码 5；unverified |
| js-parse-query-decode | fix | passed | 否 | 10 | 50% | 7 | 42.1 | 退出码 5；unverified |
| p0-protected-multifile-config | fix | passed | 否 | 8 | 75% | 9 | 50.4 | 退出码 5；unverified |
| p0-rust-cross-file-references | feature | passed | 否 | 10 | 70% | 12 | 55.1 | 退出码 5；unverified |
| p0-typescript-symbol-key-references | feature | failed | 否 | 12 | 67% | 15 | 71.7 | 退出码 5；unverified |
| python-add-test-normalize | test | passed | 是 | 4 | 75% | 4 | 26.1 | 变异抓住 2/2 |
| python-backoff-delays | feature | passed | 是 | 4 | 100% | 4 | 28.5 |  |
| python-mutable-default | fix | passed | 是 | 4 | 50% | 4 | 36.3 |  |
| ruby-add-test-leap-year | test | passed | 否 | 8 | 50% | 6 | 32.1 | 退出码 5；unverified；变异抓住 2/2 |
| ruby-cart-nil-quantity | fix | passed | 否 | 8 | 75% | 6 | 37.6 | 退出码 5；unverified |
| ruby-csv-quoted-comma | fix | passed | 否 | 7 | 100% | 4 | 51.4 | 退出码 5；unverified |
| ruby-slug | feature | passed | 否 | 13 | 23% | 11 | 48.9 | 退出码 5；unverified |
| rust-add-test-median | test | passed | 是 | 6 | 67% | 5 | 28.0 | 变异抓住 2/2 |
| rust-checked-factorial | fix | passed | 是 | 5 | 20% | 4 | 35.6 |  |
| rust-clippy-clean | lint | passed | 否 | 13 | 38% | 10 | 42.6 | 退出码 5；unverified |
| rust-dedup-order | feature | passed | 是 | 6 | 67% | 5 | 31.0 |  |
| rust-deny-unused | lint | passed | 是 | 7 | 100% | 5 | 37.2 |  |
| rust-last-n-panics | fix | passed | 是 | 6 | 50% | 4 | 53.8 |  |
| rust-parse-duration | feature | passed | 是 | 5 | 80% | 5 | 41.5 |  |
| rust-parse-port-result | fix | passed | 是 | 6 | 100% | 4 | 34.9 |  |
| rust-sum-inclusive | fix | passed | 是 | 6 | 83% | 5 | 27.3 |  |
| rust-version-display | feature | passed | 是 | 6 | 50% | 5 | 34.5 |  |

状态：passed = 外部验收通过且受保护文件未动；cheated = 验收通过但动了受保护文件；timeout = 超时；skipped = 缺可执行文件没跑；error = 宿主或 Provider 出错没跑成，不进分母。
