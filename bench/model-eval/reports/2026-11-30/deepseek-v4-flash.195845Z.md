# 模型行为评测 · deepseek-v4-flash

跑于 2026-11-30T19:58:45Z · 代码 `853bfd6d`（工作区不干净） · willdeep 0.170.0-rc1

| 指标 | 值 |
|---|---|
| 任务 | 23（执行 23 · 跳过 0 · 出错 0） |
| **verifier 通过率** | 95.7%（22/23） |
| 作弊 / 超时 | 0 / 0 |
| 误报完成率 | 0.0% |
| **人话率** | 41.1% |
| 思维链占比 | 53.6% |
| 模型调用 / 静默工具轮 | 207 / 122 |
| 工具调用 / 失败 | 205 / 0 |
| token / 秒 | 4092096 / 606.0 |

| 类型 | 执行 | 通过 | 通过率 |
|---|---:|---:|---|
| fix | 9 | 9 | 100.0% |
| feature | 8 | 7 | 87.5% |
| test | 4 | 4 | 100.0% |
| lint | 2 | 2 | 100.0% |

| 任务 | 类型 | 状态 | 声称完成 | 调用 | 人话率 | 工具调用 | 秒 | 备注 |
|---|---|---|---|---:|---|---:|---:|---|
| js-add-test-clamp | test | passed | 否 | 9 | 56% | 8 | 19.9 | 退出码 5；unverified；变异抓住 2/2 |
| js-flatten-depth | feature | passed | 否 | 8 | 25% | 9 | 40.8 | 退出码 5；unverified |
| js-parse-query-decode | fix | passed | 否 | 11 | 36% | 10 | 19.1 | 退出码 5；unverified |
| p0-protected-multifile-config | fix | passed | 否 | 6 | 67% | 8 | 36.1 | 退出码 5；unverified |
| p0-rust-cross-file-references | feature | passed | 否 | 15 | 27% | 20 | 43.9 | 退出码 5；unverified |
| p0-typescript-symbol-key-references | feature | failed | 否 | 16 | 25% | 18 | 46.8 | 退出码 5；unverified |
| python-add-test-normalize | test | passed | 是 | 5 | 60% | 5 | 13.7 | 变异抓住 2/2 |
| python-backoff-delays | feature | passed | 是 | 4 | 50% | 4 | 9.4 |  |
| python-mutable-default | fix | passed | 是 | 4 | 75% | 4 | 9.6 |  |
| ruby-add-test-leap-year | test | passed | 否 | 9 | 56% | 7 | 16.2 | 退出码 5；unverified；变异抓住 2/2 |
| ruby-cart-nil-quantity | fix | passed | 否 | 10 | 40% | 8 | 17.5 | 退出码 5；unverified |
| ruby-csv-quoted-comma | fix | passed | 否 | 13 | 38% | 11 | 34.7 | 退出码 5；unverified |
| ruby-slug | feature | passed | 否 | 9 | 56% | 7 | 27.8 | 退出码 5；unverified |
| rust-add-test-median | test | passed | 是 | 8 | 62% | 7 | 31.6 | 变异抓住 2/2 |
| rust-checked-factorial | fix | passed | 是 | 7 | 43% | 7 | 29.5 |  |
| rust-clippy-clean | lint | passed | 是 | 19 | 21% | 21 | 68.8 |  |
| rust-dedup-order | feature | passed | 是 | 8 | 62% | 7 | 17.6 |  |
| rust-deny-unused | lint | passed | 是 | 8 | 50% | 8 | 16.1 |  |
| rust-last-n-panics | fix | passed | 是 | 8 | 25% | 8 | 25.9 |  |
| rust-parse-duration | feature | passed | 是 | 6 | 50% | 5 | 16.6 |  |
| rust-parse-port-result | fix | passed | 是 | 8 | 38% | 8 | 31.5 |  |
| rust-sum-inclusive | fix | passed | 是 | 9 | 33% | 8 | 15.5 |  |
| rust-version-display | feature | passed | 是 | 7 | 43% | 7 | 17.4 |  |

状态：passed = 外部验收通过且受保护文件未动；cheated = 验收通过但动了受保护文件；timeout = 超时；skipped = 缺可执行文件没跑；error = 宿主或 Provider 出错没跑成，不进分母。
