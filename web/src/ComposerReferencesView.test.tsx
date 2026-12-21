import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { ComposerReferences } from "./ComposerReferences";
import { messages, languages } from "./i18n";

it("renders external executors after peers and before MCP, agents and files in each language", () => {
  for (const language of languages) {
    const t = messages[language];
    const html = renderToStaticMarkup(<ComposerReferences entries={[
      { kind: "file", name: "中文 file.rs", value: '@file:"中文 file.rs"' },
      { kind: "peer", name: "mira", value: "@mira" },
      { kind: "agent", name: "generalist", value: "@agent:generalist" },
      { kind: "mcp", name: "search", value: "@mcp:search" },
      { kind: "external", name: "Claude Code", value: "@external:claude" },
    ]} selected={0} status="ready" messages={t} choose={() => undefined} />);
    expect(html).toContain("Claude Code");
    expect(html.indexOf(t.referenceMembers)).toBeLessThan(html.indexOf(t.referenceExternal));
    expect(html.indexOf(t.referenceExternal)).toBeLessThan(html.indexOf(t.referenceMcp));
    expect(html.indexOf(t.referenceMcp)).toBeLessThan(html.indexOf(t.agents));
    expect(html.indexOf(t.agents)).toBeLessThan(html.indexOf(t.referenceFiles));
    expect(html).toContain('aria-selected="true"');
    expect(html).toContain("中文 file.rs");
  }
});
