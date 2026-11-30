# plugin-declared-tools 示例

这个示例插件展示：**插件如何往内置工具集里加自己的工具调用**。

插件在 `.willdeep-plugin/plugin.json` 的 `contributes.tools` 里声明工具（名字、描述、
参数 Schema、落地的 MCP 服务），宿主审批并启用后，声明出的工具会以
`plugin__willdeep-tools-demo__greet` 这样的名字**直接进每回合的内置工具表**——
模型像调 `read_file` 一样调它，不再走 `list_mcp_tools` / `call_mcp_tool`。

前提：

- 插件必须先声明自己要加哪些工具（清单里写死，没声明的不能注册）。
- 平台先审批 + 启用插件；停用或卸载后，工具立刻从表里消失。
- 工具调用最终落到插件自己的 MCP 服务（见 `mcp.json` + `server/server.py`）。

## 结构

```
plugin-declared-tools/
├── .willdeep-plugin/plugin.json   # 清单：contributes.tools 声明 greet
├── .codex-plugin/plugin.json      # 身份（id / version）
├── mcp.json                       # 插件自己的 stdio MCP 服务
└── server/server.py               # 实现 greet 工具的极简 MCP 服务
```

## 安装与自测（本机 scratch 家目录）

```bash
WILLDEEP_HOME=/tmp/pdt-demo-home willdeep plugin install ./examples/plugin-declared-tools
WILLDEEP_HOME=/tmp/pdt-demo-home willdeep plugin approve willdeep-tools-demo
WILLDEEP_HOME=/tmp/pdt-demo-home willdeep plugin enable willdeep-tools-demo
```

启用后，`plugin__willdeep-tools-demo__greet` 会出现在每轮工具表里；调用它时会走
`tools/call {"name":"greet", ...}` 落到上面的 Python MCP 服务。