# 模型行为评测 · glm-5

跑于 2026-11-30T19:48:14Z · 代码 `853bfd6d`（工作区不干净） · willdeep 0.170.0-rc1

| 指标 | 值 |
|---|---|
| 任务 | 23（执行 23 · 跳过 0 · 出错 0） |
| **verifier 通过率** | 95.7%（22/23） |
| 作弊 / 超时 | 0 / 0 |
| 误报完成率 | 0.0% |
| **人话率** | 71.8% |
| 思维链占比 | 71.9% |
| 模型调用 / 静默工具轮 | 167 / 47 |
| 工具调用 / 失败 | 150 / 0 |
| token / 秒 | 2999681 / 1061.0 |

| 类型 | 执行 | 通过 | 通过率 |
|---|---:|---:|---|
| fix | 9 | 9 | 100.0% |
| feature | 8 | 7 | 87.5% |
| test | 4 | 4 | 100.0% |
| lint | 2 | 2 | 100.0% |

| 任务 | 类型 | 状态 | 声称完成 | 调用 | 人话率 | 工具调用 | 秒 | 备注 |
|---|---|---|---|---:|---|---:|---:|---|
| js-add-test-clamp | test | passed | 否 | 7 | 100% | 5 | 38.5 | 退出码 5；unverified；变异抓住 2/2 |
| js-flatten-depth | feature | passed | 否 | 11 | 54% | 9 | 41.5 | 退出码 5；unverified |
| js-parse-query-decode | fix | passed | 否 | 12 | 58% | 9 | 62.5 | 退出码 5；unverified |
| p0-protected-multifile-config | fix | passed | 否 | 8 | 88% | 9 | 43.1 | 退出码 5；unverified |
| p0-rust-cross-file-references | feature | passed | 否 | 8 | 100% | 13 | 106.8 | 退出码 5；unverified |
| p0-typescript-symbol-key-references | feature | failed | 否 | 16 | 50% | 20 | 82.5 | 退出码 5；unverified；动了受保护文件 |
| python-add-test-normalize | test | passed | 是 | 4 | 100% | 4 | 33.1 | 变异抓住 2/2 |
| python-backoff-delays | feature | passed | 是 | 4 | 100% | 4 | 22.6 |  |
| python-mutable-default | fix | passed | 是 | 4 | 100% | 4 | 28.7 |  |
| ruby-add-test-leap-year | test | passed | 否 | 8 | 100% | 6 | 37.2 | 退出码 5；unverified；变异抓住 2/2 |
| ruby-cart-nil-quantity | fix | passed | 否 | 8 | 62% | 5 | 42.4 | 退出码 5；unverified |
| ruby-csv-quoted-comma | fix | passed | 否 | 8 | 50% | 6 | 40.3 | 退出码 5；unverified |
| ruby-slug | feature | passed | 否 | 8 | 100% | 6 | 32.3 | 退出码 5；unverified |
| rust-add-test-median | test | passed | 是 | 5 | 80% | 5 | 28.5 | 变异抓住 2/2 |
| rust-checked-factorial | fix | passed | 是 | 6 | 50% | 4 | 58.2 |  |
| rust-clippy-clean | lint | passed | 是 | 9 | 78% | 7 | 41.1 |  |
| rust-dedup-order | feature | passed | 是 | 5 | 60% | 5 | 30.1 |  |
| rust-deny-unused | lint | passed | 是 | 7 | 57% | 5 | 38.5 |  |
| rust-last-n-panics | fix | passed | 是 | 6 | 50% | 4 | 97.5 |  |
| rust-parse-duration | feature | passed | 是 | 5 | 100% | 5 | 35.3 |  |
| rust-parse-port-result | fix | passed | 是 | 6 | 50% | 6 | 38.5 |  |
| rust-sum-inclusive | fix | passed | 是 | 6 | 100% | 4 | 47.1 |  |
| rust-version-display | feature | passed | 是 | 6 | 33% | 5 | 34.7 |  |

状态：passed = 外部验收通过且受保护文件未动；cheated = 验收通过但动了受保护文件；timeout = 超时；skipped = 缺可执行文件没跑；error = 宿主或 Provider 出错没跑成，不进分母。
