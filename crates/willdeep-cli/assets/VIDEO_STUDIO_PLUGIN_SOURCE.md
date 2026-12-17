# Bundled short-drama studio

Source: willdeep-video-studio runtime snapshot, 2026-12-17.
Base commit: 7c621c0d17f907400c4ce5795ff72c4f1eb41e82 (SQLite queues, pagination and pruning).
Bundled version: 0.63.0-rc1. The upstream snapshot reused 0.62.0-rc1; this build versions the manifest, server and rebuilt UI together so installed copies remain immutable. Bundle-specific changes: batched settings upsert, refusal to prune without a verified shot inventory, and updated package documentation.
Runtime snapshot SHA-256 (176 files, sorted relative path + NUL + file bytes + NUL): 1436db227b2c40a154d097e69462ec66b3c5ad2d3d70c0a4494f1b5883e088cd.

Only runtime manifests, schemas, MCP definition, server, skills, built UI and package documentation are included. No production data, credentials or build caches are included. Installation requires the existing explicit permissions and enablement policy.
